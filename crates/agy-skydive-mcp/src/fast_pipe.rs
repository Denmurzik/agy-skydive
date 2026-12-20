use crate::executor::Executor;
use crate::state::{self, AppState, UiSnapshot};
use serde_json::{json, Value};
use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use windows::core::{HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, BOOL, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_MORE_DATA,
    ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_ALL, HANDLE,
    INVALID_HANDLE_VALUE, WIN32_ERROR,
};
use windows::Win32::Security::{
    AddAccessAllowedAce, GetLengthSid, GetTokenInformation, InitializeAcl,
    InitializeSecurityDescriptor, SetSecurityDescriptorDacl, TokenUser, ACCESS_ALLOWED_ACE, ACL,
    ACL_REVISION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub const PIPE_NAME: &str = r"\\.\pipe\agy-skydive-fast";
const PIPE_MAX_INSTANCES: u32 = 1;
const PIPE_BUF_SIZE: u32 = 8192;
const PIPE_DEFAULT_TIMEOUT_MS: u32 = 50;
const MAX_REQUEST_BYTES: usize = 65_536;
const CONTEXT_MAX_AGE_MS: u64 = 900;
const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct OwnerOnlySecurity {
    _acl_buf: Vec<u64>,
    sd: Box<SECURITY_DESCRIPTOR>,
}

impl OwnerOnlySecurity {
    fn current_user() -> Result<Self, WIN32_ERROR> {
        let mut raw_token = HANDLE::default();
        unsafe {
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token)
                .map_err(|_| GetLastError())?;
        }
        let token = OwnedHandle(raw_token);

        let mut needed = 0u32;
        let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut needed) };
        if needed == 0 {
            return Err(unsafe { GetLastError() });
        }

        let mut token_buf = vec![0u64; (needed as usize).div_ceil(8)];
        unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                Some(token_buf.as_mut_ptr() as *mut c_void),
                (token_buf.len() * 8) as u32,
                &mut needed,
            )
            .map_err(|_| GetLastError())?;
        }

        let user_sid = unsafe { (*(token_buf.as_ptr() as *const TOKEN_USER)).User.Sid };
        let sid_len = unsafe { GetLengthSid(user_sid) } as usize;
        let acl_bytes = size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() - size_of::<u32>() + sid_len;
        let mut acl_buf = vec![0u64; acl_bytes.div_ceil(8)];
        let acl_ptr = acl_buf.as_mut_ptr() as *mut ACL;

        unsafe {
            InitializeAcl(acl_ptr, (acl_buf.len() * 8) as u32, ACL_REVISION)
                .map_err(|_| GetLastError())?;
            AddAccessAllowedAce(acl_ptr, ACL_REVISION, GENERIC_ALL.0, user_sid)
                .map_err(|_| GetLastError())?;
        }

        let mut sd = Box::new(SECURITY_DESCRIPTOR::default());
        let p_sd = PSECURITY_DESCRIPTOR(sd.as_mut() as *mut SECURITY_DESCRIPTOR as *mut c_void);
        unsafe {
            InitializeSecurityDescriptor(p_sd, SECURITY_DESCRIPTOR_REVISION)
                .map_err(|_| GetLastError())?;
            SetSecurityDescriptorDacl(p_sd, true, Some(acl_ptr as *const ACL), false)
                .map_err(|_| GetLastError())?;
        }

        Ok(Self {
            _acl_buf: acl_buf,
            sd,
        })
    }

    fn as_security_attributes(&mut self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.sd.as_mut() as *mut SECURITY_DESCRIPTOR as *mut c_void,
            bInheritHandle: BOOL(0),
        }
    }
}

pub fn spawn(exec: Arc<Executor>, state: Arc<AppState>, shutdown: Arc<AtomicBool>) {
    let _ = thread::Builder::new()
        .name("skydive-fast-pipe".to_string())
        .spawn(move || run_server(exec, state, shutdown));
}

fn create_pipe_instance(
    name_w: &[u16],
    sec: &mut OwnerOnlySecurity,
) -> Result<OwnedHandle, WIN32_ERROR> {
    let sa = sec.as_security_attributes();
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(name_w.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_MAX_INSTANCES,
            PIPE_BUF_SIZE,
            PIPE_BUF_SIZE,
            PIPE_DEFAULT_TIMEOUT_MS,
            Some(&sa),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
        return Err(unsafe { GetLastError() });
    }
    Ok(OwnedHandle(handle))
}

fn sleep_with_shutdown(total_ms: u64, shutdown: &AtomicBool) {
    let mut elapsed = 0u64;
    while elapsed < total_ms {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let step = (total_ms - elapsed).min(100);
        thread::sleep(Duration::from_millis(step));
        elapsed += step;
    }
}

fn run_server(exec: Arc<Executor>, state: Arc<AppState>, shutdown: Arc<AtomicBool>) {
    let Ok(mut sec) = OwnerOnlySecurity::current_user() else {
        // Fail closed: never expose a named pipe with default DACL.
        return;
    };
    let name_w: Vec<u16> = PIPE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
    let mut backoff_ms = 250u64;

    while !shutdown.load(Ordering::Acquire) {
        let pipe = match create_pipe_instance(&name_w, &mut sec) {
            Ok(h) => {
                backoff_ms = 250;
                h
            }
            Err(err) => {
                let wait = if err == ERROR_ACCESS_DENIED || err == ERROR_PIPE_BUSY {
                    2000
                } else {
                    let cur = backoff_ms;
                    backoff_ms = (backoff_ms * 2).min(2000);
                    cur
                };
                sleep_with_shutdown(wait, &shutdown);
                continue;
            }
        };

        while !shutdown.load(Ordering::Acquire) {
            let connected = match unsafe { ConnectNamedPipe(pipe.0, None) } {
                Ok(()) => true,
                Err(e) if e.code() == HRESULT::from_win32(ERROR_PIPE_CONNECTED.0) => true,
                Err(_) => false,
            };

            if !connected {
                let _ = unsafe { DisconnectNamedPipe(pipe.0) };
                sleep_with_shutdown(20, &shutdown);
                break;
            }

            if let Some(req_line) = read_message(pipe.0) {
                let resp = handle_line(&req_line, &exec, &state, &shutdown);
                if let Ok(mut out) = serde_json::to_string(&resp) {
                    out.push('\n');
                    write_all(pipe.0, out.as_bytes());
                }
            }

            let _ = unsafe { FlushFileBuffers(pipe.0) };
            let _ = unsafe { DisconnectNamedPipe(pipe.0) };
        }
    }
}

fn read_message(pipe: HANDLE) -> Option<String> {
    let mut chunk = [0u8; 8192];
    let mut buf: Vec<u8> = Vec::with_capacity(512);
    let err_more = HRESULT::from_win32(ERROR_MORE_DATA.0);
    let err_broken = HRESULT::from_win32(ERROR_BROKEN_PIPE.0);
    let err_no_data = HRESULT::from_win32(ERROR_NO_DATA.0);

    loop {
        let mut read = 0u32;
        match unsafe { ReadFile(pipe, Some(&mut chunk), Some(&mut read), None) } {
            Ok(()) => {
                if read > 0 {
                    buf.extend_from_slice(&chunk[..read as usize]);
                }
                break;
            }
            Err(e) if e.code() == err_more => {
                if read > 0 {
                    buf.extend_from_slice(&chunk[..read as usize]);
                }
                if buf.len() > MAX_REQUEST_BYTES {
                    return None;
                }
            }
            Err(e) if e.code() == err_broken || e.code() == err_no_data => return None,
            Err(_) => return None,
        }
    }

    if buf.is_empty() {
        return None;
    }
    let text = std::str::from_utf8(&buf).ok()?;
    let line = text.lines().next()?.trim();
    if line.is_empty() {
        None
    } else {
        Some(line.to_string())
    }
}

fn write_all(pipe: HANDLE, bytes: &[u8]) {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let mut written = 0u32;
        if unsafe { WriteFile(pipe, Some(&bytes[offset..]), Some(&mut written), None) }.is_err() {
            break;
        }
        if written == 0 {
            break;
        }
        offset += written as usize;
    }
}

enum PipeCommand {
    Ping,
    Context,
    Quick(String),
    LaunchApp(Value),
    ClickTarget(String),
}

fn pick_existing_exe(candidates: &[PathBuf], fallback: &str) -> String {
    for path in candidates {
        if path.is_file() {
            return path.to_string_lossy().into_owned();
        }
    }
    fallback.to_string()
}

fn resolve_zen_target() -> String {
    let mut candidates = vec![PathBuf::from(r"C:\Program Files\Zen Browser\zen.exe")];
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local_app_data).join("Zen Browser").join("zen.exe"));
    }
    pick_existing_exe(&candidates, "zen")
}

fn launch_app_args(app: &str) -> Option<Value> {
    match app {
        "spotify" => Some(json!({
            "steps": [{ "op": "launch_or_focus", "window": "Spotify", "target": "spotify:" }],
            "see_after": "none",
            "summary": "Открываю Spotify"
        })),
        "telegram" => Some(json!({
            "steps": [{ "op": "launch_or_focus", "window": "Telegram", "target": "tg:" }],
            "see_after": "none",
            "summary": "Открываю Telegram"
        })),
        "calendar" => Some(json!({
            "steps": [{ "op": "open", "target": "https://calendar.google.com" }],
            "see_after": "none",
            "summary": "Открываю календарь"
        })),
        "zen" => Some(json!({
            "steps": [{ "op": "launch_or_focus", "window": "zen", "target": resolve_zen_target() }],
            "see_after": "none",
            "summary": "Открываю браузер"
        })),
        "notepad" => Some(json!({
            "steps": [{ "op": "launch_or_focus", "window": "notepad", "target": "notepad.exe" }],
            "see_after": "none",
            "summary": "Открываю блокнот"
        })),
        "calculator" => Some(json!({
            "steps": [{ "op": "launch_or_focus", "window": "CalculatorApp", "target": "calc.exe" }],
            "see_after": "none",
            "summary": "Открываю калькулятор"
        })),
        _ => None,
    }
}

fn parse_pipe_command(line: &str, shutdown: &AtomicBool) -> Result<PipeCommand, Value> {
    if shutdown.load(Ordering::Acquire) {
        return Err(json!({ "ok": false, "error": "shutting_down" }));
    }
    let req: Value = serde_json::from_str(line)
        .map_err(|e| json!({ "ok": false, "error": format!("invalid_json: {e}") }))?;
    let op = req
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| json!({ "ok": false, "error": "missing_op" }))?;

    match op {
        "ping" => Ok(PipeCommand::Ping),
        "context" => Ok(PipeCommand::Context),
        "quick" => {
            let action = req
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| json!({ "ok": false, "error": "missing_action" }))?;
            Ok(PipeCommand::Quick(action.to_string()))
        }
        "launch_app" => {
            let app = req
                .get("app")
                .and_then(Value::as_str)
                .map(str::trim)
                .ok_or_else(|| json!({ "ok": false, "error": "missing_app" }))?;
            let args = launch_app_args(app)
                .ok_or_else(|| json!({ "ok": false, "error": "unknown_app" }))?;
            Ok(PipeCommand::LaunchApp(args))
        }
        "click_target" => {
            let query = req
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| json!({ "ok": false, "reason": "empty_query" }))?;
            Ok(PipeCommand::ClickTarget(query.to_string()))
        }
        _ => Err(json!({ "ok": false, "error": "unknown_op" })),
    }
}

fn handle_line(line: &str, exec: &Executor, state: &AppState, shutdown: &AtomicBool) -> Value {
    let cmd = match parse_pipe_command(line, shutdown) {
        Ok(c) => c,
        Err(err_val) => return err_val,
    };

    match cmd {
        PipeCommand::Ping => json!({ "ok": true }),
        PipeCommand::Context => handle_context(exec, state),
        PipeCommand::Quick(action) => {
            if shutdown.load(Ordering::Acquire) {
                return json!({ "ok": false, "error": "shutting_down" });
            }
            match exec.try_quick(&json!({ "action": action })) {
                Ok(out) => json!({ "ok": true, "text": out.text }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        PipeCommand::LaunchApp(args) => {
            if shutdown.load(Ordering::Acquire) {
                return json!({ "ok": false, "error": "shutting_down" });
            }
            match exec.try_act(&args) {
                Ok(out) => json!({ "ok": true, "text": out.text }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        PipeCommand::ClickTarget(query) => {
            if shutdown.load(Ordering::Acquire) {
                return json!({ "ok": false, "error": "shutting_down" });
            }
            handle_click_target(exec, state, &query, shutdown)
        }
    }
}

fn handle_context(exec: &Executor, state: &AppState) -> Value {
    let ctx_path = state::context_path();
    let mut refreshed = false;
    if state.fresh_hot_snapshot(CONTEXT_MAX_AGE_MS).is_none() {
        if exec.is_act_busy() {
            if let Ok(existing) = fs::read_to_string(&ctx_path) {
                if !existing.trim().is_empty() {
                    return json!({ "ok": true, "context": existing, "stale": true });
                }
            }
            return json!({ "ok": false, "error": "busy" });
        }
        refreshed = true;
        if let Err(e) = exec.dispatch("see", &json!({ "mode": "ui" })) {
            if let Ok(existing) = fs::read_to_string(&ctx_path) {
                if !existing.trim().is_empty() {
                    return json!({ "ok": true, "context": existing, "stale": true });
                }
            }
            return json!({ "ok": false, "error": e });
        }
    }

    match fs::read_to_string(&ctx_path) {
        Ok(text) if !text.trim().is_empty() => json!({ "ok": true, "context": text }),
        _ if !refreshed && !exec.is_act_busy() => match exec.dispatch("see", &json!({ "mode": "ui" })) {
            Ok(_) => match fs::read_to_string(&ctx_path) {
                Ok(text) if !text.trim().is_empty() => json!({ "ok": true, "context": text }),
                Ok(_) => json!({ "ok": false, "error": "empty_context" }),
                Err(e) => json!({ "ok": false, "error": format!("read_context: {e}") }),
            },
            Err(e) => json!({ "ok": false, "error": e }),
        },
        Ok(_) => json!({ "ok": false, "error": "empty_context" }),
        Err(e) => json!({ "ok": false, "error": format!("read_context: {e}") }),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum MatchResult {
    None,
    Ambiguous,
    One { id: u32, x: i32, y: i32 },
}

fn handle_click_target(
    exec: &Executor,
    state: &AppState,
    query: &str,
    shutdown: &AtomicBool,
) -> Value {
    if exec.is_act_busy() {
        return json!({ "ok": false, "error": "busy" });
    }

    if let Some(snap) = state.fresh_hot_snapshot(CONTEXT_MAX_AGE_MS) {
        if !snap.is_opaque_uia && snap.complete {
            match match_unique_in_snapshot(&snap, query) {
                MatchResult::One { id, x, y } => return click_point(exec, id, x, y, shutdown),
                MatchResult::Ambiguous => return json!({ "ok": false, "reason": "not_unique" }),
                MatchResult::None => {}
            }
        }
    }

    let find_out = match exec.dispatch("find", &json!({ "query": query })) {
        Ok(out) => out,
        Err(e) => return json!({ "ok": false, "error": e }),
    };

    match parse_unique_find_match(&find_out.text) {
        MatchResult::One { id, x, y } => click_point(exec, id, x, y, shutdown),
        MatchResult::Ambiguous | MatchResult::None => {
            json!({ "ok": false, "reason": "not_unique" })
        }
    }
}

fn click_point(
    exec: &Executor,
    id: u32,
    x: i32,
    y: i32,
    shutdown: &AtomicBool,
) -> Value {
    if shutdown.load(Ordering::Acquire) {
        return json!({ "ok": false, "error": "shutting_down" });
    }
    let args = json!({
        "steps": [{ "op": "click", "x": x, "y": y }],
        "see_after": "none",
        "summary": "Нажимаю"
    });
    match exec.try_act(&args) {
        Ok(out) => json!({ "ok": true, "id": id, "x": x, "y": y, "text": out.text }),
        Err(e) => json!({ "ok": false, "error": e }),
    }
}

fn match_unique_in_snapshot(snap: &UiSnapshot, query: &str) -> MatchResult {
    let q_low = query.trim().to_lowercase();
    if q_low.is_empty() {
        return MatchResult::None;
    }

    let mut substr: Vec<(u32, i32, i32)> = Vec::new();

    for el in &snap.elements {
        if !el.enabled || !el.rect.is_valid() {
            continue;
        }
        let hay_name = el.name.trim().to_lowercase();
        let hay_aid = el.automation_id.trim().to_lowercase();
        if hay_name.contains(&q_low) || hay_aid.contains(&q_low) {
            let (cx, cy) = el.rect.center();
            substr.push((el.id, cx, cy));
        }
    }

    match substr.len() {
        1 => {
            let (id, x, y) = substr[0];
            MatchResult::One { id, x, y }
        }
        0 => MatchResult::None,
        _ => MatchResult::Ambiguous,
    }
}

fn parse_unique_find_match(find_text: &str) -> MatchResult {
    let mut lines = find_text.lines();
    let Some(header) = lines.next() else {
        return MatchResult::None;
    };
    let matches_count = header
        .split("Matches:")
        .nth(1)
        .and_then(|rest| rest.trim().split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|num| num.parse::<usize>().ok());

    match matches_count {
        Some(1) => {}
        Some(0) | None => return MatchResult::None,
        Some(_) => return MatchResult::Ambiguous,
    }

    let Some(elem_line) = lines.find(|l| l.starts_with('#')) else {
        return MatchResult::None;
    };
    if elem_line.ends_with(" [disabled]") {
        return MatchResult::None;
    }

    let Some(id) = elem_line
        .strip_prefix('#')
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse::<u32>().ok())
    else {
        return MatchResult::None;
    };

    // Strip optional trailing aid="..." / val="..." so @(x,y) inside a control value cannot hijack coords.
    let head = elem_line
        .split(" val=\"")
        .next()
        .unwrap_or(elem_line);
    let head = head.split(" aid=\"").next().unwrap_or(head);

    let Some(pos) = head.rfind("\" @(") else {
        return MatchResult::None;
    };
    let coord_start = pos + 4;
    let Some(rel_end) = head[coord_start..].find(") [") else {
        return MatchResult::None;
    };
    let mut parts = head[coord_start..coord_start + rel_end].split(',');
    let (Some(xs), Some(ys), None) = (parts.next(), parts.next(), parts.next()) else {
        return MatchResult::None;
    };
    let (Ok(x), Ok(y)) = (xs.trim().parse::<i32>(), ys.trim().parse::<i32>()) else {
        return MatchResult::None;
    };
    MatchResult::One { id, x, y }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Rect, UiElement};
    use std::time::Instant;

    fn mk_el(id: u32, name: &str, enabled: bool, x: i32, y: i32) -> UiElement {
        UiElement {
            id,
            role: "Button".into(),
            name: name.into(),
            value: None,
            automation_id: String::new(),
            rect: Rect { x, y, w: 60, h: 30 },
            enabled,
            hwnd: 1,
        }
    }

    fn mk_snap(elems: Vec<UiElement>) -> UiSnapshot {
        UiSnapshot {
            generation: 1,
            captured_at: Instant::now(),
            window_title: "App".into(),
            window_exe: "app.exe".into(),
            window_hwnd: 1,
            window_rect: Rect { x: 0, y: 0, w: 800, h: 600 },
            elements: elems,
            popups: Vec::new(),
            observations: Vec::new(),
            elapsed_ms: 1,
            complete: true,
            has_document: false,
            is_opaque_uia: false,
        }
    }

    #[test]
    fn owner_only_pipe_enforces_single_instance_and_rejects_second_owner() {
        let mut sec = OwnerOnlySecurity::current_user().expect("owner security descriptor");
        let pipe_name = format!(r"\\.\pipe\agy-skydive-test-{}", std::process::id());
        let name_w: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();

        let _first = create_pipe_instance(&name_w, &mut sec).expect("first instance succeeds");
        let second = create_pipe_instance(&name_w, &mut sec);
        assert!(
            matches!(second, Err(e) if e == ERROR_ACCESS_DENIED || e == ERROR_PIPE_BUSY),
            "second instance must be rejected (ERROR_ACCESS_DENIED or ERROR_PIPE_BUSY), got: {:?}",
            second.err()
        );
    }

    #[test]
    fn pipe_command_parser_rejects_raw_act_allows_strict_launch_app_and_honors_shutdown() {
        let shutdown = AtomicBool::new(false);

        let raw_act = parse_pipe_command(
            r#"{"op":"act","args":{"steps":[{"op":"open","target":"cmd.exe"}]}}"#,
            &shutdown,
        );
        assert_eq!(raw_act.err(), Some(json!({ "ok": false, "error": "unknown_op" })));

        for allowed in ["spotify", "telegram", "calendar", "zen", "notepad", "calculator"] {
            assert!(
                matches!(
                    parse_pipe_command(&format!(r#"{{"op":"launch_app","app":"{allowed}"}}"#), &shutdown),
                    Ok(PipeCommand::LaunchApp(_))
                ),
                "allowed app rejected: {allowed}"
            );
        }

        for denied in ["cmd", "powershell", "notepad.exe", "", "Spotify"] {
            assert_eq!(
                parse_pipe_command(&format!(r#"{{"op":"launch_app","app":"{denied}"}}"#), &shutdown).err(),
                Some(json!({ "ok": false, "error": "unknown_app" })),
                "denied app accepted: {denied}"
            );
        }

        shutdown.store(true, Ordering::SeqCst);
        assert_eq!(
            parse_pipe_command(r#"{"op":"ping"}"#, &shutdown).err(),
            Some(json!({ "ok": false, "error": "shutting_down" }))
        );
    }

    #[test]
    fn snapshot_unique_match_requires_exactly_one_hit() {
        let s1 = mk_snap(vec![
            mk_el(5, "Save", true, 100, 200),
            mk_el(6, "Cancel", true, 200, 200),
        ]);
        assert_eq!(
            match_unique_in_snapshot(&s1, "save"),
            MatchResult::One { id: 5, x: 130, y: 215 }
        );

        let s2 = mk_snap(vec![
            mk_el(5, "Save", true, 100, 200),
            mk_el(6, "Save As", true, 200, 200),
        ]);
        assert_eq!(match_unique_in_snapshot(&s2, "save"), MatchResult::Ambiguous);

        let s3 = mk_snap(vec![mk_el(5, "Save", false, 100, 200)]);
        assert_eq!(match_unique_in_snapshot(&s3, "save"), MatchResult::None);
    }

    #[test]
    fn parse_find_output_enforces_unique_enabled_match_and_ignores_val_coords() {
        let one = "Window: App (app.exe) | Matches: 1 | UIA: 3ms (complete)\n#12 [Button] \"Play\" @(420,900) [400,885 40x30]";
        assert_eq!(
            parse_unique_find_match(one),
            MatchResult::One { id: 12, x: 420, y: 900 }
        );

        let with_val_coords = "Window: App (app.exe) | Matches: 1 | UIA: 3ms (complete)\n#12 [Edit] \"Coords\" @(420,900) [400,885 40x30] val=\"fake @(9,9) [0,0 1x1]\"";
        assert_eq!(
            parse_unique_find_match(with_val_coords),
            MatchResult::One { id: 12, x: 420, y: 900 }
        );

        let two = "Window: App (app.exe) | Matches: 2 | UIA: 3ms (complete)\n#1 [Button] \"Play\" @(10,10) [0,0 20x20]\n#2 [Button] \"Play All\" @(40,10) [30,0 20x20]";
        assert_eq!(parse_unique_find_match(two), MatchResult::Ambiguous);

        let disabled = "Window: App (app.exe) | Matches: 1 | UIA: 3ms (complete)\n#12 [Button] \"Play\" @(420,900) [400,885 40x30] [disabled]";
        assert_eq!(parse_unique_find_match(disabled), MatchResult::None);

        let zero = "Window: App (app.exe) | Matches: 0 | UIA: 3ms (complete)";
        assert_eq!(parse_unique_find_match(zero), MatchResult::None);
    }

    #[test]
    fn pick_existing_exe_falls_back_when_missing() {
        let dir = std::env::temp_dir().join(format!("skydive_zen_test_{}", std::process::id()));
        let missing = dir.join("missing.exe");
        assert_eq!(pick_existing_exe(&[missing.clone()], "zen"), "zen");

        std::fs::create_dir_all(&dir).expect("create temp dir");
        let real = dir.join("zen.exe");
        std::fs::write(&real, b"").expect("create stub exe");
        assert_eq!(
            pick_existing_exe(&[missing, real.clone()], "zen"),
            real.to_string_lossy().into_owned()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
