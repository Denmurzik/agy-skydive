use crate::capture::get_screen_metrics;
use crate::safety::SKYD_EXTRA_INFO;
use crate::state::AppState;
use std::cell::RefCell;
use std::ffi::{c_void, OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GlobalFree, E_ACCESSDENIED, HANDLE, HGLOBAL, HWND, POINT, WAIT_OBJECT_0,
};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
    TokenUIAccess, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, DESKTOP_READOBJECTS, DF_ALLOWOTHERACCOUNTHOOK,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, CreateWaitableTimerExW, GetCurrentProcess, GetCurrentThreadId,
    OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, SetWaitableTimer,
    WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE,
    POINTER_FEEDBACK_NONE, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, IsWindowEnabled, MapVirtualKeyExW, SendInput, HKL, INPUT,
    INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, MOUSE_EVENT_FLAGS,
    VIRTUAL_KEY, VK_ADD, VK_APPS, VK_BACK, VK_BROWSER_BACK, VK_BROWSER_FAVORITES,
    VK_BROWSER_FORWARD, VK_BROWSER_HOME, VK_BROWSER_REFRESH, VK_BROWSER_SEARCH, VK_BROWSER_STOP,
    VK_CANCEL, VK_CAPITAL, VK_CLEAR, VK_CONTROL, VK_DECIMAL, VK_DELETE, VK_DIVIDE, VK_DOWN, VK_END,
    VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12, VK_F13, VK_F14, VK_F15, VK_F16, VK_F17, VK_F18,
    VK_F19, VK_F2, VK_F20, VK_F21, VK_F22, VK_F23, VK_F24, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7,
    VK_F8, VK_F9, VK_HOME, VK_INSERT, VK_LAUNCH_APP1, VK_LAUNCH_APP2, VK_LAUNCH_MAIL,
    VK_LAUNCH_MEDIA_SELECT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_MENU,
    VK_MULTIPLY, VK_NEXT, VK_NONAME, VK_NUMLOCK, VK_NUMPAD0, VK_NUMPAD1, VK_NUMPAD2, VK_NUMPAD3,
    VK_NUMPAD4, VK_NUMPAD5, VK_NUMPAD6, VK_NUMPAD7, VK_NUMPAD8, VK_NUMPAD9, VK_OEM_1, VK_OEM_102,
    VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS,
    VK_OEM_PERIOD, VK_OEM_PLUS, VK_PAUSE, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SCROLL, VK_SEPARATOR, VK_SHIFT, VK_SLEEP, VK_SNAPSHOT, VK_SPACE,
    VK_SUBTRACT, VK_TAB, VK_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows::Win32::UI::Input::Pointer::{
    InjectSyntheticPointerInput, POINTER_FLAGS, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT,
    POINTER_FLAG_INRANGE, POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_INFO, POINTER_PEN_INFO,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindow,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, SetCursorPos, SetForegroundWindow, ShowWindow, WindowFromPoint, GA_ROOT,
    GW_ENABLEDPOPUP, GW_OWNER, PEN_FLAG_BARREL, PT_PEN, SW_RESTORE, SW_SHOWNORMAL, XBUTTON1,
    XBUTTON2,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreflightBlock {
    UipiBlocked(String),
    SecureDesktop,
    Occluded { by_exe: String, by_title: String },
}

static OWN_TOKEN_INFO: OnceLock<(u32, bool)> = OnceLock::new();

pub(crate) fn is_uipi_blocked(target_il: u32, own_il: u32, own_uiaccess: bool) -> bool {
    !own_uiaccess && target_il > own_il
}

fn token_integrity_rid(h_tok: HANDLE) -> Option<u32> {
    unsafe {
        let mut needed: u32 = 0;
        let _ = GetTokenInformation(h_tok, TokenIntegrityLevel, None, 0, &mut needed);
        let min_bytes = std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32;
        if needed < min_bytes {
            return None;
        }
        let words = ((needed as usize) + 7) / 8;
        let mut buf = vec![0u64; words];
        let byte_len = (buf.len() * 8) as u32;
        GetTokenInformation(
            h_tok,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr() as *mut c_void),
            byte_len,
            &mut needed,
        )
        .ok()?;
        let tml = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        if tml.Label.Sid.0.is_null() {
            return None;
        }
        let cnt_ptr = GetSidSubAuthorityCount(tml.Label.Sid);
        if cnt_ptr.is_null() || *cnt_ptr == 0 {
            return None;
        }
        let sub_ptr = GetSidSubAuthority(tml.Label.Sid, (*cnt_ptr - 1) as u32);
        if sub_ptr.is_null() {
            return None;
        }
        Some(*sub_ptr)
    }
}

fn token_has_uiaccess(h_tok: HANDLE) -> bool {
    unsafe {
        let mut ui_access: u32 = 0;
        let mut needed: u32 = 0;
        GetTokenInformation(
            h_tok,
            TokenUIAccess,
            Some(&mut ui_access as *mut u32 as *mut c_void),
            std::mem::size_of::<u32>() as u32,
            &mut needed,
        )
        .is_ok()
            && ui_access != 0
    }
}

fn own_integrity_and_uiaccess() -> (u32, bool) {
    *OWN_TOKEN_INFO.get_or_init(|| unsafe {
        let mut h_tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut h_tok).is_err() {
            return (0x2000, false); // Default Medium IL if token query fails
        }
        let il = token_integrity_rid(h_tok).unwrap_or(0x2000);
        let uiaccess = token_has_uiaccess(h_tok);
        let _ = CloseHandle(h_tok);
        (il, uiaccess)
    })
}

enum IntegrityProbe {
    Rid(u32),
    AccessDenied,
    Unavailable,
}

fn process_integrity_rid(pid: u32) -> IntegrityProbe {
    if pid == 0 {
        return IntegrityProbe::Unavailable;
    }
    unsafe {
        let h_proc = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => h,
            Err(e) => {
                return if e.code() == E_ACCESSDENIED {
                    IntegrityProbe::AccessDenied
                } else {
                    IntegrityProbe::Unavailable
                };
            }
        };
        let mut h_tok = HANDLE::default();
        let tok_res = OpenProcessToken(h_proc, TOKEN_QUERY, &mut h_tok);
        let _ = CloseHandle(h_proc);
        if let Err(e) = tok_res {
            return if e.code() == E_ACCESSDENIED {
                IntegrityProbe::AccessDenied
            } else {
                IntegrityProbe::Unavailable
            };
        }
        let il = token_integrity_rid(h_tok);
        let _ = CloseHandle(h_tok);
        match il {
            Some(rid) => IntegrityProbe::Rid(rid),
            None => IntegrityProbe::Unavailable,
        }
    }
}

#[inline]
pub(crate) fn is_uipi_access_denied_blocked(own_il: u32, own_uiaccess: bool) -> bool {
    !own_uiaccess && own_il < 0x3000
}

fn query_process_exe(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let Ok(h_proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h_proc,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        );
        let _ = CloseHandle(h_proc);
        if ok.is_ok() && size > 0 {
            let full = OsString::from_wide(&buf[..size as usize])
                .to_string_lossy()
                .to_string();
            std::path::Path::new(&full)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        } else {
            String::new()
        }
    }
}

fn query_window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let n = GetWindowTextW(hwnd, &mut buf);
        if n > 0 {
            String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())])
                .trim()
                .to_string()
        } else {
            String::new()
        }
    }
}

fn is_own_overlay(hwnd: HWND) -> bool {
    unsafe {
        let mut cls = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut cls);
        n > 0 && String::from_utf16_lossy(&cls[..n as usize]) == crate::uia::OVERLAY_CLASS_NAME
    }
}

/// Checks UAC/Winlogon secure desktop and UIPI integrity level before sending input (`<0.1ms`).
pub fn check_uipi_and_desktop(target_hwnd: isize) -> Result<(), PreflightBlock> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            match OpenInputDesktop(DF_ALLOWOTHERACCOUNTHOOK, false, DESKTOP_READOBJECTS) {
                Ok(hdesk) => {
                    let _ = CloseDesktop(hdesk);
                }
                Err(_) => return Err(PreflightBlock::SecureDesktop),
            }
        }

        let probe_hwnd = if target_hwnd != 0 {
            HWND(target_hwnd as *mut c_void)
        } else {
            fg
        };
        if probe_hwnd.0.is_null() {
            return Ok(());
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(probe_hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return Ok(());
        }
        let (own_il, own_uiaccess) = own_integrity_and_uiaccess();
        if own_uiaccess {
            return Ok(());
        }
        match process_integrity_rid(pid) {
            IntegrityProbe::Rid(target_il) => {
                if is_uipi_blocked(target_il, own_il, own_uiaccess) {
                    let exe = query_process_exe(pid);
                    let label = if exe.is_empty() {
                        format!("pid={pid}")
                    } else {
                        exe
                    };
                    return Err(PreflightBlock::UipiBlocked(format!(
                        "{label} (il=0x{target_il:x} > own=0x{own_il:x})"
                    )));
                }
            }
            IntegrityProbe::AccessDenied => {
                if is_uipi_access_denied_blocked(own_il, own_uiaccess)
                    && IsWindow(probe_hwnd).as_bool()
                {
                    let exe = query_process_exe(pid);
                    let label = if exe.is_empty() {
                        format!("pid={pid}")
                    } else {
                        exe
                    };
                    return Err(PreflightBlock::UipiBlocked(format!(
                        "{label} (access_denied, likely High-IL/SYSTEM; own=0x{own_il:x})"
                    )));
                }
            }
            IntegrityProbe::Unavailable => {}
        }
    }
    Ok(())
}

pub(crate) fn is_same_or_related_window(
    top_hwnd: isize,
    expected_hwnd: isize,
    top_owner: isize,
    top_pid: u32,
    expected_pid: u32,
) -> bool {
    if top_hwnd == expected_hwnd || top_owner == expected_hwnd {
        return true;
    }
    top_pid != 0 && expected_pid != 0 && top_pid == expected_pid
}

/// Checks whether `(x, y)` hits `expected_hwnd` (allowing our own overlay and same-PID popups).
pub fn check_point_occlusion(x: i32, y: i32, expected_hwnd: isize) -> Result<(), PreflightBlock> {
    if expected_hwnd == 0 {
        return Ok(());
    }
    unsafe {
        let hit = WindowFromPoint(POINT { x, y });
        if hit.0.is_null() {
            return Ok(());
        }
        let root = GetAncestor(hit, GA_ROOT);
        let top = if !root.0.is_null() { root } else { hit };
        if is_own_overlay(top) || is_own_overlay(hit) {
            return Ok(());
        }
        let mut top_pid: u32 = 0;
        GetWindowThreadProcessId(top, Some(&mut top_pid));
        if top_pid == std::process::id() {
            return Ok(());
        }
        let expected = HWND(expected_hwnd as *mut c_void);
        let mut expected_pid: u32 = 0;
        GetWindowThreadProcessId(expected, Some(&mut expected_pid));
        let top_owner = GetWindow(top, GW_OWNER)
            .map(|h| h.0 as isize)
            .unwrap_or(0);
        if is_same_or_related_window(
            top.0 as isize,
            expected_hwnd,
            top_owner,
            top_pid,
            expected_pid,
        ) {
            return Ok(());
        }
        Err(PreflightBlock::Occluded {
            by_exe: query_process_exe(top_pid),
            by_title: query_window_title(top),
        })
    }
}

struct HighResTimer(Option<HANDLE>);

impl Drop for HighResTimer {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

thread_local! {
    static WAIT_TIMER: RefCell<HighResTimer> = RefCell::new(HighResTimer(unsafe {
        CreateWaitableTimerExW(
            None,
            PCWSTR::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS.0,
        )
        .ok()
        .filter(|h| !h.is_invalid())
    }));
}

/// High-resolution relative sleep (~0.5ms precision) via `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`,
/// falling back cleanly to `thread::sleep` if the timer cannot be created or armed.
pub fn precise_sleep_ms(ms: u64) {
    if ms == 0 {
        return;
    }
    let waited = WAIT_TIMER.with(|cell| {
        let borrow = cell.borrow();
        let Some(h) = borrow.0 else {
            return false;
        };
        let due_100ns = -(ms.min(60_000) as i64).saturating_mul(10_000);
        unsafe {
            if SetWaitableTimer(h, &due_100ns, 0, None, None, false).is_err() {
                return false;
            }
            let wait_ms = (ms.min(u32::MAX as u64 - 250) as u32).saturating_add(250);
            WaitForSingleObject(h, wait_ms) == WAIT_OBJECT_0
        }
    });
    if !waited {
        thread::sleep(Duration::from_millis(ms));
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub(crate) fn scale_abs_coord(val: i32, origin: i32, span: i32) -> i32 {
    let denom = (span - 1).max(1) as f64;
    let scaled = (((val - origin) as f64 * 65535.0) / denom).round() as i32;
    scaled.clamp(0, 65535)
}

fn abs_coords(x: i32, y: i32) -> (i32, i32) {
    let m = get_screen_metrics();
    (
        scale_abs_coord(x, m.virt_x, m.virt_w),
        scale_abs_coord(y, m.virt_y, m.virt_h),
    )
}

fn send_inputs(inputs: &[INPUT]) -> Result<(), String> {
    if inputs.is_empty() {
        return Ok(());
    }
    unsafe {
        let sent = SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
        if sent as usize != inputs.len() {
            return Err(format!(
                "SendInput sent {sent}/{} events (blocked by elevated window/UIPI?)",
                inputs.len()
            ));
        }
    }
    Ok(())
}

const BTN_MASK_LEFT: u8 = 1 << 0;
const BTN_MASK_RIGHT: u8 = 1 << 1;
const BTN_MASK_MIDDLE: u8 = 1 << 2;
const BTN_MASK_X1: u8 = 1 << 3;
const BTN_MASK_X2: u8 = 1 << 4;
const MAX_HELD_KEYS: usize = 32;
const MAX_SMOOTH_SCROLL_CHUNKS: usize = 16;

static HELD_MOUSE_MASK: AtomicU8 = AtomicU8::new(0);
static HELD_KEYS: OnceLock<Mutex<Vec<KeySpec>>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseBtn {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

impl MouseBtn {
    pub fn parse(button: &str) -> Result<Self, String> {
        match button.trim().to_ascii_lowercase().as_str() {
            "" | "left" | "lmb" => Ok(Self::Left),
            "right" | "rmb" => Ok(Self::Right),
            "middle" | "mmb" => Ok(Self::Middle),
            "x1" | "back" | "mouse4" => Ok(Self::X1),
            "x2" | "forward" | "mouse5" => Ok(Self::X2),
            other => Err(format!("Unsupported mouse button: '{other}'")),
        }
    }

    pub(crate) fn mask(self) -> u8 {
        match self {
            Self::Left => BTN_MASK_LEFT,
            Self::Right => BTN_MASK_RIGHT,
            Self::Middle => BTN_MASK_MIDDLE,
            Self::X1 => BTN_MASK_X1,
            Self::X2 => BTN_MASK_X2,
        }
    }

    pub(crate) fn flags_and_data(self) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS, u32) {
        match self {
            Self::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
            Self::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
            Self::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
            Self::X1 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON1 as u32),
            Self::X2 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON2 as u32),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeySpec {
    pub vk: VIRTUAL_KEY,
    pub extended: bool,
    pub implicit_shift: bool,
}

fn held_keys_mutex() -> &'static Mutex<Vec<KeySpec>> {
    HELD_KEYS.get_or_init(|| Mutex::new(Vec::new()))
}

fn record_held_key(spec: KeySpec) {
    if let Ok(mut guard) = held_keys_mutex().lock() {
        if !guard
            .iter()
            .any(|k| k.vk == spec.vk && k.extended == spec.extended)
            && guard.len() < MAX_HELD_KEYS
        {
            guard.push(spec);
        }
    }
}

fn forget_held_key(spec: KeySpec) {
    if let Ok(mut guard) = held_keys_mutex().lock() {
        guard.retain(|k| !(k.vk == spec.vk && k.extended == spec.extended));
    }
}

fn abort_error(_state: &AppState) -> String {
    "ABORTED_BY_USER_ESC".into()
}

fn sleep_abortable_ms(total_ms: u64, state: &AppState) -> Result<(), String> {
    let mut remaining = total_ms;
    while remaining > 0 {
        if state.is_aborted() {
            return Err(abort_error(state));
        }
        let slice = remaining.min(10);
        precise_sleep_ms(slice);
        remaining -= slice;
    }
    if state.is_aborted() {
        return Err(abort_error(state));
    }
    Ok(())
}

fn mouse_input(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: SKYD_EXTRA_INFO, // 'SKYD' tag
            },
        },
    }
}

fn vk_to_scan(vk: VIRTUAL_KEY) -> u16 {
    if vk.0 == 0 || vk == VK_NONAME {
        return 0;
    }
    unsafe {
        // Use US layout first for deterministic AT Set-1 hardware scan codes across RU/EN layouts.
        let us_hkl = HKL(0x0409_0409usize as *mut c_void);
        let mut sc = MapVirtualKeyExW(vk.0 as u32, MAPVK_VK_TO_VSC, us_hkl) as u16;
        if sc == 0 {
            let active = GetKeyboardLayout(0);
            if !active.0.is_null() {
                sc = MapVirtualKeyExW(vk.0 as u32, MAPVK_VK_TO_VSC, active) as u16;
            }
        }
        sc
    }
}

fn key_input(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    let resolved_scan = if scan == 0 && (flags.0 & KEYEVENTF_UNICODE.0) == 0 && vk.0 != 0 {
        vk_to_scan(vk)
    } else {
        scan
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: resolved_scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: SKYD_EXTRA_INFO,
            },
        },
    }
}

fn key_spec_down(spec: KeySpec) -> INPUT {
    let flags = if spec.extended {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    key_input(spec.vk, 0, flags)
}

fn key_spec_up(spec: KeySpec) -> INPUT {
    let flags = if spec.extended {
        KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP
    } else {
        KEYEVENTF_KEYUP
    };
    key_input(spec.vk, 0, flags)
}

pub fn get_cursor_pos() -> Option<POINT> {
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt).ok().map(|_| pt) }
}

pub fn restore_cursor_pos(orig: POINT) -> Result<(), String> {
    let (ox, oy) = abs_coords(orig.x, orig.y);
    send_inputs(&[mouse_input(
        ox,
        oy,
        0,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
    )])
}

pub(crate) fn build_atomic_click_batch(
    x: i32,
    y: i32,
    button: MouseBtn,
    count: u32,
    modifiers: &[KeySpec],
    orig: POINT,
) -> Vec<INPUT> {
    let (tx, ty) = abs_coords(x, y);
    let (ox, oy) = abs_coords(orig.x, orig.y);
    let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    let (down_flag, up_flag, mouse_data) = button.flags_and_data();
    let clicks = count.clamp(1, 3) as usize;
    let mut batch = Vec::with_capacity(modifiers.len() * 2 + 2 + clicks * 2);
    for &m in modifiers {
        batch.push(key_spec_down(m));
    }
    batch.push(mouse_input(tx, ty, 0, move_flags));
    for _ in 0..clicks {
        batch.push(mouse_input(0, 0, mouse_data, down_flag));
        batch.push(mouse_input(0, 0, mouse_data, up_flag));
    }
    batch.push(mouse_input(ox, oy, 0, move_flags));
    for &m in modifiers.iter().rev() {
        batch.push(key_spec_up(m));
    }
    batch
}

/// Tier 2A: Single-call atomic `SendInput` warp -> click(s) -> restore `orig`.
/// Keeps the visible hardware cursor parked at `orig` without jumping or blinking.
pub fn atomic_click_at(
    x: i32,
    y: i32,
    button: MouseBtn,
    count: u32,
    modifiers: &[KeySpec],
    orig: POINT,
) -> Result<(), String> {
    let batch = build_atomic_click_batch(x, y, button, count, modifiers, orig);
    let res = send_inputs(&batch);
    if res.is_err() && !modifiers.is_empty() {
        release_all_held_inputs();
    }
    res
}

pub(crate) fn build_scroll_deltas(detents: i32, pixels: i32) -> Vec<i32> {
    if pixels == 0 {
        if detents == 0 {
            return Vec::new();
        }
        return vec![detents.saturating_mul(120)];
    }
    let total = detents.saturating_mul(120).saturating_add(pixels);
    if total == 0 {
        return Vec::new();
    }
    let abs_total = total.unsigned_abs();
    let chunks = ((abs_total.saturating_add(59)) / 60).clamp(1, MAX_SMOOTH_SCROLL_CHUNKS as u32) as i32;
    let base = total / chunks;
    let rem = total % chunks;
    let mut out = Vec::with_capacity(chunks as usize);
    for i in 0..chunks {
        let extra = if i < rem.abs() { rem.signum() } else { 0 };
        out.push(base + extra);
    }
    out
}

pub(crate) fn build_atomic_scroll_batch(
    x: Option<i32>,
    y: Option<i32>,
    dx: i32,
    dy: i32,
    pixel_dx: i32,
    pixel_dy: i32,
    modifiers: &[KeySpec],
    orig: POINT,
) -> Vec<INPUT> {
    let y_deltas = build_scroll_deltas(dy, pixel_dy);
    let x_deltas = build_scroll_deltas(dx, pixel_dx);
    if y_deltas.is_empty() && x_deltas.is_empty() {
        return Vec::new();
    }
    let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    let warp = x.zip(y);
    let mut batch = Vec::with_capacity(
        modifiers.len() * 2 + y_deltas.len() + x_deltas.len() + if warp.is_some() { 2 } else { 0 },
    );
    for &m in modifiers {
        batch.push(key_spec_down(m));
    }
    if let Some((px, py)) = warp {
        let (tx, ty) = abs_coords(px, py);
        batch.push(mouse_input(tx, ty, 0, move_flags));
    }
    for d in y_deltas {
        batch.push(mouse_input(0, 0, d as u32, MOUSEEVENTF_WHEEL));
    }
    for d in x_deltas {
        batch.push(mouse_input(0, 0, d as u32, MOUSEEVENTF_HWHEEL));
    }
    if warp.is_some() {
        let (ox, oy) = abs_coords(orig.x, orig.y);
        batch.push(mouse_input(ox, oy, 0, move_flags));
    }
    for &m in modifiers.iter().rev() {
        batch.push(key_spec_up(m));
    }
    batch
}

/// Tier 2A: Single-call atomic `SendInput` scroll (supports `dx`/`dy` detents, smooth `pixel_dx`/`pixel_dy`, and modifiers).
pub fn atomic_scroll_at(
    x: Option<i32>,
    y: Option<i32>,
    dx: i32,
    dy: i32,
    pixel_dx: i32,
    pixel_dy: i32,
    modifiers: &[KeySpec],
    orig: POINT,
) -> Result<(), String> {
    let batch = build_atomic_scroll_batch(x, y, dx, dy, pixel_dx, pixel_dy, modifiers, orig);
    if batch.is_empty() {
        return Ok(());
    }
    let res = send_inputs(&batch);
    if res.is_err() && !modifiers.is_empty() {
        release_all_held_inputs();
    }
    res
}

fn make_pen_frame(x: i32, y: i32, pointer_flags: POINTER_FLAGS, barrel: bool) -> POINTER_TYPE_INFO {
    let mut info = POINTER_INFO::default();
    info.pointerType = PT_PEN;
    info.pointerId = 0;
    info.pointerFlags = pointer_flags;
    info.ptPixelLocation = POINT { x, y };
    let pen = POINTER_PEN_INFO {
        pointerInfo: info,
        penFlags: if barrel { PEN_FLAG_BARREL } else { 0 },
        ..Default::default()
    };
    POINTER_TYPE_INFO {
        r#type: PT_PEN,
        Anonymous: POINTER_TYPE_INFO_0 { penInfo: pen },
    }
}

/// Tier 2B synthetic pen device (`PT_PEN`, `POINTER_FEEDBACK_NONE`).
/// Windows hides the hardware white cursor while active so only `overlay.rs`'s AI cursor shows.
pub struct SyntheticPen {
    device: HSYNTHETICPOINTERDEVICE,
    in_range: bool,
    in_contact: bool,
    barrel: bool,
    last_x: i32,
    last_y: i32,
}

impl SyntheticPen {
    pub fn new() -> Result<Self, String> {
        let device = unsafe { CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_NONE) }
            .map_err(|e| format!("CreateSyntheticPointerDevice(PT_PEN) failed: {e}"))?;
        if device.is_invalid() {
            return Err("CreateSyntheticPointerDevice(PT_PEN) returned invalid handle".into());
        }
        Ok(Self {
            device,
            in_range: false,
            in_contact: false,
            barrel: false,
            last_x: 0,
            last_y: 0,
        })
    }

    fn inject(&mut self, x: i32, y: i32, flags: POINTER_FLAGS, barrel: bool) -> Result<(), String> {
        let frame = make_pen_frame(x, y, flags, barrel);
        unsafe { InjectSyntheticPointerInput(self.device, &[frame]) }
            .map_err(|e| format!("InjectSyntheticPointerInput failed: {e}"))?;
        self.last_x = x;
        self.last_y = y;
        self.in_range = (flags.0 & POINTER_FLAG_INRANGE.0) != 0;
        self.in_contact = (flags.0 & POINTER_FLAG_INCONTACT.0) != 0;
        self.barrel = if self.in_contact { barrel } else { false };
        Ok(())
    }

    fn release_contact_and_range(&mut self) {
        if self.in_contact {
            let _ = self.inject(
                self.last_x,
                self.last_y,
                POINTER_FLAG_UP | POINTER_FLAG_INRANGE,
                self.barrel,
            );
            self.in_contact = false;
            self.barrel = false;
        }
        if self.in_range {
            let _ = self.inject(self.last_x, self.last_y, POINTER_FLAG_UPDATE, false);
            self.in_range = false;
            self.barrel = false;
        }
    }

    #[allow(dead_code)]
    pub fn pen_hover(
        &mut self,
        x: i32,
        y: i32,
        dwell_ms: u64,
        keep_in_range: bool,
    ) -> Result<(), String> {
        self.hover_inner(x, y, dwell_ms, keep_in_range, None)
    }

    pub fn pen_hover_abortable(
        &mut self,
        x: i32,
        y: i32,
        dwell_ms: u64,
        keep_in_range: bool,
        state: &AppState,
    ) -> Result<(), String> {
        self.hover_inner(x, y, dwell_ms, keep_in_range, Some(state))
    }

    fn hover_inner(
        &mut self,
        x: i32,
        y: i32,
        dwell_ms: u64,
        keep_in_range: bool,
        state: Option<&AppState>,
    ) -> Result<(), String> {
        let flags = if self.in_contact {
            POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
        } else {
            POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE
        };
        let barrel = if self.in_contact { self.barrel } else { false };
        self.inject(x, y, flags, barrel)?;
        if dwell_ms > 0 {
            if let Some(st) = state {
                let res = sleep_abortable_ms(dwell_ms, st);
                if res.is_err() {
                    if !keep_in_range && !self.in_contact {
                        let _ = self.inject(x, y, POINTER_FLAG_UPDATE, false);
                    }
                    return res;
                }
            } else {
                precise_sleep_ms(dwell_ms);
            }
        }
        if !keep_in_range && !self.in_contact {
            self.inject(x, y, POINTER_FLAG_UPDATE, false)?;
        }
        Ok(())
    }

    pub fn pen_click(
        &mut self,
        x: i32,
        y: i32,
        button: MouseBtn,
        modifiers: &[KeySpec],
    ) -> Result<(), String> {
        let barrel = match button {
            MouseBtn::Left => false,
            MouseBtn::Right => true,
            _ => {
                return Err(
                    "PT_PEN supports only left/right clicks; use atomic_click_at for middle/x1/x2"
                        .into(),
                );
            }
        };
        if !modifiers.is_empty() {
            let down: Vec<INPUT> = modifiers.iter().copied().map(key_spec_down).collect();
            send_inputs(&down)?;
            for &m in modifiers {
                record_held_key(m);
            }
        }
        let click_res = (|| -> Result<(), String> {
            if self.in_contact {
                let _ = self.inject(
                    self.last_x,
                    self.last_y,
                    POINTER_FLAG_UP | POINTER_FLAG_INRANGE,
                    self.barrel,
                );
            }
            self.inject(x, y, POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE, false)?;
            precise_sleep_ms(8);
            self.inject(
                x,
                y,
                POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                barrel,
            )?;
            precise_sleep_ms(12);
            self.inject(x, y, POINTER_FLAG_UP | POINTER_FLAG_INRANGE, barrel)?;
            Ok(())
        })();
        if click_res.is_err() && self.in_contact {
            let _ = self.inject(x, y, POINTER_FLAG_UP | POINTER_FLAG_INRANGE, barrel);
        }
        let mod_res = if !modifiers.is_empty() {
            let up: Vec<INPUT> = modifiers.iter().rev().copied().map(key_spec_up).collect();
            let r = send_inputs(&up);
            for &m in modifiers {
                forget_held_key(m);
            }
            r
        } else {
            Ok(())
        };
        if click_res.is_err() || mod_res.is_err() {
            self.release_contact_and_range();
            if mod_res.is_err() {
                release_all_held_inputs();
            }
        }
        click_res.and(mod_res)
    }

    pub fn pen_drag(
        &mut self,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        button: MouseBtn,
        modifiers: &[KeySpec],
        duration_ms: u64,
        state: &AppState,
    ) -> Result<(), String> {
        let barrel = match button {
            MouseBtn::Left => false,
            MouseBtn::Right => true,
            _ => {
                return Err(
                    "PT_PEN supports only left/right drags; use drag_mouse_ex for middle/x1/x2"
                        .into(),
                );
            }
        };
        if !modifiers.is_empty() {
            let down: Vec<INPUT> = modifiers.iter().copied().map(key_spec_down).collect();
            send_inputs(&down)?;
            for &m in modifiers {
                record_held_key(m);
            }
        }
        let drag_res = (|| -> Result<(), String> {
            if self.in_contact {
                let _ = self.inject(
                    self.last_x,
                    self.last_y,
                    POINTER_FLAG_UP | POINTER_FLAG_INRANGE,
                    self.barrel,
                );
            }
            self.inject(x1, y1, POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE, false)?;
            self.inject(
                x1,
                y1,
                POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                barrel,
            )?;

            // 10px breakout defeats win32k DefWindowProcW tap-slop buffering on legacy Win32 windows.
            let dx = (x2 - x1) as f64;
            let dy = (y2 - y1) as f64;
            let dist = (dx * dx + dy * dy).sqrt();
            let (start_x, start_y) = if dist >= 10.0 {
                let bx = x1 + ((dx * 10.0) / dist).round() as i32;
                let by = y1 + ((dy * 10.0) / dist).round() as i32;
                self.inject(
                    bx,
                    by,
                    POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                    barrel,
                )?;
                (bx, by)
            } else {
                (x1, y1)
            };
            sleep_abortable_ms(20, state)?;

            let steps = (duration_ms / 10).clamp(12, 60) as usize;
            let step_ms = (duration_ms / steps as u64).max(1);
            for i in 1..=steps {
                if state.is_aborted() {
                    return Err(abort_error(state));
                }
                let t = i as f64 / steps as f64;
                let cx = start_x + ((x2 - start_x) as f64 * t).round() as i32;
                let cy = start_y + ((y2 - start_y) as f64 * t).round() as i32;
                self.inject(
                    cx,
                    cy,
                    POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                    barrel,
                )?;
                sleep_abortable_ms(step_ms, state)?;
            }
            // Ensure exact final coordinate and 25ms pre-drop settle for HTML5/DnD drop targets.
            self.inject(
                x2,
                y2,
                POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                barrel,
            )?;
            sleep_abortable_ms(25, state)?;
            Ok(())
        })();

        let up_res = if self.in_contact {
            self.inject(
                self.last_x,
                self.last_y,
                POINTER_FLAG_UP | POINTER_FLAG_INRANGE,
                barrel,
            )
        } else {
            Ok(())
        };
        if !state.is_aborted() {
            precise_sleep_ms(10);
        }
        if self.in_range {
            let _ = self.inject(self.last_x, self.last_y, POINTER_FLAG_UPDATE, false);
        }
        let mod_res = if !modifiers.is_empty() {
            let up: Vec<INPUT> = modifiers.iter().rev().copied().map(key_spec_up).collect();
            let r = send_inputs(&up);
            for &m in modifiers {
                forget_held_key(m);
            }
            r
        } else {
            Ok(())
        };
        if mod_res.is_err() {
            release_all_held_inputs();
        }
        drag_res.and(up_res).and(mod_res)
    }

    #[allow(dead_code)]
    pub fn pen_leave_and_restore(
        &mut self,
        orig: POINT,
        restore_cursor: bool,
    ) -> Result<(), String> {
        self.release_contact_and_range();
        if restore_cursor {
            restore_cursor_pos(orig)?;
        }
        Ok(())
    }

    fn down_at(&mut self, x: Option<i32>, y: Option<i32>, button: MouseBtn) -> Result<(), String> {
        let barrel = match button {
            MouseBtn::Left => false,
            MouseBtn::Right => true,
            _ => return Err("PT_PEN supports only left/right mouse_down".into()),
        };
        let (tx, ty) = match x.zip(y) {
            Some(pt) => pt,
            None if self.in_range => (self.last_x, self.last_y),
            None => {
                let cur = get_cursor_pos().unwrap_or(POINT { x: self.last_x, y: self.last_y });
                (cur.x, cur.y)
            }
        };
        if self.in_contact {
            let _ = self.inject(
                self.last_x,
                self.last_y,
                POINTER_FLAG_UP | POINTER_FLAG_INRANGE,
                self.barrel,
            );
        }
        self.inject(tx, ty, POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE, false)?;
        self.inject(
            tx,
            ty,
            POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
            barrel,
        )
    }

    fn up_at(&mut self, x: Option<i32>, y: Option<i32>, button: MouseBtn) -> Result<(), String> {
        let barrel = matches!(button, MouseBtn::Right);
        let (tx, ty) = x.zip(y).unwrap_or((self.last_x, self.last_y));
        if self.in_contact {
            self.inject(tx, ty, POINTER_FLAG_UP | POINTER_FLAG_INRANGE, barrel)?;
        }
        Ok(())
    }
}

impl Drop for SyntheticPen {
    fn drop(&mut self) {
        self.release_contact_and_range();
        if !self.device.is_invalid() {
            unsafe {
                DestroySyntheticPointerDevice(self.device);
            }
            self.device = HSYNTHETICPOINTERDEVICE::default();
        }
    }
}

thread_local! {
    static THREAD_PEN: RefCell<Option<SyntheticPen>> = const { RefCell::new(None) };
}

fn with_thread_pen<T, F>(f: F) -> Result<T, String>
where
    F: FnOnce(&mut SyntheticPen) -> Result<T, String>,
{
    THREAD_PEN.with(|cell| {
        let mut guard = cell.borrow_mut();
        if guard.is_none() {
            *guard = Some(SyntheticPen::new()?);
        }
        let pen = guard.as_mut().expect("SyntheticPen initialized");
        f(pen)
    })
}

fn release_thread_pen_if_active() {
    THREAD_PEN.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            if let Some(pen) = guard.as_mut() {
                pen.release_contact_and_range();
            }
        }
    });
}

#[allow(dead_code)]
pub fn pen_hover(x: i32, y: i32, dwell_ms: u64, keep_in_range: bool) -> Result<(), String> {
    with_thread_pen(|pen| pen.pen_hover(x, y, dwell_ms, keep_in_range))
}

pub fn pen_hover_abortable(
    x: i32,
    y: i32,
    dwell_ms: u64,
    keep_in_range: bool,
    state: &AppState,
) -> Result<(), String> {
    with_thread_pen(|pen| pen.pen_hover_abortable(x, y, dwell_ms, keep_in_range, state))
}

pub fn pen_click(
    x: i32,
    y: i32,
    button: MouseBtn,
    modifiers: &[KeySpec],
) -> Result<(), String> {
    with_thread_pen(|pen| pen.pen_click(x, y, button, modifiers))
}

pub fn pen_drag(
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    button: MouseBtn,
    modifiers: &[KeySpec],
    duration_ms: u64,
    state: &AppState,
) -> Result<(), String> {
    with_thread_pen(|pen| pen.pen_drag(x1, y1, x2, y2, button, modifiers, duration_ms, state))
}

pub fn pen_in_contact() -> bool {
    THREAD_PEN.with(|cell| cell.borrow().as_ref().is_some_and(|p| p.in_contact))
}

pub fn has_held_mouse_buttons() -> bool {
    HELD_MOUSE_MASK.load(Ordering::Acquire) != 0
}

pub fn send_input_move_abs(x: i32, y: i32) -> Result<(), String> {
    let (ax, ay) = abs_coords(x, y);
    send_inputs(&[mouse_input(
        ax,
        ay,
        0,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
    )])
}

pub fn pen_leave_and_restore(orig: POINT, restore_cursor: bool) -> Result<(), String> {
    let leave_res = THREAD_PEN.with(|cell| {
        let mut guard = cell.borrow_mut();
        if let Some(pen) = guard.as_mut() {
            pen.release_contact_and_range();
        }
        Ok::<(), String>(())
    });
    let restore_res = if restore_cursor {
        restore_cursor_pos(orig)
    } else {
        Ok(())
    };
    leave_res.and(restore_res)
}

pub fn mouse_down(
    x: Option<i32>,
    y: Option<i32>,
    button: MouseBtn,
    modifiers: &[KeySpec],
) -> Result<(), String> {
    if !modifiers.is_empty() {
        let down: Vec<INPUT> = modifiers.iter().copied().map(key_spec_down).collect();
        send_inputs(&down)?;
        for &m in modifiers {
            record_held_key(m);
        }
    }
    let res = match button {
        MouseBtn::Left | MouseBtn::Right => with_thread_pen(|pen| pen.down_at(x, y, button)),
        MouseBtn::Middle | MouseBtn::X1 | MouseBtn::X2 => {
            let (down_flag, _, mouse_data) = button.flags_and_data();
            let mut batch = Vec::with_capacity(2);
            if let Some((px, py)) = x.zip(y) {
                let (tx, ty) = abs_coords(px, py);
                batch.push(mouse_input(
                    tx,
                    ty,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                ));
            }
            batch.push(mouse_input(0, 0, mouse_data, down_flag));
            let r = send_inputs(&batch);
            if r.is_ok() {
                HELD_MOUSE_MASK.fetch_or(button.mask(), Ordering::AcqRel);
            }
            r
        }
    };
    if res.is_err() && !modifiers.is_empty() {
        release_all_held_inputs();
    }
    res
}

pub fn mouse_up(
    x: Option<i32>,
    y: Option<i32>,
    button: MouseBtn,
    modifiers: &[KeySpec],
) -> Result<(), String> {
    let pen_held = matches!(button, MouseBtn::Left | MouseBtn::Right)
        && THREAD_PEN.with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|p| p.in_contact)
                .unwrap_or(false)
        });
    let up_res = if pen_held {
        with_thread_pen(|pen| pen.up_at(x, y, button))
    } else {
        let (_, up_flag, mouse_data) = button.flags_and_data();
        let mut batch = Vec::with_capacity(2);
        if let Some((px, py)) = x.zip(y) {
            let (tx, ty) = abs_coords(px, py);
            batch.push(mouse_input(
                tx,
                ty,
                0,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            ));
        }
        batch.push(mouse_input(0, 0, mouse_data, up_flag));
        let r = send_inputs(&batch);
        HELD_MOUSE_MASK.fetch_and(!button.mask(), Ordering::AcqRel);
        r
    };
    let mod_res = if !modifiers.is_empty() {
        let up: Vec<INPUT> = modifiers.iter().rev().copied().map(key_spec_up).collect();
        let r = send_inputs(&up);
        for &m in modifiers {
            forget_held_key(m);
        }
        r
    } else {
        Ok(())
    };
    if mod_res.is_err() {
        release_all_held_inputs();
    }
    up_res.and(mod_res)
}

/// Hybrid zero-cursor-hijack drag:
/// - `Left` / `Right` -> Tier 2B `PT_PEN` (`POINTER_FEEDBACK_NONE`) + restore `orig`.
/// - `Middle` / `X1` / `X2` -> Tier 3 `'SKYD'` `SendInput` drag + restore `orig`.
pub fn drag_mouse_ex(
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    button: MouseBtn,
    modifiers: &[KeySpec],
    duration_ms: u64,
    orig: POINT,
    state: &AppState,
) -> Result<(), String> {
    if matches!(button, MouseBtn::Left | MouseBtn::Right) {
        let drag_res = pen_drag(x1, y1, x2, y2, button, modifiers, duration_ms, state);
        let restore_res = pen_leave_and_restore(orig, true);
        return drag_res.and(restore_res);
    }

    let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    let (down_flag, up_flag, mouse_data) = button.flags_and_data();
    if !modifiers.is_empty() {
        let down: Vec<INPUT> = modifiers.iter().copied().map(key_spec_down).collect();
        send_inputs(&down)?;
        for &m in modifiers {
            record_held_key(m);
        }
    }

    let drag_res = (|| -> Result<(), String> {
        let (sx, sy) = abs_coords(x1, y1);
        send_inputs(&[mouse_input(sx, sy, 0, move_flags)])?;
        sleep_abortable_ms(10, state)?;
        send_inputs(&[mouse_input(0, 0, mouse_data, down_flag)])?;
        HELD_MOUSE_MASK.fetch_or(button.mask(), Ordering::AcqRel);

        let dx = (x2 - x1) as f64;
        let dy = (y2 - y1) as f64;
        let dist = (dx * dx + dy * dy).sqrt();
        let (start_x, start_y) = if dist >= 10.0 {
            let bx = x1 + ((dx * 10.0) / dist).round() as i32;
            let by = y1 + ((dy * 10.0) / dist).round() as i32;
            let (abx, aby) = abs_coords(bx, by);
            send_inputs(&[mouse_input(abx, aby, 0, move_flags)])?;
            (bx, by)
        } else {
            (x1, y1)
        };
        sleep_abortable_ms(20, state)?;

        let steps = (duration_ms / 10).clamp(12, 60) as usize;
        let step_ms = (duration_ms / steps as u64).max(1);
        for i in 1..=steps {
            if state.is_aborted() {
                return Err(abort_error(state));
            }
            let t = i as f64 / steps as f64;
            let cx = start_x + ((x2 - start_x) as f64 * t).round() as i32;
            let cy = start_y + ((y2 - start_y) as f64 * t).round() as i32;
            let (acx, acy) = abs_coords(cx, cy);
            send_inputs(&[mouse_input(acx, acy, 0, move_flags)])?;
            sleep_abortable_ms(step_ms, state)?;
        }
        let (ex, ey) = abs_coords(x2, y2);
        send_inputs(&[mouse_input(ex, ey, 0, move_flags)])?;
        sleep_abortable_ms(25, state)?;
        Ok(())
    })();

    let had_held =
        (HELD_MOUSE_MASK.fetch_and(!button.mask(), Ordering::AcqRel) & button.mask()) != 0;
    let up_res = if had_held {
        let r = send_inputs(&[mouse_input(0, 0, mouse_data, up_flag)]);
        if r.is_err() {
            HELD_MOUSE_MASK.fetch_or(button.mask(), Ordering::AcqRel);
        }
        r
    } else {
        Ok(())
    };
    let mod_res = if !modifiers.is_empty() {
        let up: Vec<INPUT> = modifiers.iter().rev().copied().map(key_spec_up).collect();
        let r = send_inputs(&up);
        for &m in modifiers {
            forget_held_key(m);
        }
        r
    } else {
        Ok(())
    };
    let restore_res = restore_cursor_pos(orig);
    if up_res.is_err() || mod_res.is_err() {
        release_all_held_inputs();
    }
    drag_res.and(up_res).and(mod_res).and(restore_res)
}

pub fn move_mouse(x: i32, y: i32) -> Result<(), String> {
    unsafe {
        let _ = SetCursorPos(x, y);
    }
    let (ax, ay) = abs_coords(x, y);
    send_inputs(&[mouse_input(
        ax,
        ay,
        0,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
    )])?;
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() && ((pt.x - x).abs() > 1 || (pt.y - y).abs() > 1) {
            let _ = SetCursorPos(x, y);
        }
    }
    Ok(())
}

#[allow(dead_code)]
pub fn click_mouse(x: i32, y: i32, button: &str, count: u32) -> Result<(), String> {
    let btn = MouseBtn::parse(button).unwrap_or(MouseBtn::Left);
    let (down, up, data) = btn.flags_and_data();
    move_mouse(x, y)?;
    precise_sleep_ms(3);

    let clicks = count.clamp(1, 3);
    for i in 0..clicks {
        send_inputs(&[mouse_input(0, 0, data, down), mouse_input(0, 0, data, up)])?;
        if i + 1 < clicks {
            precise_sleep_ms(30);
        }
    }
    Ok(())
}

#[allow(dead_code)]
pub fn drag_mouse(x1: i32, y1: i32, x2: i32, y2: i32, button: &str, state: &AppState) -> Result<(), String> {
    let btn = MouseBtn::parse(button).unwrap_or(MouseBtn::Left);
    let (down, up, data) = btn.flags_and_data();
    move_mouse(x1, y1)?;
    precise_sleep_ms(10);
    send_inputs(&[mouse_input(0, 0, data, down)])?;
    HELD_MOUSE_MASK.fetch_or(btn.mask(), Ordering::AcqRel);
    let drag_res = (|| -> Result<(), String> {
        let steps = 12;
        for i in 1..=steps {
            if state.is_aborted() {
                return Err(abort_error(state));
            }
            let t = i as f32 / steps as f32;
            let cx = x1 + ((x2 - x1) as f32 * t) as i32;
            let cy = y1 + ((y2 - y1) as f32 * t) as i32;
            move_mouse(cx, cy)?;
            precise_sleep_ms(6);
        }
        Ok(())
    })();
    let up_res = send_inputs(&[mouse_input(0, 0, data, up)]);
    HELD_MOUSE_MASK.fetch_and(!btn.mask(), Ordering::AcqRel);
    drag_res.and(up_res)
}

pub fn scroll_mouse(x: Option<i32>, y: Option<i32>, dx: i32, dy: i32) -> Result<(), String> {
    if let (Some(px), Some(py)) = (x, y) {
        move_mouse(px, py)?;
        precise_sleep_ms(4);
    }
    let mut events = Vec::new();
    if dy != 0 {
        let delta = dy.saturating_mul(120) as u32;
        events.push(mouse_input(0, 0, delta, MOUSEEVENTF_WHEEL));
    }
    if dx != 0 {
        let delta = dx.saturating_mul(120) as u32;
        events.push(mouse_input(0, 0, delta, MOUSEEVENTF_HWHEEL));
    }
    send_inputs(&events)
}

pub fn type_text(text: &str, state: &AppState) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    // Batched Unicode SendInput: works for Cyrillic/Russian & English in any keyboard layout,
    // without touching the clipboard or leaking secrets into Windows Clipboard History.
    const MAX_EVENTS_PER_BATCH: usize = 128; // 64 UTF-16 code units per SendInput call
    let mut batch: Vec<INPUT> = Vec::with_capacity(MAX_EVENTS_PER_BATCH);
    let mut enc_buf = [0u16; 2];

    for ch in text.chars() {
        if ch == '\r' {
            continue;
        }
        let units = ch.encode_utf16(&mut enc_buf);
        let needed = units.len() * 2;
        if !batch.is_empty() && batch.len() + needed > MAX_EVENTS_PER_BATCH {
            if state.is_aborted() {
                return Err(abort_error(state));
            }
            send_inputs(&batch)?;
            batch.clear();
            precise_sleep_ms(1);
        }
        if ch == '\n' {
            batch.push(key_input(VK_RETURN, 0, KEYBD_EVENT_FLAGS(0)));
            batch.push(key_input(VK_RETURN, 0, KEYEVENTF_KEYUP));
        } else {
            for &unit in units.iter() {
                batch.push(key_input(VIRTUAL_KEY(0), unit, KEYEVENTF_UNICODE));
                batch.push(key_input(
                    VIRTUAL_KEY(0),
                    unit,
                    KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                ));
            }
        }
    }
    if !batch.is_empty() {
        if state.is_aborted() {
            return Err(abort_error(state));
        }
        send_inputs(&batch)?;
    }
    Ok(())
}

pub(crate) fn is_extended_vk(vk: VIRTUAL_KEY) -> bool {
    matches!(
        vk,
        VK_UP
            | VK_DOWN
            | VK_LEFT
            | VK_RIGHT
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_INSERT
            | VK_DELETE
            | VK_RCONTROL
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
            | VK_APPS
            | VK_SNAPSHOT
            | VK_DIVIDE
            | VK_NUMLOCK
            | VK_CANCEL
            | VK_SLEEP
            | VK_MEDIA_PLAY_PAUSE
            | VK_MEDIA_NEXT_TRACK
            | VK_MEDIA_PREV_TRACK
            | VK_MEDIA_STOP
            | VK_VOLUME_UP
            | VK_VOLUME_DOWN
            | VK_VOLUME_MUTE
            | VK_BROWSER_BACK
            | VK_BROWSER_FORWARD
            | VK_BROWSER_REFRESH
            | VK_BROWSER_STOP
            | VK_BROWSER_SEARCH
            | VK_BROWSER_FAVORITES
            | VK_BROWSER_HOME
            | VK_LAUNCH_MAIL
            | VK_LAUNCH_MEDIA_SELECT
            | VK_LAUNCH_APP1
            | VK_LAUNCH_APP2
    )
}

fn is_modifier_vk(vk: VIRTUAL_KEY) -> bool {
    matches!(
        vk,
        VK_CONTROL
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_SHIFT
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_MENU
            | VK_LMENU
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
    )
}

/// Splits a hotkey combo string while preserving literal `+` tokens (`"ctrl++"` -> `["ctrl", "+"]`).
pub(crate) fn tokenize_hotkey(combo: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut expect_key = true;
    for ch in combo.chars() {
        if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if ch == '+' {
            if expect_key {
                tokens.push("+".to_string());
                expect_key = false;
            } else {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
                expect_key = true;
            }
        } else {
            cur.push(ch);
            expect_key = false;
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

pub fn parse_hotkey_specs(combo: &str) -> Result<Vec<KeySpec>, String> {
    let parts = tokenize_hotkey(combo);
    if parts.is_empty() {
        return Err("Empty hotkey".into());
    }
    let mut raw = Vec::with_capacity(parts.len());
    for p in &parts {
        raw.push(parse_key_spec(p)?);
    }
    let has_ctrl = raw
        .iter()
        .any(|s| matches!(s.vk, VK_LCONTROL | VK_RCONTROL | VK_CONTROL));
    if has_ctrl {
        for (tok, s) in parts.iter().zip(raw.iter_mut()) {
            if s.vk == VK_PAUSE {
                *s = KeySpec {
                    vk: VK_CANCEL,
                    extended: true,
                    implicit_shift: false,
                };
            } else if tok == "+" && s.vk == VK_OEM_PLUS {
                s.implicit_shift = false;
            }
        }
    }
    let has_shift = raw
        .iter()
        .any(|s| matches!(s.vk, VK_LSHIFT | VK_RSHIFT | VK_SHIFT));
    let mut out = Vec::with_capacity(raw.len() + 1);
    let mut added_shift = has_shift;
    for s in raw {
        if s.implicit_shift && !added_shift {
            out.push(KeySpec {
                vk: VK_LSHIFT,
                extended: false,
                implicit_shift: false,
            });
            added_shift = true;
        }
        out.push(KeySpec {
            vk: s.vk,
            extended: s.extended,
            implicit_shift: false,
        });
    }
    Ok(out)
}

pub fn parse_modifiers<S: AsRef<str>>(tokens: &[S]) -> Result<Vec<KeySpec>, String> {
    let mut out: Vec<KeySpec> = Vec::with_capacity(tokens.len());
    for t in tokens {
        for part in tokenize_hotkey(t.as_ref()) {
            let spec = parse_key_spec(&part)?;
            if !is_modifier_vk(spec.vk) {
                return Err(format!("Not a modifier key: '{part}'"));
            }
            if !out.iter().any(|k| k.vk == spec.vk && k.extended == spec.extended) {
                out.push(spec);
            }
        }
    }
    Ok(out)
}

pub fn key_down(combo: &str) -> Result<(), String> {
    let specs = parse_hotkey_specs(combo)?;
    let inputs: Vec<INPUT> = specs.iter().copied().map(key_spec_down).collect();
    let res = send_inputs(&inputs);
    if res.is_ok() {
        for s in specs {
            record_held_key(s);
        }
    } else {
        release_all_held_inputs();
    }
    res
}

pub fn key_up(combo: &str) -> Result<(), String> {
    let specs = parse_hotkey_specs(combo)?;
    let inputs: Vec<INPUT> = specs.iter().rev().copied().map(key_spec_up).collect();
    let res = send_inputs(&inputs);
    for s in specs {
        forget_held_key(s);
    }
    res
}

pub fn send_hotkey_ex(
    combo: &str,
    hold_ms: u64,
    repeat: u32,
    state: &AppState,
) -> Result<(), String> {
    send_hotkey_inner(combo, hold_ms, repeat, Some(state))
}

pub fn send_hotkey(combo: &str) -> Result<(), String> {
    send_hotkey_inner(combo, 0, 1, None)
}

fn send_hotkey_inner(
    combo: &str,
    hold_ms: u64,
    repeat: u32,
    state: Option<&AppState>,
) -> Result<(), String> {
    let specs = parse_hotkey_specs(combo)?;
    let hold = hold_ms.min(5_000);
    let reps = repeat.clamp(1, 50);

    for i in 0..reps {
        if let Some(st) = state {
            if st.is_aborted() {
                return Err(abort_error(st));
            }
        }
        if hold == 0 {
            let mut inputs = Vec::with_capacity(specs.len() * 2);
            for &s in &specs {
                inputs.push(key_spec_down(s));
            }
            for &s in specs.iter().rev() {
                inputs.push(key_spec_up(s));
            }
            let res = send_inputs(&inputs);
            if res.is_err() {
                release_all_held_inputs();
                return res;
            }
        } else {
            let down: Vec<INPUT> = specs.iter().copied().map(key_spec_down).collect();
            if let Err(e) = send_inputs(&down) {
                release_all_held_inputs();
                return Err(e);
            }
            for &s in &specs {
                record_held_key(s);
            }
            let wait_res = if let Some(st) = state {
                sleep_abortable_ms(hold, st)
            } else {
                precise_sleep_ms(hold);
                Ok(())
            };
            let up: Vec<INPUT> = specs.iter().rev().copied().map(key_spec_up).collect();
            let up_res = send_inputs(&up);
            for &s in &specs {
                forget_held_key(s);
            }
            if up_res.is_err() {
                release_all_held_inputs();
            }
            wait_res.and(up_res)?;
        }
        if i + 1 < reps {
            if let Some(st) = state {
                sleep_abortable_ms(12, st)?;
            } else {
                precise_sleep_ms(12);
            }
        }
    }
    Ok(())
}

pub(crate) fn build_mouse_up_events_for_mask(mask: u8) -> Vec<INPUT> {
    let buttons = [
        MouseBtn::Left,
        MouseBtn::Right,
        MouseBtn::Middle,
        MouseBtn::X1,
        MouseBtn::X2,
    ];
    let mut out = Vec::new();
    for btn in buttons {
        if (mask & btn.mask()) != 0 {
            let (_, up_flag, data) = btn.flags_and_data();
            out.push(mouse_input(0, 0, data, up_flag));
        }
    }
    out
}

/// Releases all tracked held keys, all `VK_L*`/`VK_R*`/generic modifiers, any active `PT_PEN` contact,
/// and all `SendInput`-held mouse buttons recorded in `HELD_MOUSE_MASK`.
pub fn release_all_held_inputs() {
    release_thread_pen_if_active();

    let mut inputs: Vec<INPUT> = Vec::new();
    let mut released: Vec<(u16, bool)> = Vec::new();

    if let Ok(mut guard) = held_keys_mutex().lock() {
        for spec in guard.drain(..).rev() {
            inputs.push(key_spec_up(spec));
            released.push((spec.vk.0, spec.extended));
        }
    }

    let mods = [
        VK_LCONTROL,
        VK_RCONTROL,
        VK_CONTROL,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_SHIFT,
        VK_LMENU,
        VK_RMENU,
        VK_MENU,
        VK_LWIN,
        VK_RWIN,
    ];
    for &vk in &mods {
        let ext = is_extended_vk(vk);
        if released.iter().any(|&(rv, re)| rv == vk.0 && re == ext) {
            continue;
        }
        let is_down = unsafe { (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0 };
        if is_down {
            let flags = if ext {
                KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP
            } else {
                KEYEVENTF_KEYUP
            };
            inputs.push(key_input(vk, 0, flags));
        }
    }

    let held_mask = HELD_MOUSE_MASK.swap(0, Ordering::AcqRel);
    inputs.extend(build_mouse_up_events_for_mask(held_mask));

    if !inputs.is_empty() {
        let _ = send_inputs(&inputs);
    }
}

#[allow(dead_code)]
pub fn release_all_modifiers() {
    release_all_held_inputs();
}

fn shifted_symbol_vk(ch: char) -> Option<VIRTUAL_KEY> {
    let vk = match ch {
        '!' => VIRTUAL_KEY(b'1' as u16),
        '@' => VIRTUAL_KEY(b'2' as u16),
        '#' => VIRTUAL_KEY(b'3' as u16),
        '$' => VIRTUAL_KEY(b'4' as u16),
        '%' => VIRTUAL_KEY(b'5' as u16),
        '^' => VIRTUAL_KEY(b'6' as u16),
        '&' => VIRTUAL_KEY(b'7' as u16),
        '*' => VIRTUAL_KEY(b'8' as u16),
        '(' => VIRTUAL_KEY(b'9' as u16),
        ')' => VIRTUAL_KEY(b'0' as u16),
        '_' => VK_OEM_MINUS,
        '+' => VK_OEM_PLUS,
        '{' => VK_OEM_4,
        '}' => VK_OEM_6,
        '|' => VK_OEM_5,
        ':' => VK_OEM_1,
        '"' => VK_OEM_7,
        '<' => VK_OEM_COMMA,
        '>' => VK_OEM_PERIOD,
        '?' => VK_OEM_2,
        '~' => VK_OEM_3,
        _ => return None,
    };
    Some(vk)
}

fn cyrillic_to_qwerty_vk(ch: char) -> Option<VIRTUAL_KEY> {
    let vk = match ch {
        'ё' => VK_OEM_3,
        'й' => VIRTUAL_KEY(b'Q' as u16),
        'ц' => VIRTUAL_KEY(b'W' as u16),
        'у' => VIRTUAL_KEY(b'E' as u16),
        'к' => VIRTUAL_KEY(b'R' as u16),
        'е' => VIRTUAL_KEY(b'T' as u16),
        'н' => VIRTUAL_KEY(b'Y' as u16),
        'г' => VIRTUAL_KEY(b'U' as u16),
        'ш' => VIRTUAL_KEY(b'I' as u16),
        'щ' => VIRTUAL_KEY(b'O' as u16),
        'з' => VIRTUAL_KEY(b'P' as u16),
        'х' => VK_OEM_4,
        'ъ' => VK_OEM_6,
        'ф' => VIRTUAL_KEY(b'A' as u16),
        'ы' => VIRTUAL_KEY(b'S' as u16),
        'в' => VIRTUAL_KEY(b'D' as u16),
        'а' => VIRTUAL_KEY(b'F' as u16),
        'п' => VIRTUAL_KEY(b'G' as u16),
        'р' => VIRTUAL_KEY(b'H' as u16),
        'о' => VIRTUAL_KEY(b'J' as u16),
        'л' => VIRTUAL_KEY(b'K' as u16),
        'д' => VIRTUAL_KEY(b'L' as u16),
        'ж' => VK_OEM_1,
        'э' => VK_OEM_7,
        'я' => VIRTUAL_KEY(b'Z' as u16),
        'ч' => VIRTUAL_KEY(b'X' as u16),
        'с' => VIRTUAL_KEY(b'C' as u16),
        'м' => VIRTUAL_KEY(b'V' as u16),
        'и' => VIRTUAL_KEY(b'B' as u16),
        'т' => VIRTUAL_KEY(b'N' as u16),
        'ь' => VIRTUAL_KEY(b'M' as u16),
        'б' => VK_OEM_COMMA,
        'ю' => VK_OEM_PERIOD,
        _ => return None,
    };
    Some(vk)
}

pub fn parse_key_spec(token: &str) -> Result<KeySpec, String> {
    let lower = token.trim().to_lowercase();
    let spec = |vk: VIRTUAL_KEY, extended: bool| KeySpec {
        vk,
        extended,
        implicit_shift: false,
    };
    let res = match lower.as_str() {
        "ctrl" | "control" | "lctrl" | "lcontrol" => spec(VK_LCONTROL, false),
        "rctrl" | "rcontrol" => spec(VK_RCONTROL, true),
        "shift" | "lshift" => spec(VK_LSHIFT, false),
        "rshift" => spec(VK_RSHIFT, false),
        "alt" | "menu" | "lalt" | "lmenu" => spec(VK_LMENU, false),
        "ralt" | "rmenu" | "altgr" => spec(VK_RMENU, true),
        "win" | "lwin" | "super" | "meta" | "cmd" => spec(VK_LWIN, true),
        "rwin" => spec(VK_RWIN, true),
        "apps" | "context_menu" | "contextmenu" => spec(VK_APPS, true),
        "enter" | "return" => spec(VK_RETURN, false),
        "numpad_enter" | "num_enter" | "kp_enter" => spec(VK_RETURN, true),
        "esc" | "escape" => spec(VK_ESCAPE, false),
        "tab" => spec(VK_TAB, false),
        "space" | "spacebar" => spec(VK_SPACE, false),
        "backspace" | "bksp" | "bs" => spec(VK_BACK, false),
        "del" | "delete" => spec(VK_DELETE, true),
        "ins" | "insert" => spec(VK_INSERT, true),
        "up" => spec(VK_UP, true),
        "down" => spec(VK_DOWN, true),
        "left" => spec(VK_LEFT, true),
        "right" => spec(VK_RIGHT, true),
        "home" => spec(VK_HOME, true),
        "end" => spec(VK_END, true),
        "pgup" | "pageup" | "page_up" => spec(VK_PRIOR, true),
        "pgdn" | "pagedown" | "page_down" => spec(VK_NEXT, true),
        "printscreen" | "prtsc" | "prtscr" | "snapshot" => spec(VK_SNAPSHOT, true),
        "pause" | "break" => spec(VK_PAUSE, false),
        "cancel" => spec(VK_CANCEL, true),
        "capslock" | "caps_lock" | "caps" => spec(VK_CAPITAL, false),
        "numlock" | "num_lock" => spec(VK_NUMLOCK, true),
        "scrolllock" | "scroll_lock" | "scrlk" => spec(VK_SCROLL, false),
        "sleep" => spec(VK_SLEEP, true),
        "clear" => spec(VK_CLEAR, false),
        "oem_102" | "intl_backslash" => spec(VK_OEM_102, false),
        "f1" => spec(VK_F1, false),
        "f2" => spec(VK_F2, false),
        "f3" => spec(VK_F3, false),
        "f4" => spec(VK_F4, false),
        "f5" => spec(VK_F5, false),
        "f6" => spec(VK_F6, false),
        "f7" => spec(VK_F7, false),
        "f8" => spec(VK_F8, false),
        "f9" => spec(VK_F9, false),
        "f10" => spec(VK_F10, false),
        "f11" => spec(VK_F11, false),
        "f12" => spec(VK_F12, false),
        "f13" => spec(VK_F13, false),
        "f14" => spec(VK_F14, false),
        "f15" => spec(VK_F15, false),
        "f16" => spec(VK_F16, false),
        "f17" => spec(VK_F17, false),
        "f18" => spec(VK_F18, false),
        "f19" => spec(VK_F19, false),
        "f20" => spec(VK_F20, false),
        "f21" => spec(VK_F21, false),
        "f22" => spec(VK_F22, false),
        "f23" => spec(VK_F23, false),
        "f24" => spec(VK_F24, false),
        "numpad0" | "num0" | "kp0" => spec(VK_NUMPAD0, false),
        "numpad1" | "num1" | "kp1" => spec(VK_NUMPAD1, false),
        "numpad2" | "num2" | "kp2" => spec(VK_NUMPAD2, false),
        "numpad3" | "num3" | "kp3" => spec(VK_NUMPAD3, false),
        "numpad4" | "num4" | "kp4" => spec(VK_NUMPAD4, false),
        "numpad5" | "num5" | "kp5" => spec(VK_NUMPAD5, false),
        "numpad6" | "num6" | "kp6" => spec(VK_NUMPAD6, false),
        "numpad7" | "num7" | "kp7" => spec(VK_NUMPAD7, false),
        "numpad8" | "num8" | "kp8" => spec(VK_NUMPAD8, false),
        "numpad9" | "num9" | "kp9" => spec(VK_NUMPAD9, false),
        "numpad_add" | "num_add" | "kp_add" => spec(VK_ADD, false),
        "numpad_sub" | "numpad_subtract" | "num_sub" | "kp_sub" => spec(VK_SUBTRACT, false),
        "numpad_mul" | "numpad_multiply" | "num_mul" | "kp_mul" => spec(VK_MULTIPLY, false),
        "numpad_div" | "numpad_divide" | "num_div" | "kp_div" => spec(VK_DIVIDE, true),
        "numpad_dec" | "numpad_decimal" | "num_dec" | "kp_dec" => spec(VK_DECIMAL, false),
        "numpad_sep" | "numpad_separator" => spec(VK_SEPARATOR, false),
        "media_play_pause" | "play_pause" => spec(VK_MEDIA_PLAY_PAUSE, true),
        "media_next" => spec(VK_MEDIA_NEXT_TRACK, true),
        "media_prev" => spec(VK_MEDIA_PREV_TRACK, true),
        "media_stop" => spec(VK_MEDIA_STOP, true),
        "vol_up" => spec(VK_VOLUME_UP, true),
        "vol_down" => spec(VK_VOLUME_DOWN, true),
        "vol_mute" => spec(VK_VOLUME_MUTE, true),
        "browser_back" => spec(VK_BROWSER_BACK, true),
        "browser_forward" => spec(VK_BROWSER_FORWARD, true),
        "browser_refresh" => spec(VK_BROWSER_REFRESH, true),
        "browser_stop" => spec(VK_BROWSER_STOP, true),
        "browser_search" => spec(VK_BROWSER_SEARCH, true),
        "browser_favorites" => spec(VK_BROWSER_FAVORITES, true),
        "browser_home" => spec(VK_BROWSER_HOME, true),
        "launch_mail" => spec(VK_LAUNCH_MAIL, true),
        "launch_media" | "launch_media_select" => spec(VK_LAUNCH_MEDIA_SELECT, true),
        "launch_app1" => spec(VK_LAUNCH_APP1, true),
        "launch_app2" => spec(VK_LAUNCH_APP2, true),
        "-" | "minus" => spec(VK_OEM_MINUS, false),
        "=" | "plus" | "equal" => spec(VK_OEM_PLUS, false),
        "[" => spec(VK_OEM_4, false),
        "]" => spec(VK_OEM_6, false),
        ";" => spec(VK_OEM_1, false),
        "'" => spec(VK_OEM_7, false),
        "," => spec(VK_OEM_COMMA, false),
        "." => spec(VK_OEM_PERIOD, false),
        "/" => spec(VK_OEM_2, false),
        "\\" => spec(VK_OEM_5, false),
        "`" => spec(VK_OEM_3, false),
        _ => {
            let mut chars = lower.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                if ch.is_ascii_lowercase() {
                    spec(VIRTUAL_KEY((ch as u8 - b'a' + b'A') as u16), false)
                } else if ch.is_ascii_digit() {
                    spec(VIRTUAL_KEY(ch as u16), false)
                } else if let Some(vk) = shifted_symbol_vk(ch) {
                    KeySpec {
                        vk,
                        extended: false,
                        implicit_shift: true,
                    }
                } else if let Some(vk) = cyrillic_to_qwerty_vk(ch) {
                    spec(vk, false)
                } else {
                    return Err(format!("Unsupported key: '{token}'"));
                }
            } else {
                return Err(format!("Unknown key: '{token}'"));
            }
        }
    };
    Ok(res)
}

/// Legacy wrapper kept compatible with `executor.rs::tests::hotkey_parse_vk_cases`.
/// New code should use [`parse_key_spec`] / [`parse_hotkey_specs`].
#[cfg(test)]
pub(crate) fn parse_vk(token: &str) -> Result<VIRTUAL_KEY, String> {
    match token.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => return Ok(VK_CONTROL),
        "shift" => return Ok(VK_SHIFT),
        "alt" | "menu" => return Ok(VK_MENU),
        _ => {}
    }
    let spec = parse_key_spec(token)?;
    if spec.implicit_shift {
        return Err(format!("Unsupported key: '{token}'"));
    }
    Ok(spec.vk)
}

fn foreground_matches(actual: HWND, target: HWND, orig: HWND) -> bool {
    if actual.0.is_null() {
        return false;
    }
    if actual == target || actual == orig {
        return true;
    }
    let owner = unsafe { GetWindow(actual, GW_OWNER).unwrap_or_default() };
    !owner.0.is_null() && (owner == target || owner == orig)
}

pub fn focus_window(hwnd_val: isize) -> Result<bool, String> {
    if hwnd_val == 0 {
        return Err("Invalid HWND 0".into());
    }
    unsafe {
        let orig = HWND(hwnd_val as *mut c_void);
        let mut target = orig;
        if !IsWindowEnabled(target).as_bool() {
            if let Ok(popup) = GetWindow(target, GW_ENABLEDPOPUP) {
                if !popup.0.is_null() && popup != target && IsWindowVisible(popup).as_bool() {
                    target = popup;
                }
            }
        }
        let iconic = IsIconic(target).as_bool();
        if !iconic && foreground_matches(GetForegroundWindow(), target, orig) {
            return Ok(true);
        }
        if iconic {
            let _ = ShowWindow(target, SW_RESTORE);
            precise_sleep_ms(16);
        }
        let fg = GetForegroundWindow();
        let cur_tid = GetCurrentThreadId();
        let fg_tid = if !fg.0.is_null() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(target, None);

        let attached_fg =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_tgt = target_tid != 0
            && target_tid != cur_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();

        let _ = BringWindowToTop(target);
        let ok = SetForegroundWindow(target).as_bool();

        if attached_tgt {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }

        if !ok {
            // VK_NONAME (0xFC) unlocks win32k foreground lock without triggering SC_KEYMENU like Alt.
            let _ = send_inputs(&[
                key_input(VK_NONAME, 0, KEYBD_EVENT_FLAGS(0)),
                key_input(VK_NONAME, 0, KEYEVENTF_KEYUP),
            ]);
            let _ = SetForegroundWindow(target);
        }

        for _ in 0..15 {
            if foreground_matches(GetForegroundWindow(), target, orig) {
                return Ok(true);
            }
            precise_sleep_ms(4);
        }
        Ok(foreground_matches(GetForegroundWindow(), target, orig))
    }
}

pub fn open_target(target: &str) -> Result<(), String> {
    let verb = to_wide_null("open");
    let file = to_wide_null(target);
    unsafe {
        let res = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if (res.0 as isize) <= 32 {
            return Err(format!("ShellExecuteW failed for '{target}' (code {})", res.0 as isize));
        }
    }
    Ok(())
}

pub fn get_clipboard() -> Result<String, String> {
    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            precise_sleep_ms(5);
        }
        if !opened {
            return Err("OpenClipboard failed".into());
        }

        let res = (|| {
            let h = GetClipboardData(CF_UNICODETEXT.0 as u32)
                .map_err(|_| "Clipboard has no Unicode text".to_string())?;
            let hglob = HGLOBAL(h.0);
            let byte_size = GlobalSize(hglob);
            if byte_size < 2 {
                return Ok(String::new());
            }
            let max_u16 = (byte_size / 2).min(1_000_000);
            let ptr = GlobalLock(hglob) as *const u16;
            if ptr.is_null() {
                return Err("GlobalLock failed".into());
            }
            let mut len = 0usize;
            while len < max_u16 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let s = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hglob);
            Ok(s)
        })();

        let _ = CloseClipboard();
        res
    }
}

pub fn set_clipboard(text: &str) -> Result<(), String> {
    let wide = to_wide_null(text);
    let byte_len = wide.len() * 2;
    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            precise_sleep_ms(5);
        }
        if !opened {
            return Err("OpenClipboard failed".into());
        }

        let res = (|| {
            EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;
            let hglob = GlobalAlloc(GMEM_MOVEABLE, byte_len)
                .map_err(|e| format!("GlobalAlloc failed: {e}"))?;
            let ptr = GlobalLock(hglob) as *mut u16;
            if ptr.is_null() {
                let _ = GlobalFree(hglob);
                return Err("GlobalLock failed".into());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(hglob);
            if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(hglob.0)) {
                let _ = GlobalFree(hglob);
                return Err(format!("SetClipboardData failed: {e}"));
            }
            Ok(())
        })();

        let _ = CloseClipboard();
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_volume_browser_vks_parse_and_are_extended() {
        let cases = [
            ("media_play_pause", VK_MEDIA_PLAY_PAUSE),
            ("play_pause", VK_MEDIA_PLAY_PAUSE),
            ("media_next", VK_MEDIA_NEXT_TRACK),
            ("media_prev", VK_MEDIA_PREV_TRACK),
            ("media_stop", VK_MEDIA_STOP),
            ("vol_up", VK_VOLUME_UP),
            ("vol_down", VK_VOLUME_DOWN),
            ("vol_mute", VK_VOLUME_MUTE),
            ("browser_back", VK_BROWSER_BACK),
            ("browser_forward", VK_BROWSER_FORWARD),
            ("browser_refresh", VK_BROWSER_REFRESH),
        ];
        for (name, expected) in cases {
            let vk = parse_vk(name).expect("valid vk");
            assert_eq!(vk, expected, "token={name}");
            assert!(is_extended_vk(vk), "expected extended for {name}");
        }
    }

    #[test]
    fn precise_sleep_zero_returns_immediately() {
        precise_sleep_ms(0);
    }

    #[test]
    fn uipi_and_occlusion_helpers_work() {
        assert!(!is_uipi_blocked(0x2000, 0x2000, false));
        assert!(is_uipi_blocked(0x3000, 0x2000, false));
        assert!(!is_uipi_blocked(0x3000, 0x2000, true));
        assert!(!is_uipi_blocked(0x1000, 0x2000, false));
        assert!(is_uipi_access_denied_blocked(0x2000, false));
        assert!(!is_uipi_access_denied_blocked(0x3000, false));
        assert!(!is_uipi_access_denied_blocked(0x2000, true));

        assert!(is_same_or_related_window(10, 10, 0, 1, 2));
        assert!(is_same_or_related_window(20, 10, 10, 3, 2));
        assert!(is_same_or_related_window(30, 10, 0, 5, 5));
        assert!(!is_same_or_related_window(40, 10, 99, 6, 7));
    }

    #[test]
    fn key_input_populates_hardware_scan_and_preserves_unicode() {
        let ev_ret = key_input(VK_RETURN, 0, KEYBD_EVENT_FLAGS(0));
        unsafe {
            assert_eq!(ev_ret.Anonymous.ki.wVk, VK_RETURN);
            assert_ne!(ev_ret.Anonymous.ki.wScan, 0);
        }
        let ev_noname = key_input(VK_NONAME, 0, KEYBD_EVENT_FLAGS(0));
        unsafe {
            assert_eq!(ev_noname.Anonymous.ki.wVk, VK_NONAME);
            assert_eq!(ev_noname.Anonymous.ki.wScan, 0);
        }
        let ev_uni = key_input(VIRTUAL_KEY(0), 0x041F, KEYEVENTF_UNICODE);
        unsafe {
            assert_eq!(ev_uni.Anonymous.ki.wVk, VIRTUAL_KEY(0));
            assert_eq!(ev_uni.Anonymous.ki.wScan, 0x041F);
        }
    }

    #[test]
    fn hotkey_ctrl_plus_and_shifted_symbols_and_cyrillic() {
        // K1: "ctrl++" must NOT drop '+'
        let zoom_in = parse_hotkey_specs("ctrl++").expect("ctrl++");
        assert_eq!(
            zoom_in,
            vec![
                KeySpec { vk: VK_LCONTROL, extended: false, implicit_shift: false },
                KeySpec { vk: VK_OEM_PLUS, extended: false, implicit_shift: false },
            ]
        );
        assert_eq!(tokenize_hotkey("ctrl + +"), vec!["ctrl", "+"]);
        assert_eq!(tokenize_hotkey("+"), vec!["+"]);
        assert_eq!(tokenize_hotkey("ctrl+shift++"), vec!["ctrl", "shift", "+"]);
        let standalone_plus = parse_hotkey_specs("+").expect("+");
        assert_eq!(
            standalone_plus.iter().map(|s| s.vk).collect::<Vec<_>>(),
            vec![VK_LSHIFT, VK_OEM_PLUS]
        );

        // K2: shifted US punctuation injects implicit Shift when absent
        let ctrl_q = parse_hotkey_specs("ctrl+?").expect("ctrl+?");
        assert_eq!(
            ctrl_q.iter().map(|s| s.vk).collect::<Vec<_>>(),
            vec![VK_LCONTROL, VK_LSHIFT, VK_OEM_2]
        );
        assert_eq!(
            parse_hotkey_specs("~").expect("~").iter().map(|s| s.vk).collect::<Vec<_>>(),
            vec![VK_LSHIFT, VK_OEM_3]
        );
        for sym in ['!', '@', '#', '$', '%', '^', '&', '*', '(', ')', '_', '+', '{', '}', '|', ':', '"', '<', '>', '?', '~'] {
            let s = parse_key_spec(&sym.to_string()).expect("shifted symbol");
            assert!(s.implicit_shift, "expected implicit_shift for {sym}");
        }
        // Cyrillic physical QWERTY mapping
        let ctrl_ru_c = parse_hotkey_specs("ctrl+с").expect("ctrl+с");
        assert_eq!(
            ctrl_ru_c.iter().map(|s| s.vk).collect::<Vec<_>>(),
            vec![VK_LCONTROL, VIRTUAL_KEY(b'C' as u16)]
        );
        assert_eq!(parse_key_spec("С").unwrap().vk, VIRTUAL_KEY(b'C' as u16));
        assert_eq!(parse_key_spec("ё").unwrap().vk, VK_OEM_3);

        // K5: 104-key / system / numpad / F13..F24 / Ctrl+Break
        let np_enter = parse_key_spec("numpad_enter").unwrap();
        assert_eq!(np_enter.vk, VK_RETURN);
        assert!(np_enter.extended);
        let main_enter = parse_key_spec("enter").unwrap();
        assert_eq!(main_enter.vk, VK_RETURN);
        assert!(!main_enter.extended);

        let ctrl_break = parse_hotkey_specs("ctrl+pause").unwrap();
        assert_eq!(ctrl_break[1].vk, VK_CANCEL);
        assert!(ctrl_break[1].extended);

        for (tok, vk, ext) in [
            ("lwin", VK_LWIN, true),
            ("rwin", VK_RWIN, true),
            ("apps", VK_APPS, true),
            ("context_menu", VK_APPS, true),
            ("printscreen", VK_SNAPSHOT, true),
            ("prtsc", VK_SNAPSHOT, true),
            ("pause", VK_PAUSE, false),
            ("capslock", VK_CAPITAL, false),
            ("numlock", VK_NUMLOCK, true),
            ("scrolllock", VK_SCROLL, false),
            ("rshift", VK_RSHIFT, false),
            ("numpad0", VK_NUMPAD0, false),
            ("numpad9", VK_NUMPAD9, false),
            ("numpad_add", VK_ADD, false),
            ("numpad_sub", VK_SUBTRACT, false),
            ("numpad_mul", VK_MULTIPLY, false),
            ("numpad_div", VK_DIVIDE, true),
            ("numpad_dec", VK_DECIMAL, false),
            ("launch_mail", VK_LAUNCH_MAIL, true),
            ("browser_home", VK_BROWSER_HOME, true),
            ("f13", VK_F13, false),
            ("f24", VK_F24, false),
        ] {
            let sp = parse_key_spec(tok).expect(tok);
            assert_eq!(sp.vk, vk, "tok={tok}");
            assert_eq!(sp.extended, ext, "ext tok={tok}");
        }
    }

    #[test]
    fn zero_cursor_hijack_invariants() {
        assert_eq!(MouseBtn::parse("x1").unwrap(), MouseBtn::X1);
        assert_eq!(MouseBtn::parse("back").unwrap(), MouseBtn::X1);
        assert_eq!(MouseBtn::parse("x2").unwrap(), MouseBtn::X2);
        assert_eq!(MouseBtn::parse("forward").unwrap(), MouseBtn::X2);
        assert!(MouseBtn::parse("bogus").is_err());

        let mods = parse_modifiers(&["ctrl", "shift"]).expect("mods");
        assert_eq!(mods.len(), 2);
        assert!(parse_modifiers(&["a"]).is_err());

        let orig = POINT { x: 100, y: 120 };
        let batch = build_atomic_click_batch(500, 400, MouseBtn::X1, 2, &mods, orig);
        // [CTRL_DN, SHIFT_DN, MOVE(t), X1_DN, X1_UP, X1_DN, X1_UP, MOVE(orig), SHIFT_UP, CTRL_UP]
        assert_eq!(batch.len(), 10);
        unsafe {
            assert_eq!(batch[0].Anonymous.ki.wVk, VK_LCONTROL);
            assert_eq!(batch[1].Anonymous.ki.wVk, VK_LSHIFT);
            assert_eq!(batch[2].Anonymous.mi.dwExtraInfo, SKYD_EXTRA_INFO);
            assert_eq!(batch[3].Anonymous.mi.dwFlags, MOUSEEVENTF_XDOWN);
            assert_eq!(batch[3].Anonymous.mi.mouseData, XBUTTON1 as u32);
            assert_eq!(batch[4].Anonymous.mi.dwFlags, MOUSEEVENTF_XUP);
            assert_eq!(batch[7].Anonymous.mi.dwFlags, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
            assert_eq!(batch[8].Anonymous.ki.wVk, VK_LSHIFT);
            assert_eq!(batch[8].Anonymous.ki.dwFlags.0 & KEYEVENTF_KEYUP.0, KEYEVENTF_KEYUP.0);
            assert_eq!(batch[9].Anonymous.ki.wVk, VK_LCONTROL);
            assert_eq!(batch[9].Anonymous.ki.dwFlags.0 & KEYEVENTF_KEYUP.0, KEYEVENTF_KEYUP.0);
        }

        // Smooth pixel scroll chunks sum exactly to total delta
        let dy_chunks = build_scroll_deltas(0, -180);
        assert_eq!(dy_chunks.len(), 3);
        assert_eq!(dy_chunks.iter().sum::<i32>(), -180);
        assert_eq!(build_scroll_deltas(-2, 0), vec![-240]);
        assert!(build_scroll_deltas(0, 0).is_empty());

        let scroll_batch = build_atomic_scroll_batch(Some(300), Some(300), 0, 0, 0, -90, &mods[..1], orig);
        // [CTRL_DN, MOVE(t), WHEEL, WHEEL, MOVE(orig), CTRL_UP]
        assert_eq!(scroll_batch.len(), 6);
        unsafe {
            assert_eq!(scroll_batch[2].Anonymous.mi.dwFlags, MOUSEEVENTF_WHEEL);
            assert_eq!(scroll_batch[3].Anonymous.mi.dwFlags, MOUSEEVENTF_WHEEL);
            assert_eq!(
                (scroll_batch[2].Anonymous.mi.mouseData as i32)
                    + (scroll_batch[3].Anonymous.mi.mouseData as i32),
                -90
            );
        }

        // Held mouse button release mask includes X1/X2 mouseData
        let ups = build_mouse_up_events_for_mask(MouseBtn::Left.mask() | MouseBtn::X2.mask());
        assert_eq!(ups.len(), 2);
        unsafe {
            assert_eq!(ups[0].Anonymous.mi.dwFlags, MOUSEEVENTF_LEFTUP);
            assert_eq!(ups[1].Anonymous.mi.dwFlags, MOUSEEVENTF_XUP);
            assert_eq!(ups[1].Anonymous.mi.mouseData, XBUTTON2 as u32);
        }
    }
}
