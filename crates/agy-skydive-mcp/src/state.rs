use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn context_path() -> PathBuf {
    resolve_context_path(std::env::var("USERPROFILE").ok().as_deref())
}

fn resolve_context_path(user_profile: Option<&str>) -> PathBuf {
    if let Some(profile) = user_profile.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(profile)
            .join(".gemini")
            .join("antigravity-cli")
            .join("skydive_context.txt");
    }
    std::env::temp_dir().join("skydive_context.txt")
}
const CONTEXT_MAX_LINES: usize = 40;
const CONTEXT_MAX_CHARS: usize = 2200;
const CONTEXT_MAX_ELEMENTS: usize = 35;

static CONTEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static CONTEXT_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }

    pub fn is_valid(&self) -> bool {
        self.w > 1 && self.h > 1
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiElement {
    pub id: u32,
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub automation_id: String,
    pub rect: Rect,
    pub enabled: bool,
    pub hwnd: isize,
}

#[derive(Clone, Debug)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub exe: String,
    pub title: String,
    pub rect: Rect,
    pub is_foreground: bool,
    pub is_minimized: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PopupSummary {
    pub hwnd: isize,
    pub class_name: String,
    pub kind: String,
    pub rect: Rect,
}

#[derive(Clone, Debug)]
pub struct UiSnapshot {
    pub generation: u64,
    pub captured_at: Instant,
    pub window_title: String,
    pub window_exe: String,
    pub window_hwnd: isize,
    pub window_rect: Rect,
    pub elements: Vec<UiElement>,
    pub popups: Vec<PopupSummary>,
    pub observations: Vec<String>,
    pub elapsed_ms: u128,
    pub complete: bool,
    pub has_document: bool,
    pub is_opaque_uia: bool,
}

const MAX_OPAQUE_PIDS: usize = 256;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbortReason {
    None = 0,
    UserEsc = 1,
}

impl AbortReason {
    #[cfg(test)]
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::UserEsc,
            _ => Self::None,
        }
    }
}

pub struct AppState {
    pub abort_flag: AtomicBool,
    pub act_active: AtomicBool,
    pub abort_reason: AtomicU8,
    pub snapshot_gen: AtomicU64,
    pub dirty_epoch: AtomicU64,
    pub next_elem_id: AtomicU32,
    pub last_snapshot: Mutex<Option<UiSnapshot>>,
    pub prev_snapshot: Mutex<Option<UiSnapshot>>,
    pub hot_snapshot: Mutex<Option<(u64, UiSnapshot)>>,
    pub opaque_pids: Mutex<HashMap<u32, Instant>>,
}

impl AppState {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            abort_flag: AtomicBool::new(false),
            act_active: AtomicBool::new(false),
            abort_reason: AtomicU8::new(AbortReason::None as u8),
            snapshot_gen: AtomicU64::new(0),
            dirty_epoch: AtomicU64::new(1),
            next_elem_id: AtomicU32::new(1),
            last_snapshot: Mutex::new(None),
            prev_snapshot: Mutex::new(None),
            hot_snapshot: Mutex::new(None),
            opaque_pids: Mutex::new(HashMap::new()),
        })
    }

    pub fn begin_act(&self) {
        self.abort_reason
            .store(AbortReason::None as u8, Ordering::SeqCst);
        self.abort_flag.store(false, Ordering::SeqCst);
        self.act_active.store(true, Ordering::SeqCst);
    }

    pub fn end_act(&self) {
        self.act_active.store(false, Ordering::SeqCst);
    }

    #[allow(dead_code)]
    pub fn is_act_active(&self) -> bool {
        self.act_active.load(Ordering::SeqCst)
    }

    pub fn trigger_abort_reason(&self, reason: AbortReason) {
        if reason == AbortReason::None {
            return;
        }
        let _ = self.abort_reason.compare_exchange(
            AbortReason::None as u8,
            reason as u8,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
        self.abort_flag.store(true, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub fn abort_reason(&self) -> AbortReason {
        AbortReason::from_u8(self.abort_reason.load(Ordering::SeqCst))
    }

    #[allow(dead_code)]
    pub fn reset_abort(&self) {
        self.abort_reason
            .store(AbortReason::None as u8, Ordering::SeqCst);
        self.abort_flag.store(false, Ordering::SeqCst);
    }

    pub fn trigger_abort(&self) {
        self.trigger_abort_reason(AbortReason::UserEsc);
    }

    pub fn is_aborted(&self) -> bool {
        self.abort_flag.load(Ordering::SeqCst)
    }

    pub fn next_gen(&self) -> u64 {
        self.snapshot_gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn bump_dirty(&self) -> u64 {
        self.dirty_epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn current_dirty_epoch(&self) -> u64 {
        self.dirty_epoch.load(Ordering::Acquire)
    }

    pub fn store_snapshot(&self, snap: UiSnapshot) {
        self.store_snapshot_inner(snap, true);
    }

    pub fn store_filtered_snapshot(&self, snap: UiSnapshot) {
        self.store_snapshot_inner(snap, false);
    }

    fn store_snapshot_inner(&self, snap: UiSnapshot, write_context: bool) {
        let summary = if write_context {
            Some(format_context_summary_now(&snap))
        } else {
            None
        };
        let old = if let Ok(mut guard) = self.last_snapshot.lock() {
            guard.replace(snap)
        } else {
            None
        };
        if let Ok(mut prev_guard) = self.prev_snapshot.lock() {
            *prev_guard = old;
        }
        if let Some(text) = summary {
            write_context_best_effort(&text);
        }
    }

    pub fn store_hot_snapshot(&self, epoch: u64, snap: UiSnapshot) {
        let summary = format_context_summary_now(&snap);
        let mut stored = false;
        if let Ok(mut guard) = self.hot_snapshot.lock() {
            *guard = Some((epoch, snap));
            stored = true;
        }
        if stored {
            write_context_best_effort(&summary);
        }
    }

    pub fn fresh_hot_snapshot(&self, max_age_ms: u64) -> Option<UiSnapshot> {
        let cur_epoch = self.current_dirty_epoch();
        let guard = self.hot_snapshot.lock().ok()?;
        let (stored_epoch, snap) = guard.as_ref()?;
        if *stored_epoch != cur_epoch {
            return None;
        }
        if snap.captured_at.elapsed() > Duration::from_millis(max_age_ms) {
            return None;
        }
        Some(snap.clone())
    }

    pub fn get_hot_snapshot(&self, hwnd: isize, epoch: u64, max_age_ms: u64) -> Option<UiSnapshot> {
        let guard = self.hot_snapshot.lock().ok()?;
        let (stored_epoch, snap) = guard.as_ref()?;
        if *stored_epoch != epoch {
            return None;
        }
        if hwnd != 0 && snap.window_hwnd != hwnd {
            return None;
        }
        if snap.captured_at.elapsed() > Duration::from_millis(max_age_ms) {
            return None;
        }
        Some(snap.clone())
    }

    pub fn is_pid_opaque(&self, pid: u32, ttl_secs: u64) -> bool {
        if pid == 0 {
            return false;
        }
        let Ok(mut guard) = self.opaque_pids.lock() else {
            return false;
        };
        if let Some(&ts) = guard.get(&pid) {
            if ts.elapsed() <= Duration::from_secs(ttl_secs) {
                return true;
            }
            guard.remove(&pid);
        }
        false
    }

    pub fn mark_pid_opaque(&self, pid: u32) {
        if pid == 0 {
            return;
        }
        if let Ok(mut guard) = self.opaque_pids.lock() {
            if guard.len() >= MAX_OPAQUE_PIDS && !guard.contains_key(&pid) {
                guard.retain(|_, ts| ts.elapsed() <= Duration::from_secs(60));
                if guard.len() >= MAX_OPAQUE_PIDS {
                    let oldest_pid = guard
                        .iter()
                        .min_by_key(|(_, ts)| *ts)
                        .map(|(&k, _)| k);
                    if let Some(oldest_pid) = oldest_pid {
                        guard.remove(&oldest_pid);
                    }
                }
            }
            guard.insert(pid, Instant::now());
        }
    }

    pub fn clear_pid_opaque(&self, pid: u32) {
        if pid == 0 {
            return;
        }
        if let Ok(mut guard) = self.opaque_pids.lock() {
            guard.remove(&pid);
        }
    }

    pub fn find_ref(&self, id: u32) -> Option<UiElement> {
        let last_meta = {
            let guard = self.last_snapshot.lock().ok()?;
            if let Some(last) = guard.as_ref() {
                if let Some(el) = last.elements.iter().find(|e| e.id == id) {
                    return Some(el.clone());
                }
                Some((last.generation, last.captured_at))
            } else {
                None
            }
        };
        let hot_guard = self.hot_snapshot.lock().ok()?;
        let (_, hot) = hot_guard.as_ref()?;
        let hot_is_newer = match last_meta {
            None => true,
            Some((last_gen, last_ts)) => {
                hot.generation > last_gen
                    || (hot.generation == last_gen && hot.captured_at > last_ts)
            }
        };
        if hot_is_newer {
            return hot.elements.iter().find(|e| e.id == id).cloned();
        }
        None
    }

    /// Carries `#id` forward across consecutive snapshots of the same `window_hwnd`.
    /// Call before `store_snapshot(snap)` so `last_snapshot` still holds the previous frame.
    pub fn assign_stable_ids(&self, snap: &mut UiSnapshot) {
        let prev_same_hwnd: Option<Vec<(IdKey, u32)>> = self
            .last_snapshot
            .lock()
            .ok()
            .and_then(|guard| {
                let prev = guard.as_ref()?;
                if prev.window_hwnd == 0 || prev.window_hwnd != snap.window_hwnd {
                    return None;
                }
                let pairs = prev
                    .elements
                    .iter()
                    .map(|e| (id_key_for(e), e.id))
                    .collect();
                Some(pairs)
            });

        let Some(prev_pairs) = prev_same_hwnd else {
            let n = snap.elements.len() as u32;
            for (i, el) in snap.elements.iter_mut().enumerate() {
                el.id = i as u32 + 1;
            }
            self.next_elem_id.store(n.saturating_add(1), Ordering::Release);
            return;
        };

        let mut pools: HashMap<IdKey, VecDeque<u32>> = HashMap::with_capacity(prev_pairs.len());
        let mut max_prev_id = 0u32;
        for (k, id) in prev_pairs {
            if id > max_prev_id {
                max_prev_id = id;
            }
            pools.entry(k).or_default().push_back(id);
        }

        let floor = max_prev_id.saturating_add(1).max(1);
        let _ = self.next_elem_id.fetch_max(floor, Ordering::AcqRel);

        for el in &mut snap.elements {
            let key = id_key_for(el);
            if let Some(id) = pools.get_mut(&key).and_then(VecDeque::pop_front) {
                el.id = id;
            } else {
                el.id = self.next_elem_id.fetch_add(1, Ordering::AcqRel).max(1);
            }
        }
    }

    /// Returns a compact `+ / ~ / -` delta comparing `current` against `prev_snapshot`
    /// when both share the same `window_hwnd` and `<50%` of elements changed.
    /// Call after `store_snapshot(current.clone())` (which shifts old `last_snapshot` to `prev_snapshot`).
    pub fn format_delta(&self, current: &UiSnapshot, max_chars: usize) -> Option<String> {
        let prev_guard = self.prev_snapshot.lock().ok()?;
        let prev = prev_guard.as_ref()?;
        format_snapshot_delta(prev, current, max_chars)
    }
}

type IdKey = (String, String, String, i32, i32);

fn id_key_for(el: &UiElement) -> IdKey {
    (
        el.role.clone(),
        el.automation_id.clone(),
        el.name.clone(),
        el.rect.x >> 3,
        el.rect.y >> 3,
    )
}

fn sanitize_inline(s: &str, max_chars: usize) -> String {
    let mut cleaned = String::with_capacity(s.len().min(max_chars.saturating_mul(4)));
    let mut prev_space = true;
    for ch in s.chars() {
        let c = if ch == '\r' || ch == '\n' || ch == '\t' || ch.is_control() {
            ' '
        } else {
            ch
        };
        if c == ' ' {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(c);
            prev_space = false;
        }
    }
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = trimmed.chars().take(keep).collect();
    out.push('…');
    out
}

fn utc_epoch_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn format_context_summary_now(snap: &UiSnapshot) -> String {
    format_context_summary(snap, utc_epoch_ms())
}

pub fn format_context_summary(snap: &UiSnapshot, ts_ms: u128) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(CONTEXT_MAX_LINES);
    lines.push(format!(
        "TS_MS={ts_ms} GEN={} HWND={}",
        snap.generation, snap.window_hwnd
    ));

    let title = sanitize_inline(&snap.window_title, 110);
    let exe = sanitize_inline(&snap.window_exe, 48);
    let opaque_tag = if snap.is_opaque_uia {
        " opaque_uia"
    } else {
        ""
    };
    lines.push(format!(
        "Window: {title} ({exe}) rect=({},{} {}x{}){opaque_tag}",
        snap.window_rect.x, snap.window_rect.y, snap.window_rect.w, snap.window_rect.h
    ));

    if !snap.popups.is_empty() {
        let p_items: Vec<String> = snap
            .popups
            .iter()
            .take(5)
            .map(|p| {
                let (cx, cy) = p.rect.center();
                format!(
                    "[{} {}x{} @({},{})]",
                    sanitize_inline(&p.kind, 24),
                    p.rect.w,
                    p.rect.h,
                    cx,
                    cy
                )
            })
            .collect();
        lines.push(sanitize_inline(&format!("Popups: {}", p_items.join(" ")), 240));
    }

    if !snap.observations.is_empty() {
        let obs_joined = snap
            .observations
            .iter()
            .take(4)
            .map(|o| sanitize_inline(o, 80))
            .collect::<Vec<_>>()
            .join(" | ");
        lines.push(sanitize_inline(&format!("Obs: {obs_joined}"), 240));
    }

    let mut elem_count = 0usize;
    for el in &snap.elements {
        if elem_count >= CONTEXT_MAX_ELEMENTS || lines.len() >= CONTEXT_MAX_LINES {
            break;
        }
        if !el.rect.is_valid() {
            continue;
        }
        let (cx, cy) = el.rect.center();
        let role = sanitize_inline(&el.role, 24);
        let raw_label = if !el.name.is_empty() {
            &el.name
        } else {
            &el.automation_id
        };
        let label = sanitize_inline(raw_label, 60);
        lines.push(format!("#{} [{role}] \"{label}\" @({cx},{cy})", el.id));
        elem_count += 1;
    }

    let mut out = String::new();
    let mut used_chars = 0usize;
    let mut emitted_lines = 0usize;
    for line in lines {
        if emitted_lines >= CONTEXT_MAX_LINES {
            break;
        }
        let sep = usize::from(emitted_lines > 0);
        let line_chars = line.chars().count();
        if used_chars + sep + line_chars > CONTEXT_MAX_CHARS {
            if emitted_lines < 2 {
                let avail = CONTEXT_MAX_CHARS.saturating_sub(used_chars + sep);
                if avail > 0 {
                    if emitted_lines > 0 {
                        out.push('\n');
                    }
                    let truncated = sanitize_inline(&line, avail);
                    out.push_str(&truncated);
                }
            }
            break;
        }
        if emitted_lines > 0 {
            out.push('\n');
            used_chars += 1;
        }
        out.push_str(&line);
        used_chars += line_chars;
        emitted_lines += 1;
    }
    out
}

pub(crate) fn write_context_text_to(path: &Path, text: &str) {
    let _guard = CONTEXT_WRITE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(parent) = path.parent() else {
        return;
    };
    if !parent.exists() && fs::create_dir_all(parent).is_err() {
        return;
    }
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("skydive_context");
    let pid = std::process::id();
    let seq = CONTEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!("{stem}.{pid}.{seq}.tmp"));

    let wrote_ok = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(text.as_bytes())?;
        f.flush()
    })()
    .is_ok();

    if !wrote_ok {
        let _ = fs::remove_file(&tmp_path);
        return;
    }

    for attempt in 0..3 {
        if fs::rename(&tmp_path, path).is_ok() {
            return;
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let _ = fs::remove_file(&tmp_path);
}

#[cfg(not(test))]
fn write_context_best_effort(text: &str) {
    write_context_text_to(&context_path(), text);
}

#[cfg(test)]
fn write_context_best_effort(_text: &str) {}

fn format_elem_line(prefix: char, el: &UiElement) -> String {
    let (cx, cy) = el.rect.center();
    let mut s = format!("{prefix} #{} [{}]", el.id, el.role);
    if !el.name.is_empty() {
        s.push_str(&format!(" \"{}\"", el.name));
    }
    if let Some(v) = &el.value {
        if !v.is_empty() {
            s.push_str(&format!(" val=\"{v}\""));
        }
    }
    if !el.enabled {
        s.push_str(" [disabled]");
    }
    s.push_str(&format!(" @({cx},{cy})"));
    s
}

pub(crate) fn format_snapshot_delta(
    prev: &UiSnapshot,
    current: &UiSnapshot,
    max_chars: usize,
) -> Option<String> {
    if prev.window_hwnd == 0 || prev.window_hwnd != current.window_hwnd {
        return None;
    }
    if prev.is_opaque_uia || current.is_opaque_uia {
        return None;
    }

    let prev_map: HashMap<u32, &UiElement> = prev.elements.iter().map(|e| (e.id, e)).collect();
    let cur_map: HashMap<u32, &UiElement> = current.elements.iter().map(|e| (e.id, e)).collect();

    let mut added: Vec<&UiElement> = Vec::new();
    let mut changed: Vec<&UiElement> = Vec::new();
    let mut removed: Vec<u32> = Vec::new();

    for el in &current.elements {
        match prev_map.get(&el.id) {
            None => added.push(el),
            Some(old) => {
                let moved = (el.rect.x - old.rect.x).abs() > 12
                    || (el.rect.y - old.rect.y).abs() > 12;
                if el.value != old.value
                    || el.enabled != old.enabled
                    || el.name != old.name
                    || moved
                {
                    changed.push(el);
                }
            }
        }
    }
    for old in &prev.elements {
        if !cur_map.contains_key(&old.id) {
            removed.push(old.id);
        }
    }

    let change_count = added.len() + changed.len() + removed.len();
    let popups_changed = prev.popups != current.popups;
    let obs_changed = prev.observations != current.observations;
    let denom = prev.elements.len().max(current.elements.len()).max(1);
    if change_count * 2 >= denom {
        return None;
    }

    let cap = max_chars.clamp(128, 4200);
    let status = if current.is_opaque_uia {
        "opaque_uia"
    } else if current.complete {
        "complete"
    } else {
        "partial"
    };
    let doc_tag = if current.has_document { " Document" } else { "" };
    let header = format!(
        "Window: {} | \"{}\" (hwnd={}, rect={},{},{}x{}) | Δ gen={} {}ms ({} elems, +{} ~{} -{}) [{}{}]",
        current.window_exe,
        current.window_title,
        current.window_hwnd,
        current.window_rect.x,
        current.window_rect.y,
        current.window_rect.w,
        current.window_rect.h,
        current.generation,
        current.elapsed_ms,
        current.elements.len(),
        added.len(),
        changed.len(),
        removed.len(),
        status,
        doc_tag,
    );

    if change_count == 0 && !popups_changed && !obs_changed {
        let mut lines = vec![header, "= unchanged".to_string()];
        if !current.popups.is_empty() {
            let p_items: Vec<String> = current
                .popups
                .iter()
                .map(|p| {
                    let (cx, cy) = p.rect.center();
                    format!("[{} {}x{} @({},{})]", p.kind, p.rect.w, p.rect.h, cx, cy)
                })
                .collect();
            lines.push(format!("Popups: {}", p_items.join(" ")));
        }
        if !current.observations.is_empty() {
            lines.push(format!("Obs: {}", current.observations.join(" | ")));
        }
        let mut out = lines.join("\n");
        if out.chars().count() > cap {
            out = out.chars().take(cap.saturating_sub(1)).collect();
            out.push('…');
        }
        return Some(out);
    }

    let mut lines: Vec<String> = Vec::with_capacity(added.len() + changed.len() + 4);
    lines.push(header);
    if !current.popups.is_empty() {
        let p_items: Vec<String> = current
            .popups
            .iter()
            .map(|p| {
                let (cx, cy) = p.rect.center();
                format!("[{} {}x{} @({},{})]", p.kind, p.rect.w, p.rect.h, cx, cy)
            })
            .collect();
        lines.push(format!("Popups: {}", p_items.join(" ")));
    } else if popups_changed {
        lines.push("Popups: (closed)".to_string());
    }
    if !current.observations.is_empty() {
        lines.push(format!("Obs: {}", current.observations.join(" | ")));
    } else if obs_changed {
        lines.push("Obs: (cleared)".to_string());
    }
    for el in &added {
        lines.push(format_elem_line('+', el));
    }
    for el in &changed {
        lines.push(format_elem_line('~', el));
    }
    if !removed.is_empty() {
        let ids: Vec<String> = removed.iter().map(|id| format!("#{id}")).collect();
        lines.push(format!("- {}", ids.join(" ")));
    }

    let mut out = String::new();
    let mut used = 0usize;
    for (idx, line) in lines.iter().enumerate() {
        let extra = if idx == 0 { 0 } else { 1 };
        let line_len = line.chars().count();
        let remaining_lines = lines.len().saturating_sub(idx);
        let reserve = if idx > 0 && remaining_lines > 1 { 20 } else { 0 };
        if idx > 0 && used + extra + line_len + reserve > cap {
            let note = format!("\n… (+{remaining_lines} more)");
            if used + note.chars().count() <= cap {
                out.push_str(&note);
            }
            break;
        }
        if idx > 0 {
            out.push('\n');
            used += 1;
        }
        if line_len > cap.saturating_sub(used) {
            let take = cap.saturating_sub(used + 1);
            out.extend(line.chars().take(take));
            out.push('…');
            break;
        }
        out.push_str(line);
        used += line_len;
    }

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_el(id: u32, role: &str, name: &str, x: i32, y: i32) -> UiElement {
        UiElement {
            id,
            role: role.to_string(),
            name: name.to_string(),
            value: None,
            automation_id: String::new(),
            rect: Rect { x, y, w: 80, h: 24 },
            enabled: true,
            hwnd: 42,
        }
    }

    fn mk_snap(gen: u64, hwnd: isize, elems: Vec<UiElement>) -> UiSnapshot {
        UiSnapshot {
            generation: gen,
            captured_at: Instant::now(),
            window_title: "Test".into(),
            window_exe: "app.exe".into(),
            window_hwnd: hwnd,
            window_rect: Rect { x: 0, y: 0, w: 800, h: 600 },
            elements: elems,
            popups: Vec::new(),
            observations: Vec::new(),
            elapsed_ms: 2,
            complete: true,
            has_document: false,
            is_opaque_uia: false,
        }
    }

    #[test]
    fn stable_ids_carry_forward_and_reset_on_hwnd_change() {
        let st = AppState::new();
        let mut s1 = mk_snap(
            1,
            100,
            vec![
                mk_el(99, "Button", "OK", 10, 20),
                mk_el(98, "Edit", "Query", 10, 60),
            ],
        );
        st.assign_stable_ids(&mut s1);
        assert_eq!(s1.elements[0].id, 1);
        assert_eq!(s1.elements[1].id, 2);
        st.store_snapshot(s1);

        // Slight jitter (<8px bucket) + new button inserted at front
        let mut s2 = mk_snap(
            2,
            100,
            vec![
                mk_el(1, "Button", "New", 200, 20),
                mk_el(2, "Button", "OK", 12, 22),
                mk_el(3, "Edit", "Query", 10, 60),
            ],
        );
        st.assign_stable_ids(&mut s2);
        assert_eq!(s2.elements[0].id, 3);
        assert_eq!(s2.elements[1].id, 1);
        assert_eq!(s2.elements[2].id, 2);
        st.store_snapshot(s2);

        // Different HWND resets numbering to 1..N
        let mut s3 = mk_snap(3, 200, vec![mk_el(7, "Button", "Other", 10, 20)]);
        st.assign_stable_ids(&mut s3);
        assert_eq!(s3.elements[0].id, 1);
    }

    #[test]
    fn delta_emits_compact_diff_and_respects_threshold_and_cap() {
        let st = AppState::new();
        let base_elems: Vec<UiElement> = (1..=7)
            .map(|i| mk_el(i, "Button", &format!("B{i}"), i as i32 * 40, 20))
            .collect();
        st.store_snapshot(mk_snap(1, 55, base_elems.clone()));

        let mut next = base_elems.clone();
        next.remove(4); // remove #5
        next[1].value = Some("edited".into()); // modify #2
        next.push(mk_el(8, "Button", "Added", 400, 20)); // add #8
        let s2 = mk_snap(2, 55, next);
        st.store_snapshot(s2.clone());

        // 3/7 = 42.8% < 50%
        let d = st.format_delta(&s2, 4200).expect("delta expected");
        assert!(d.contains("+1 ~1 -1"), "got: {d}");
        assert!(d.contains("+ #8"), "got: {d}");
        assert!(d.contains("~ #2"), "got: {d}");
        assert!(d.contains("- #5"), "got: {d}");

        // >= 50% changed returns None
        let heavy = mk_snap(3, 55, vec![mk_el(99, "Button", "Only", 0, 0)]);
        assert!(st.format_delta(&heavy, 4200).is_none());

        // Cap enforcement
        let capped = st.format_delta(&s2, 130).expect("capped delta");
        assert!(capped.chars().count() <= 130);
    }

    #[test]
    fn hot_snapshot_and_opaque_pid_respect_epoch_and_ttl() {
        let st = AppState::new();
        let ep = st.current_dirty_epoch();
        st.store_hot_snapshot(ep, mk_snap(1, 77, vec![mk_el(1, "Button", "A", 0, 0)]));
        assert!(st.get_hot_snapshot(77, ep, 900).is_some());
        assert!(st.get_hot_snapshot(88, ep, 900).is_none());
        let ep2 = st.bump_dirty();
        assert!(st.get_hot_snapshot(77, ep2, 900).is_none());

        st.mark_pid_opaque(1234);
        assert!(st.is_pid_opaque(1234, 60));
        st.clear_pid_opaque(1234);
        assert!(!st.is_pid_opaque(1234, 60));
    }

    #[test]
    fn delta_surfaces_popup_and_observation_changes_without_unchanged() {
        let base = mk_snap(1, 42, vec![mk_el(1, "Button", "Equals", 10, 10)]);
        let mut with_obs = base.clone();
        with_obs.generation = 2;
        with_obs.observations = vec!["Показано значение 512".into()];
        let out_obs = format_snapshot_delta(&base, &with_obs, 400).expect("delta");
        assert!(!out_obs.contains("= unchanged"));
        assert!(out_obs.contains("Obs: Показано значение 512"));

        let mut with_popup = base.clone();
        with_popup.generation = 3;
        with_popup.popups = vec![PopupSummary {
            hwnd: 77,
            class_name: "#32768".into(),
            kind: "win32_menu".into(),
            rect: Rect { x: 100, y: 120, w: 180, h: 90 },
        }];
        let out_pop = format_snapshot_delta(&base, &with_popup, 400).expect("delta");
        assert!(!out_pop.contains("= unchanged"));
        assert!(out_pop.contains("Popups: [win32_menu 180x90 @(190,165)]"));
        let out_closed = format_snapshot_delta(&with_popup, &base, 400).expect("delta");
        assert!(out_closed.contains("Popups: (closed)"));
        assert!(out_obs.chars().count() <= 400);
    }

    #[test]
    fn abort_reason_lifecycle_and_backcompat() {
        let st = AppState::new();
        assert!(!st.is_act_active());
        assert!(!st.is_aborted());
        assert_eq!(st.abort_reason(), AbortReason::None);

        st.begin_act();
        assert!(st.is_act_active());
        assert!(!st.is_aborted());
        assert_eq!(st.abort_reason(), AbortReason::None);

        // No-op on None
        st.trigger_abort_reason(AbortReason::None);
        assert!(!st.is_aborted());
        assert_eq!(st.abort_reason(), AbortReason::None);

        // Backcompat trigger_abort -> UserEsc
        st.trigger_abort();
        assert!(st.is_aborted());
        assert_eq!(st.abort_reason(), AbortReason::UserEsc);

        // reset_abort clears flag & reason
        st.reset_abort();
        assert!(!st.is_aborted());
        assert_eq!(st.abort_reason(), AbortReason::None);

        // begin_act clears prior abort state and activates
        st.trigger_abort_reason(AbortReason::UserEsc);
        assert!(st.is_aborted());
        st.end_act();
        assert!(!st.is_act_active());
        st.begin_act();
        assert!(st.is_act_active());
        assert!(!st.is_aborted());
        assert_eq!(st.abort_reason(), AbortReason::None);
        assert_eq!(AbortReason::from_u8(2), AbortReason::None);
        assert_eq!(AbortReason::from_u8(99), AbortReason::None);
    }

    #[test]
    fn context_summary_caps_lines_chars_and_writes_atomically() {
        let mut elems = Vec::new();
        for i in 1..=50 {
            elems.push(mk_el(
                i,
                "Button",
                &format!("Кнопка\nномер {i} с довольно длинным названием для проверки обрезки"),
                i as i32 * 10,
                i as i32 * 20,
            ));
        }
        let mut snap = mk_snap(7, 999, elems);
        snap.window_title = "Spotify\nDesktop".into();
        snap.window_exe = "Spotify.exe".into();
        snap.is_opaque_uia = true;
        snap.popups = vec![PopupSummary {
            hwnd: 88,
            class_name: "#32768".into(),
            kind: "menu".into(),
            rect: Rect { x: 10, y: 20, w: 100, h: 50 },
        }];
        snap.observations = vec!["Track paused".into()];

        let text = format_context_summary(&snap, 1_700_000_000_123);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines.len() <= CONTEXT_MAX_LINES, "lines={}", lines.len());
        assert!(text.chars().count() <= CONTEXT_MAX_CHARS, "chars={}", text.chars().count());
        assert_eq!(lines[0], "TS_MS=1700000000123 GEN=7 HWND=999");
        assert!(lines[1].contains("Window: Spotify Desktop (Spotify.exe) rect=(0,0 800x600) opaque_uia"));
        assert!(lines[2].starts_with("Popups: [menu 100x50 @(60,45)]"));
        assert!(lines[3].starts_with("Obs: Track paused"));
        assert!(lines[4].starts_with("#1 [Button] \"Кнопка номер 1"));
        assert!(text.contains("@(50,42)") || text.contains("@("));

        // Verify atomic temp + rename leaves no .tmp file behind.
        let dir = std::env::temp_dir().join(format!(
            "skydive_ctx_test_{}_{}",
            std::process::id(),
            utc_epoch_ms()
        ));
        let path = dir.join("skydive_context.txt");
        write_context_text_to(&path, &text);
        let read_back = fs::read_to_string(&path).expect("context written");
        assert_eq!(read_back, text);
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .expect("read_dir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftovers, vec!["skydive_context.txt".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fresh_hot_snapshot_checks_epoch_and_age() {
        let st = AppState::new();
        assert!(st.fresh_hot_snapshot(900).is_none());
        let ep = st.current_dirty_epoch();
        st.store_hot_snapshot(ep, mk_snap(1, 55, vec![mk_el(1, "Button", "Play", 10, 10)]));
        assert!(st.fresh_hot_snapshot(900).is_some());
        st.bump_dirty();
        assert!(st.fresh_hot_snapshot(900).is_none());
    }

    #[test]
    fn find_ref_checks_last_snapshot_first_then_newer_hot_snapshot() {
        let st = AppState::new();
        let ep = st.current_dirty_epoch();

        // No last_snapshot yet -> falls back to hot_snapshot (#7 from [SKYDIVE_LIVE_CONTEXT])
        st.store_hot_snapshot(ep, mk_snap(1, 55, vec![mk_el(7, "Button", "HotPlay", 10, 10)]));
        assert_eq!(st.find_ref(7).map(|e| e.name), Some("HotPlay".into()));

        // last_snapshot takes precedence when it has the id
        st.store_snapshot(mk_snap(
            2,
            55,
            vec![mk_el(7, "Button", "LastPlay", 20, 20)],
        ));
        assert_eq!(st.find_ref(7).map(|e| e.name), Some("LastPlay".into()));

        // Stale hot_snapshot (gen 1 < last gen 2) is NOT used as fallback for missing ids
        st.store_hot_snapshot(ep, mk_snap(1, 55, vec![mk_el(9, "Button", "StaleHot", 30, 30)]));
        assert!(st.find_ref(9).is_none());

        // Newer hot_snapshot (gen 3 > last gen 2) IS used as fallback for missing ids
        st.store_hot_snapshot(ep, mk_snap(3, 55, vec![mk_el(9, "Button", "FreshHot", 40, 40)]));
        assert_eq!(st.find_ref(9).map(|e| e.name), Some("FreshHot".into()));
    }

    #[test]
    fn resolve_context_path_prefers_userprofile_then_temp() {
        let with_profile = resolve_context_path(Some(r"C:\Users\Example"));
        assert_eq!(
            with_profile,
            PathBuf::from(r"C:\Users\Example")
                .join(".gemini")
                .join("antigravity-cli")
                .join("skydive_context.txt")
        );
        assert_eq!(
            resolve_context_path(Some("")),
            std::env::temp_dir().join("skydive_context.txt")
        );
        assert_eq!(
            resolve_context_path(None),
            std::env::temp_dir().join("skydive_context.txt")
        );
    }
}
