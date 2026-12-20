use crate::capture;
use crate::input;
use crate::ocr;
use crate::overlay::{self, HudState, OverlayHandle, OverlayItem};
use crate::state::{AppState, Rect, UiElement, UiSnapshot};
use crate::uia::{self, UiaClient};
use crate::verify;
use serde_json::Value;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, ShowWindow,
    WindowFromPoint, GA_ROOT, SW_MINIMIZE,
};

const GUIDING_PILL_TEXT: &str = "Подсказываю";
const PILL_SUMMARY_MAX_CHARS: usize = 30;
const PILL_NAME_MAX_CHARS: usize = 24;
const SHORT_WAIT_SKIP_MS: u64 = 300;
const QUICK_TOAST_TTL_MS: u32 = 1800;
const DEFAULT_GUIDE_COLOR: [u8; 3] = [0, 229, 255]; // #00E5FF
const DEFAULT_MAX_ELEMENTS: usize = 140;
const DEFAULT_UIA_BUDGET_MS: u64 = 180;
const MAX_UIA_TEXT_CHARS: usize = 4200;
const DEFAULT_MAX_WIDTH: u32 = 1024;
const DEFAULT_JPEG_QUALITY: u8 = 62;
const DEFAULT_PACE_MS: u64 = 8;
const MAX_OCR_FIND_HITS: usize = 25;
const VERIFY_SETTLE_MS: u64 = 48;
const OPAQUE_UIA_HINT: &str = "opaque_uia — use click_text, hotkeys, or skydive_live.jpg";

struct ResolvedTarget {
    x: i32,
    y: i32,
    hwnd: isize,
    stale_note: Option<String>,
    used_ocr: bool,
}

struct VerificationCtx {
    probe: verify::PreActionProbe,
    pre_ctrl: Option<uia::ControlReadback>,
    target_hwnd: isize,
    ctrl_pt: Option<(i32, i32)>,
    expected_text: Option<String>,
    is_clear: bool,
}

struct ActSessionGuard {
    state: Arc<AppState>,
    last_step_orig: Option<POINT>,
    pen_hover_active: bool,
    mouse_hold_active: bool,
}

impl ActSessionGuard {
    fn new(state: Arc<AppState>) -> Self {
        state.begin_act();
        Self {
            state,
            last_step_orig: None,
            pen_hover_active: false,
            mouse_hold_active: false,
        }
    }

    fn has_open_gesture(&self) -> bool {
        self.pen_hover_active
            || self.mouse_hold_active
            || input::pen_in_contact()
            || input::has_held_mouse_buttons()
    }

    /// Reuse the chain's captured cursor origin while a pen-hover/contact or
    /// held-mouse gesture is open; otherwise sample a fresh cursor position so
    /// we never yank back a mouse the user moved between steps.
    fn step_orig(&mut self, in_pointer_chain: bool) -> POINT {
        if in_pointer_chain {
            if let Some(pt) = self.last_step_orig {
                return pt;
            }
        }
        let pt = input::get_cursor_pos();
        self.last_step_orig = pt;
        pt.unwrap_or(POINT { x: 0, y: 0 })
    }

    fn should_restore_cursor(&self) -> bool {
        self.last_step_orig.is_some()
    }
}

impl Drop for ActSessionGuard {
    fn drop(&mut self) {
        let gesture_open = self.has_open_gesture();
        input::release_all_held_inputs();
        if gesture_open {
            if let Some(orig) = self.last_step_orig {
                let _ = input::restore_cursor_pos(orig);
            }
        }
        self.state.end_act();
    }
}

#[inline]
pub(crate) fn op_keeps_pen_chain(next_op: Option<&str>) -> bool {
    next_op.is_some_and(|n| {
        matches!(
            n,
            "click" | "click_text" | "mouse_down" | "mouse_up" | "drag" | "hover" | "move"
        )
    })
}

#[inline]
fn is_abort_error(err: &str) -> bool {
    err == "ABORTED_BY_USER_ESC"
}

pub(crate) fn validate_bg_click(
    button: input::MouseBtn,
    button_raw: &str,
    count: u32,
    modifiers: &[input::KeySpec],
) -> Result<(), String> {
    if button != input::MouseBtn::Left {
        return Err(format!(
            "bg=true click only supports button='left' (got '{button_raw}')"
        ));
    }
    if count > 1 {
        return Err(format!(
            "bg=true click only supports count=1 (got count={count})"
        ));
    }
    if !modifiers.is_empty() {
        return Err("bg=true click does not support modifiers".into());
    }
    Ok(())
}

fn parse_step_modifiers(step: &Value) -> Result<Vec<input::KeySpec>, String> {
    match step.get("modifiers") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                Ok(Vec::new())
            } else {
                input::parse_modifiers(&[s.as_str()])
            }
        }
        Some(Value::Array(arr)) => {
            let mut items = Vec::with_capacity(arr.len());
            for v in arr {
                let s = v
                    .as_str()
                    .ok_or_else(|| "Invalid 'modifiers' entry: expected string".to_string())?;
                items.push(s);
            }
            input::parse_modifiers(&items)
        }
        Some(_) => Err("Invalid 'modifiers': expected array of strings or string".into()),
    }
}

fn step_has_modifier(step: &Value, needle: &str) -> bool {
    match step.get("modifiers") {
        Some(Value::String(s)) => input::tokenize_hotkey(s).iter().any(|t| {
            matches!(
                t.to_ascii_lowercase().as_str(),
                "ctrl" | "control" | "lctrl" | "rctrl" if needle == "ctrl"
            ) || t.eq_ignore_ascii_case(needle)
        }),
        Some(Value::Array(arr)) => arr.iter().filter_map(|v| v.as_str()).any(|s| {
            let low = s.trim().to_ascii_lowercase();
            (needle == "ctrl" && matches!(low.as_str(), "ctrl" | "control" | "lctrl" | "rctrl"))
                || low == needle
        }),
        _ => false,
    }
}

pub struct ToolOutput {
    pub text: String,
    pub image_jpeg_b64: Option<String>,
}

pub struct Executor {
    state: Arc<AppState>,
    uia: UiaClient,
    overlay: OverlayHandle,
    act_lock: Mutex<()>,
}

impl Executor {
    pub fn new(state: Arc<AppState>, uia: UiaClient, overlay: OverlayHandle) -> Self {
        Self {
            state,
            uia,
            overlay,
            act_lock: Mutex::new(()),
        }
    }

    pub fn dispatch(&self, tool: &str, args: &Value) -> Result<ToolOutput, String> {
        match tool {
            "see" => self.see(args),
            "find" => self.find(args),
            "act" => self.act(args),
            "quick" => self.quick(args),
            "guide" => self.guide(args),
            "clipboard" => self.clipboard(args),
            _ => Err(format!("Unknown tool: {tool}")),
        }
    }

    pub fn see(&self, args: &Value) -> Result<ToolOutput, String> {
        let mode = opt_str(args, "mode").unwrap_or("both");
        let window_q = opt_nonempty_str(args, "window");
        let max_width = opt_u64(args, "max_width")
            .unwrap_or(DEFAULT_MAX_WIDTH as u64)
            .clamp(320, 3840) as u32;
        let quality = opt_u64(args, "quality")
            .unwrap_or(DEFAULT_JPEG_QUALITY as u64)
            .clamp(35, 95) as u8;
        let region = parse_region(args.get("region"))?;
        let grid = opt_bool(args, "grid").unwrap_or(false);

        self.overlay.touch_presence();

        match mode {
            "windows" => {
                let wins = uia::list_windows();
                let m = capture::get_screen_metrics();
                let mut lines = Vec::with_capacity(wins.len() + 1);
                lines.push(format!(
                    "Windows ({}) | Screen: {}x{} | Cursor: ({},{})",
                    wins.len(),
                    m.primary_w,
                    m.primary_h,
                    m.cursor_x,
                    m.cursor_y
                ));
                for w in &wins {
                    let mut flags = String::new();
                    if w.is_foreground {
                        flags.push_str("[FG]");
                    }
                    if w.is_minimized {
                        flags.push_str("[min]");
                    }
                    let prefix = if flags.is_empty() {
                        String::new()
                    } else {
                        format!("{flags} ")
                    };
                    lines.push(format!(
                        "{prefix}{} | \"{}\" rect=({},{} {}x{}) hwnd={} pid={}",
                        w.exe, w.title, w.rect.x, w.rect.y, w.rect.w, w.rect.h, w.hwnd, w.pid
                    ));
                }
                Ok(ToolOutput {
                    text: cap_lines_to_chars(&lines, MAX_UIA_TEXT_CHARS),
                    image_jpeg_b64: None,
                })
            }
            "ui" => {
                let hwnd = resolve_window_hwnd(window_q)?;
                let snap = self.take_and_store_snapshot(hwnd)?;
                Ok(ToolOutput {
                    text: format_snapshot(&snap, None),
                    image_jpeg_b64: None,
                })
            }
            "both" => {
                let annotate_ui = opt_bool(args, "annotate_ui").unwrap_or(true);
                let hwnd = resolve_window_hwnd(window_q)?;
                let snap = self.take_and_store_snapshot(hwnd)?;
                let cap_region = default_capture_region(&snap, region);
                let annotate = if annotate_ui {
                    Some(snap.elements.as_slice())
                } else {
                    None
                };
                let cap = capture::capture_jpeg(cap_region, max_width, quality, annotate, grid)?;
                Ok(ToolOutput {
                    text: format_snapshot(&snap, Some(&cap)),
                    image_jpeg_b64: Some(cap.base64_jpeg),
                })
            }
            "screen" => {
                let annotate_ui = opt_bool(args, "annotate_ui").unwrap_or(false);
                let snap = if annotate_ui {
                    let hwnd = resolve_window_hwnd(window_q)?;
                    Some(self.take_and_store_snapshot(hwnd)?)
                } else {
                    None
                };
                let cap_region = region.or_else(|| {
                    if let Some(s) = &snap {
                        capture::get_monitor_rect_for_hwnd(s.window_hwnd)
                    } else if let Some(q) = window_q {
                        uia::find_window_by_query(q)
                            .and_then(|w| capture::get_monitor_rect_for_hwnd(w.hwnd))
                    } else {
                        None
                    }
                });
                let annotate = snap.as_ref().map(|s| s.elements.as_slice());
                let cap = capture::capture_jpeg(cap_region, max_width, quality, annotate, grid)?;
                let text = match &snap {
                    Some(s) => format_snapshot(s, Some(&cap)),
                    None => {
                        let m = capture::get_screen_metrics();
                        format!(
                            "Screen: {}x{} | Cursor: ({},{}) | Region: ({},{} {}x{}) | JPEG: {}x{} {}B {}ms",
                            m.primary_w,
                            m.primary_h,
                            m.cursor_x,
                            m.cursor_y,
                            cap.orig_rect.x,
                            cap.orig_rect.y,
                            cap.orig_rect.w,
                            cap.orig_rect.h,
                            cap.out_w,
                            cap.out_h,
                            cap.bytes,
                            cap.elapsed_ms
                        )
                    }
                };
                Ok(ToolOutput {
                    text,
                    image_jpeg_b64: Some(cap.base64_jpeg),
                })
            }
            other => Err(format!(
                "Invalid see mode '{other}' (expected: both, ui, screen, windows)"
            )),
        }
    }

    pub fn find(&self, args: &Value) -> Result<ToolOutput, String> {
        let query = req_nonempty_str(args, "query")?;
        let role_filter = opt_nonempty_str(args, "role");
        let window_q = opt_nonempty_str(args, "window");

        self.overlay.touch_presence();

        let hwnd = resolve_window_hwnd(window_q)?;
        let mut snap = self.uia.find_elements(
            hwnd,
            query,
            role_filter,
            DEFAULT_UIA_BUDGET_MS,
            self.state.next_gen(),
        )?;
        let mut ocr_note: Option<String> = None;
        if snap.elements.is_empty()
            && snap.window_rect.is_valid()
            && (snap.is_opaque_uia || role_filter.is_none())
        {
            let t_ocr = Instant::now();
            if let Ok(matches) = ocr::find_text_ocr(&snap.window_rect, query) {
                let ocr_ms = t_ocr.elapsed().as_millis();
                if !matches.is_empty() {
                    let hit_hwnd = effective_hwnd(snap.window_hwnd);
                    let elems = ocr_matches_to_elements(matches, hit_hwnd, MAX_OCR_FIND_HITS);
                    let n = elems.len();
                    snap.elements = elems;
                    ocr_note = Some(format!(" | OCR: {ocr_ms}ms ({n} hits)"));
                }
            }
        }
        self.state.assign_stable_ids(&mut snap);
        self.state.store_filtered_snapshot(snap.clone());

        let status = if ocr_note.is_some() {
            "ocr_fallback"
        } else if snap.is_opaque_uia {
            OPAQUE_UIA_HINT
        } else if snap.complete {
            "complete"
        } else {
            "partial"
        };
        let doc_hint = if snap.has_document {
            " | Document (verify coords inside Document rect)"
        } else {
            ""
        };
        let ocr_tag = ocr_note.as_deref().unwrap_or("");

        let mut lines = Vec::with_capacity(snap.elements.len() + 1);
        lines.push(format!(
            "Window: {} ({}) | Matches: {} | UIA: {}ms ({}{}{})",
            snap.window_title,
            snap.window_exe,
            snap.elements.len(),
            snap.elapsed_ms,
            status,
            doc_hint,
            ocr_tag
        ));
        for el in &snap.elements {
            lines.push(format_element(el));
        }
        Ok(ToolOutput {
            text: cap_lines_to_chars(&lines, MAX_UIA_TEXT_CHARS),
            image_jpeg_b64: None,
        })
    }

    pub fn quick(&self, args: &Value) -> Result<ToolOutput, String> {
        let action = req_nonempty_str(args, "action")?;
        let t0 = Instant::now();
        let toast = match action {
            "play_pause" => {
                input::send_hotkey("media_play_pause")?;
                "Пауза / Играть"
            }
            "next_track" => {
                input::send_hotkey("media_next")?;
                "Следующий трек"
            }
            "prev_track" => {
                input::send_hotkey("media_prev")?;
                "Предыдущий трек"
            }
            "vol_up" => {
                input::send_hotkey("vol_up")?;
                "Громче"
            }
            "vol_down" => {
                input::send_hotkey("vol_down")?;
                "Тише"
            }
            "mute" => {
                input::send_hotkey("vol_mute")?;
                "Без звука"
            }
            "fullscreen" => {
                input::send_hotkey("f11")?;
                "Полный экран"
            }
            "minimize" => {
                minimize_foreground_window()?;
                "Свёрнуто"
            }
            "scroll_down" => {
                input::scroll_mouse(None, None, 0, -4)?;
                "Прокрутка вниз"
            }
            "scroll_up" => {
                input::scroll_mouse(None, None, 0, 4)?;
                "Прокрутка вверх"
            }
            "back" => {
                input::send_hotkey("browser_back")?;
                "Назад"
            }
            other => {
                return Err(format!(
                    "Invalid quick action '{other}' (expected: play_pause, next_track, prev_track, vol_up, vol_down, mute, fullscreen, minimize, scroll_down, scroll_up, back)"
                ));
            }
        };

        self.overlay.set_hud(
            HudState::Acting,
            Some(toast.to_string()),
            QUICK_TOAST_TTL_MS,
        );
        Ok(ToolOutput {
            text: format!(
                "Quick '{action}' done in {}ms",
                t0.elapsed().as_millis()
            ),
            image_jpeg_b64: None,
        })
    }

    pub fn is_act_busy(&self) -> bool {
        self.state.is_act_active() || self.act_lock.try_lock().is_err()
    }

    pub fn try_quick(&self, args: &Value) -> Result<ToolOutput, String> {
        let _guard = match self.act_lock.try_lock() {
            Ok(g) => g,
            Err(TryLockError::WouldBlock) => return Err("busy".to_string()),
            Err(TryLockError::Poisoned(_)) => return Err("Executor act lock poisoned".to_string()),
        };
        self.quick(args)
    }

    pub fn try_act(&self, args: &Value) -> Result<ToolOutput, String> {
        let _guard = match self.act_lock.try_lock() {
            Ok(g) => g,
            Err(TryLockError::WouldBlock) => return Err("busy".to_string()),
            Err(TryLockError::Poisoned(_)) => return Err("Executor act lock poisoned".to_string()),
        };
        self.act_locked(args)
    }

    pub fn act(&self, args: &Value) -> Result<ToolOutput, String> {
        let _guard = self
            .act_lock
            .lock()
            .map_err(|_| "Executor act lock poisoned".to_string())?;
        self.act_locked(args)
    }

    fn act_locked(&self, args: &Value) -> Result<ToolOutput, String> {

        let steps = args
            .get("steps")
            .and_then(|v| v.as_array())
            .filter(|a| !a.is_empty())
            .ok_or_else(|| "act requires a non-empty 'steps' array".to_string())?;

        let visual = opt_bool(args, "visual").unwrap_or(true);
        let summary_label =
            opt_nonempty_str(args, "summary").and_then(|s| normalize_pill_text(s, PILL_SUMMARY_MAX_CHARS));
        let pace_ms = opt_u64(args, "pace_ms")
            .unwrap_or(DEFAULT_PACE_MS)
            .clamp(0, 1000);
        let see_after = opt_str(args, "see_after").unwrap_or("ui_delta");
        if !matches!(see_after, "ui_delta" | "ui" | "both" | "none") {
            return Err(format!(
                "Invalid see_after '{see_after}' (expected: ui_delta, ui, both, none)"
            ));
        }

        let t0 = Instant::now();
        let mut session = ActSessionGuard::new(Arc::clone(&self.state));
        let mut logs: Vec<String> = Vec::with_capacity(steps.len());

        if visual {
            let initial_label = summary_label
                .clone()
                .unwrap_or_else(|| "Выполняю…".to_string());
            self.overlay
                .set_hud(HudState::Acting, Some(initial_label), 0);
        }

        for (idx, step) in steps.iter().enumerate() {
            if self.state.is_aborted() {
                return Ok(self.finish_aborted(&mut logs, t0));
            }
            let step_obj = match step.as_object() {
                Some(_) => step,
                None => {
                    if visual {
                        self.overlay.clear();
                    }
                    return Err(format!(
                        "{}\nStep #{idx} must be an object",
                        logs.join("\n")
                    ));
                }
            };
            let op = match opt_nonempty_str(step_obj, "op") {
                Some(o) => o,
                None => {
                    if visual {
                        self.overlay.clear();
                    }
                    return Err(format!(
                        "{}\nStep #{idx} missing 'op'",
                        logs.join("\n")
                    ));
                }
            };
            let next_op = steps
                .get(idx + 1)
                .and_then(|s| s.as_object())
                .and_then(|_| opt_nonempty_str(&steps[idx + 1], "op"));

            if visual && summary_label.is_none() {
                if let Some(step_label) = step_pill_label(op, step_obj, &self.state) {
                    self.overlay.set_hud(HudState::Acting, Some(step_label), 0);
                }
            }

            let res = self.exec_step(idx, op, step_obj, next_op, visual, &mut session);
            let mut executed_op = op;
            match res {
                Ok(msg) => logs.push(format!("[{idx}] {msg}")),
                Err(e) if is_abort_error(&e) => {
                    return Ok(self.finish_aborted(&mut logs, t0));
                }
                Err(primary_err) => {
                    if let Some(fb) = step_obj.get("fallback") {
                        let fb_op = fb
                            .as_object()
                            .and_then(|_| opt_nonempty_str(fb, "op"));
                        match fb_op {
                            Some(fop) => {
                                if visual && summary_label.is_none() {
                                    if let Some(fb_label) = step_pill_label(fop, fb, &self.state) {
                                        self.overlay.set_hud(HudState::Acting, Some(fb_label), 0);
                                    }
                                }
                                match self.exec_step(idx, fop, fb, next_op, visual, &mut session) {
                                    Ok(fb_msg) => {
                                        executed_op = fop;
                                        logs.push(format!(
                                            "[{idx}] {fb_msg} (fallback after: {primary_err})"
                                        ));
                                    }
                                    Err(e) if is_abort_error(&e) => {
                                        return Ok(self.finish_aborted(&mut logs, t0));
                                    }
                                    Err(fb_err) => {
                                        if visual {
                                            self.overlay.clear();
                                        }
                                        let prefix = if logs.is_empty() {
                                            String::new()
                                        } else {
                                            format!("{}\n", logs.join("\n"))
                                        };
                                        return Err(format!(
                                            "{prefix}[{idx}] {op} failed: {primary_err} | fallback {fop} failed: {fb_err}"
                                        ));
                                    }
                                }
                            }
                            None => {
                                if visual {
                                    self.overlay.clear();
                                }
                                let prefix = if logs.is_empty() {
                                    String::new()
                                } else {
                                    format!("{}\n", logs.join("\n"))
                                };
                                return Err(format!(
                                    "{prefix}[{idx}] {op} failed: {primary_err} | invalid fallback (missing 'op')"
                                ));
                            }
                        }
                    } else {
                        if visual {
                            self.overlay.clear();
                        }
                        let prefix = if logs.is_empty() {
                            String::new()
                        } else {
                            format!("{}\n", logs.join("\n"))
                        };
                        return Err(format!("{prefix}[{idx}] {op} failed: {primary_err}"));
                    }
                }
            }

            let skip_pace = matches!(
                executed_op,
                "focus" | "move" | "hover" | "wait" | "wait_ui" | "wait_window" | "wait_idle"
            );
            if pace_ms > 0 && !skip_pace && idx + 1 < steps.len() {
                if !self.sleep_abortable(pace_ms) {
                    return Ok(self.finish_aborted(&mut logs, t0));
                }
            }
        }

        // Release any open pen/held inputs (and restore only if a gesture was still open)
        // and end act before running see_after.
        drop(session);

        // Keep tucked caption pill for ~1.8s then step down smoothly to calm Observing cloud (15s).
        if visual {
            self.overlay.release_pill();
        }

        let header = format!(
            "Act done: {} step(s) in {}ms\n{}",
            steps.len(),
            t0.elapsed().as_millis(),
            logs.join("\n")
        );

        if see_after != "none" {
            self.state.bump_dirty();
        }
        match see_after {
            "none" => Ok(ToolOutput {
                text: header,
                image_jpeg_b64: None,
            }),
            "ui_delta" => match self.take_and_store_snapshot_ex(0, false) {
                Ok(snap) => {
                    let body = self
                        .state
                        .format_delta(&snap, MAX_UIA_TEXT_CHARS)
                        .unwrap_or_else(|| format_snapshot(&snap, None));
                    Ok(ToolOutput {
                        text: format!("{header}\n{body}"),
                        image_jpeg_b64: None,
                    })
                }
                Err(e) => Ok(ToolOutput {
                    text: format!("{header}\n(see_after ui_delta failed: {e})"),
                    image_jpeg_b64: None,
                }),
            },
            "ui" => match self.take_and_store_snapshot_ex(0, false) {
                Ok(snap) => Ok(ToolOutput {
                    text: format!("{header}\n{}", format_snapshot(&snap, None)),
                    image_jpeg_b64: None,
                }),
                Err(e) => Ok(ToolOutput {
                    text: format!("{header}\n(see_after ui failed: {e})"),
                    image_jpeg_b64: None,
                }),
            },
            "both" => match self.take_and_store_snapshot_ex(0, false) {
                Ok(snap) => {
                    let cap_region = default_capture_region(&snap, None);
                    match capture::capture_jpeg(
                        cap_region,
                        DEFAULT_MAX_WIDTH,
                        DEFAULT_JPEG_QUALITY,
                        Some(&snap.elements),
                        false,
                    ) {
                        Ok(cap) => Ok(ToolOutput {
                            text: format!("{header}\n{}", format_snapshot(&snap, Some(&cap))),
                            image_jpeg_b64: Some(cap.base64_jpeg),
                        }),
                        Err(e) => Ok(ToolOutput {
                            text: format!(
                                "{header}\n{}\n(see_after screen failed: {e})",
                                format_snapshot(&snap, None)
                            ),
                            image_jpeg_b64: None,
                        }),
                    }
                }
                Err(e) => Ok(ToolOutput {
                    text: format!("{header}\n(see_after ui failed: {e})"),
                    image_jpeg_b64: None,
                }),
            },
            _ => unreachable!(),
        }
    }

    pub fn guide(&self, args: &Value) -> Result<ToolOutput, String> {
        if opt_bool(args, "clear").unwrap_or(false) {
            self.overlay.clear();
            return Ok(ToolOutput {
                text: "Overlay cleared".into(),
                image_jpeg_b64: None,
            });
        }

        let items = args
            .get("items")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "guide requires 'items' array or 'clear': true".to_string())?;
        let ttl_ms = opt_u64(args, "ttl_ms").unwrap_or(6000).min(u32::MAX as u64) as u32;

        let mut overlay_items = Vec::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            let kind = opt_nonempty_str(item, "kind")
                .ok_or_else(|| format!("guide item #{idx} missing 'kind'"))?;
            let color = overlay::parse_hex_color(opt_str(item, "color"), DEFAULT_GUIDE_COLOR);
            let label = opt_nonempty_str(item, "label").map(|s| s.to_string());

            match kind {
                "arrow" => {
                    let (x1, y1) = parse_point(item.get("from"), "from")
                        .map_err(|e| format!("guide item #{idx}: {e}"))?;
                    let (x2, y2) = if let Some(to_ref) = opt_u64(item, "to_ref") {
                        let el = self.state.find_ref(to_ref as u32).ok_or_else(|| {
                            format!("guide item #{idx}: ref #{to_ref} not found in snapshot")
                        })?;
                        el.rect.center()
                    } else {
                        parse_point(item.get("to"), "to")
                            .map_err(|e| format!("guide item #{idx}: {e}"))?
                    };
                    overlay_items.push(OverlayItem::Arrow {
                        x1,
                        y1,
                        x2,
                        y2,
                        label,
                        color,
                    });
                }
                "circle" => {
                    let (x, y) = if let Some(r_id) = opt_u64(item, "ref") {
                        let el = self.state.find_ref(r_id as u32).ok_or_else(|| {
                            format!("guide item #{idx}: ref #{r_id} not found in snapshot")
                        })?;
                        el.rect.center()
                    } else {
                        (
                            req_i32(item, "x").map_err(|e| format!("guide item #{idx}: {e}"))?,
                            req_i32(item, "y").map_err(|e| format!("guide item #{idx}: {e}"))?,
                        )
                    };
                    let r = opt_i64(item, "r").unwrap_or(32).clamp(10, 400) as i32;
                    overlay_items.push(OverlayItem::Circle {
                        x,
                        y,
                        r,
                        label,
                        color,
                    });
                }
                "box" => {
                    let (x, y, w, h) = if let Some(r_id) = opt_u64(item, "ref") {
                        let el = self.state.find_ref(r_id as u32).ok_or_else(|| {
                            format!("guide item #{idx}: ref #{r_id} not found in snapshot")
                        })?;
                        (el.rect.x, el.rect.y, el.rect.w, el.rect.h)
                    } else {
                        (
                            req_i32(item, "x").map_err(|e| format!("guide item #{idx}: {e}"))?,
                            req_i32(item, "y").map_err(|e| format!("guide item #{idx}: {e}"))?,
                            req_i32(item, "w").map_err(|e| format!("guide item #{idx}: {e}"))?,
                            req_i32(item, "h").map_err(|e| format!("guide item #{idx}: {e}"))?,
                        )
                    };
                    if w <= 0 || h <= 0 {
                        return Err(format!("guide item #{idx}: box w/h must be > 0"));
                    }
                    overlay_items.push(OverlayItem::Box {
                        x,
                        y,
                        w,
                        h,
                        label,
                        color,
                    });
                }
                "badge" => {
                    let x = req_i32(item, "x").map_err(|e| format!("guide item #{idx}: {e}"))?;
                    let y = req_i32(item, "y").map_err(|e| format!("guide item #{idx}: {e}"))?;
                    let text = req_nonempty_str(item, "text")
                        .map_err(|e| format!("guide item #{idx}: {e}"))?
                        .to_string();
                    overlay_items.push(OverlayItem::Badge { x, y, text, color });
                }
                other => {
                    return Err(format!(
                        "guide item #{idx}: unknown kind '{other}' (expected: arrow, circle, box, badge)"
                    ));
                }
            }
        }

        let count = overlay_items.len();
        let pill_label = opt_nonempty_str(args, "summary")
            .and_then(|s| normalize_pill_text(s, PILL_SUMMARY_MAX_CHARS))
            .unwrap_or_else(|| GUIDING_PILL_TEXT.to_string());
        self.overlay.show_with_state(
            HudState::Guiding,
            overlay_items,
            Some(pill_label),
            ttl_ms,
        );
        let ttl_desc = if ttl_ms == 0 {
            "persistent".to_string()
        } else {
            format!("ttl={ttl_ms}ms")
        };
        Ok(ToolOutput {
            text: format!("Overlay showing {count} item(s) ({ttl_desc})"),
            image_jpeg_b64: None,
        })
    }

    pub fn clipboard(&self, args: &Value) -> Result<ToolOutput, String> {
        let action = req_nonempty_str(args, "action")?;
        match action {
            "get" => {
                let text = input::get_clipboard()?;
                Ok(ToolOutput {
                    text,
                    image_jpeg_b64: None,
                })
            }
            "set" => {
                let text = args
                    .get("text")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "clipboard set requires 'text' string".to_string())?;
                input::set_clipboard(text)?;
                Ok(ToolOutput {
                    text: format!("Clipboard updated ({} chars)", text.chars().count()),
                    image_jpeg_b64: None,
                })
            }
            other => Err(format!(
                "Invalid clipboard action '{other}' (expected: get, set)"
            )),
        }
    }

    fn take_and_store_snapshot(&self, hwnd: isize) -> Result<UiSnapshot, String> {
        self.take_and_store_snapshot_ex(hwnd, true)
    }

    fn take_and_store_snapshot_ex(
        &self,
        hwnd: isize,
        allow_hot: bool,
    ) -> Result<UiSnapshot, String> {
        let mut snap = self.uia.snapshot_fast(
            hwnd,
            DEFAULT_MAX_ELEMENTS,
            DEFAULT_UIA_BUDGET_MS,
            self.state.next_gen(),
            allow_hot,
        )?;
        if allow_hot
            && snap.is_opaque_uia
            && snap.elements.is_empty()
            && snap.window_rect.is_valid()
        {
            if let Ok(matches) = ocr::ocr_rect(&snap.window_rect) {
                if !matches.is_empty() {
                    let hit_hwnd = effective_hwnd(snap.window_hwnd);
                    snap.elements = ocr_matches_to_elements(matches, hit_hwnd, 35);
                }
            }
        }
        self.state.assign_stable_ids(&mut snap);
        self.state.store_snapshot(snap.clone());
        Ok(snap)
    }

    fn exec_step(
        &self,
        _idx: usize,
        op: &str,
        step: &Value,
        next_op: Option<&str>,
        visual: bool,
        session: &mut ActSessionGuard,
    ) -> Result<String, String> {
        let next_keeps_pen = op_keeps_pen_chain(next_op);
        match op {
            "focus" => {
                let q = req_nonempty_str(step, "window")?;
                let win = uia::find_window_by_query(q)
                    .ok_or_else(|| format!("Window not found matching '{q}'"))?;
                focus_verified(win.hwnd, &win.title, &win.exe)
            }
            "open" => {
                let target = req_nonempty_str(step, "target")?;
                input::open_target(target)?;
                if !self.sleep_abortable(80) {
                    return Err(self.abort_err());
                }
                Ok(format!("open '{target}'"))
            }
            "launch_or_focus" => {
                let window_q = req_nonempty_str(step, "window")?;
                let target = opt_nonempty_str(step, "target");
                let timeout_ms = opt_u64(step, "timeout_ms").unwrap_or(4000).clamp(100, 30000);
                let needs_uri_nav = target.is_some_and(is_uri_target);
                let t0 = Instant::now();

                if !needs_uri_nav {
                    if let Some(win) = uia::find_window_by_query(window_q) {
                        focus_verified(win.hwnd, &win.title, &win.exe)?;
                        return Ok(format!(
                            "launch_or_focus focused '{}' ({}) in {}ms",
                            win.title,
                            win.exe,
                            t0.elapsed().as_millis()
                        ));
                    }
                }

                let launch_target = target.ok_or_else(|| {
                    format!("Window '{window_q}' not found and no 'target' provided")
                })?;
                input::open_target(launch_target)?;

                let deadline = t0 + Duration::from_millis(timeout_ms);
                loop {
                    if self.state.is_aborted() {
                        return Err(self.abort_err());
                    }
                    if let Some(win) = uia::find_window_by_query(window_q) {
                        if win.rect.is_valid() && !win.is_minimized {
                            input::check_uipi_and_desktop(win.hwnd).map_err(preflight_error)?;
                            match input::focus_window(win.hwnd)? {
                                true => {
                                    return Ok(format!(
                                        "launch_or_focus ready '{}' ({}) in {}ms",
                                        win.title,
                                        win.exe,
                                        t0.elapsed().as_millis()
                                    ));
                                }
                                false => {
                                    if Instant::now() >= deadline {
                                        return Err(format!(
                                            "[focus_failed] launched '{}' ({}) but foreground did not switch within {timeout_ms}ms",
                                            win.title, win.exe
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "Timed out after {timeout_ms}ms launching '{window_q}'"
                        ));
                    }
                    if !self.sleep_abortable(20) {
                        return Err(self.abort_err());
                    }
                }
            }
            "wait_window" => {
                let window_q = req_nonempty_str(step, "window")?;
                let timeout_ms = opt_u64(step, "timeout_ms").unwrap_or(3000).clamp(100, 30000);
                let t0 = Instant::now();
                let deadline = t0 + Duration::from_millis(timeout_ms);
                loop {
                    if self.state.is_aborted() {
                        return Err(self.abort_err());
                    }
                    if let Some(win) = uia::find_window_by_query(window_q) {
                        if win.rect.is_valid() && !win.is_minimized {
                            return Ok(format!(
                                "wait_window matched '{}' ({}) in {}ms",
                                win.title,
                                win.exe,
                                t0.elapsed().as_millis()
                            ));
                        }
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "Timed out after {timeout_ms}ms waiting for window '{window_q}'"
                        ));
                    }
                    if !self.sleep_abortable(20) {
                        return Err(self.abort_err());
                    }
                }
            }
            "wait_idle" => {
                let quiet_ms = opt_u64(step, "quiet_ms").unwrap_or(80).clamp(10, 2000);
                let timeout_ms = opt_u64(step, "timeout_ms").unwrap_or(1200).clamp(50, 10000);
                let win_hwnd = effective_hwnd(resolve_window_hwnd(opt_nonempty_str(step, "window"))?);
                let win_rect = capture_win_rect(win_hwnd);
                let elapsed = verify::wait_visual_settle(&win_rect, &self.state, quiet_ms, timeout_ms);
                if self.state.is_aborted() {
                    return Err(self.abort_err());
                }
                let epoch = self.state.current_dirty_epoch();
                if elapsed >= timeout_ms as u128 {
                    Ok(format!(
                        "wait_idle timeout {timeout_ms}ms (epoch={epoch})"
                    ))
                } else {
                    Ok(format!(
                        "wait_idle settled in {elapsed}ms (quiet={quiet_ms}ms, epoch={epoch})"
                    ))
                }
            }
            "click" => {
                let t = self.resolve_target(step)?;
                let button = opt_str(step, "button").unwrap_or("left");
                let btn = input::MouseBtn::parse(button)?;
                let count = opt_u64(step, "count").unwrap_or(1).clamp(1, 3) as u32;
                let mods = parse_step_modifiers(step)?;
                let bg = opt_bool(step, "bg").unwrap_or(false);
                if bg {
                    validate_bg_click(btn, button, count, &mods)?;
                }
                let verify_hwnd = effective_hwnd(if t.hwnd != 0 {
                    t.hwnd
                } else {
                    hwnd_at_point(t.x, t.y)
                });

                if bg {
                    input::check_uipi_and_desktop(verify_hwnd).map_err(preflight_error)?;
                } else {
                    check_click_guards(t.x, t.y, t.hwnd)?;
                }

                let (orig, use_pen_click) = if bg {
                    (POINT { x: 0, y: 0 }, false)
                } else {
                    let in_chain = session.has_open_gesture();
                    let orig = session.step_orig(in_chain);
                    let use_pen = session.pen_hover_active
                        && count == 1
                        && matches!(btn, input::MouseBtn::Left | input::MouseBtn::Right);
                    (orig, use_pen)
                };
                let vctx = self.begin_verify(verify_hwnd, Some((t.x, t.y)), None, false);
                if visual {
                    self.overlay.cursor_move(t.x, t.y, true, None);
                }
                let mod_note = if mods.is_empty() { "" } else { " +mods" };
                let action_desc = if bg {
                    let how = self.uia.bg_click(t.x, t.y)?;
                    format!("bg_click ({},{}) via {how}", t.x, t.y)
                } else if use_pen_click {
                    input::pen_click(t.x, t.y, btn, &mods)?;
                    format!("click {button}x{count}{mod_note} ({},{}) [pen]", t.x, t.y)
                } else {
                    if session.pen_hover_active {
                        let _ = input::pen_leave_and_restore(orig, false);
                        session.pen_hover_active = false;
                    }
                    input::atomic_click_at(t.x, t.y, btn, count, &mods, orig)?;
                    format!("click {button}x{count}{mod_note} ({},{})", t.x, t.y)
                };
                let (mut receipt, status) = self.finish_verify_raw(vctx, VERIFY_SETTLE_MS);
                if !bg
                    && !use_pen_click
                    && !self.state.is_aborted()
                    && count == 1
                    && mods.is_empty()
                    && matches!(btn, input::MouseBtn::Left | input::MouseBtn::Right)
                    && status == "no_effect"
                {
                    let retry_in_chain = session.has_open_gesture();
                    let retry_orig = session.step_orig(retry_in_chain);
                    let vctx_retry = self.begin_verify(verify_hwnd, Some((t.x, t.y)), None, false);
                    match input::pen_click(t.x, t.y, btn, &[]) {
                        Ok(()) => {
                            let (retry_receipt, _) =
                                self.finish_verify_raw(vctx_retry, VERIFY_SETTLE_MS);
                            if !next_keeps_pen {
                                let _ = input::pen_leave_and_restore(
                                    retry_orig,
                                    session.should_restore_cursor(),
                                );
                                session.pen_hover_active = false;
                            } else {
                                session.pen_hover_active = true;
                            }
                            receipt = format!("{retry_receipt} [pen_retry]");
                        }
                        Err(e) => {
                            receipt = format!("{receipt} [pen_retry_err: {e}]");
                        }
                    }
                } else if use_pen_click && !next_keeps_pen {
                    let _ = input::pen_leave_and_restore(orig, session.should_restore_cursor());
                    session.pen_hover_active = false;
                }
                let mut tags = String::new();
                if t.used_ocr {
                    tags.push_str(" [ocr]");
                }
                if let Some(ref note) = t.stale_note {
                    tags.push(' ');
                    tags.push_str(note);
                }
                Ok(format!("{action_desc}{tags} {receipt}"))
            }
            "click_text" => {
                let text = req_nonempty_str(step, "text")?;
                let button = opt_str(step, "button").unwrap_or("left");
                let btn = input::MouseBtn::parse(button)?;
                let count = opt_u64(step, "count").unwrap_or(1).clamp(1, 3) as u32;
                let mods = parse_step_modifiers(step)?;
                let bg = opt_bool(step, "bg").unwrap_or(false);
                if bg {
                    validate_bg_click(btn, button, count, &mods)?;
                }
                let occ = opt_u64(step, "occurrence").unwrap_or(1).max(1) as usize;
                let explicit_win = opt_nonempty_str(step, "window");
                let hwnd = effective_hwnd(resolve_window_hwnd(explicit_win)?);
                if hwnd == 0 {
                    return Err("No target window for click_text".into());
                }
                input::check_uipi_and_desktop(hwnd).map_err(preflight_error)?;
                if !bg && explicit_win.is_some() && hwnd != unsafe { GetForegroundWindow().0 as isize } {
                    let _ = input::focus_window(hwnd);
                    input::precise_sleep_ms(12);
                }

                let win_rect = capture_win_rect(hwnd);
                let t_ocr = Instant::now();
                let matches = ocr::find_text_ocr(&win_rect, text)?;
                let ocr_ms = t_ocr.elapsed().as_millis();
                if matches.is_empty() {
                    return Err(format!("[ocr_miss] text '{text}' not found ({ocr_ms}ms)"));
                }
                if occ > matches.len() {
                    return Err(format!(
                        "[ocr_miss] occurrence {occ} out of range (found {} match(es) for '{text}')",
                        matches.len()
                    ));
                }
                let m = &matches[occ - 1];
                let (x, y) = m.rect.center();
                if !bg {
                    check_click_guards(x, y, hwnd)?;
                }

                let (orig, use_pen_click) = if bg {
                    (POINT { x: 0, y: 0 }, false)
                } else {
                    let in_chain = session.has_open_gesture();
                    let orig = session.step_orig(in_chain);
                    let use_pen = session.pen_hover_active
                        && count == 1
                        && matches!(btn, input::MouseBtn::Left | input::MouseBtn::Right);
                    (orig, use_pen)
                };
                let vctx = self.begin_verify(hwnd, Some((x, y)), None, false);
                if visual {
                    self.overlay.cursor_move(x, y, true, None);
                }
                let mod_note = if mods.is_empty() { "" } else { " +mods" };
                let action_desc = if bg {
                    let how = self.uia.bg_click(x, y)?;
                    format!(
                        "bg_click_text '{}' ({x},{y}) via {how} ocr={ocr_ms}ms",
                        short_label(&m.text, "text")
                    )
                } else if use_pen_click {
                    input::pen_click(x, y, btn, &mods)?;
                    format!(
                        "click_text '{}' {button}x{count}{mod_note} ({x},{y}) [pen] ocr={ocr_ms}ms",
                        short_label(&m.text, "text")
                    )
                } else {
                    if session.pen_hover_active {
                        let _ = input::pen_leave_and_restore(orig, false);
                        session.pen_hover_active = false;
                    }
                    input::atomic_click_at(x, y, btn, count, &mods, orig)?;
                    format!(
                        "click_text '{}' {button}x{count}{mod_note} ({x},{y}) ocr={ocr_ms}ms",
                        short_label(&m.text, "text")
                    )
                };
                let (mut receipt, status) = self.finish_verify_raw(vctx, VERIFY_SETTLE_MS);
                if !bg
                    && !use_pen_click
                    && !self.state.is_aborted()
                    && count == 1
                    && mods.is_empty()
                    && matches!(btn, input::MouseBtn::Left | input::MouseBtn::Right)
                    && status == "no_effect"
                {
                    let retry_in_chain = session.has_open_gesture();
                    let retry_orig = session.step_orig(retry_in_chain);
                    let vctx_retry = self.begin_verify(hwnd, Some((x, y)), None, false);
                    match input::pen_click(x, y, btn, &[]) {
                        Ok(()) => {
                            let (retry_receipt, _) =
                                self.finish_verify_raw(vctx_retry, VERIFY_SETTLE_MS);
                            if !next_keeps_pen {
                                let _ = input::pen_leave_and_restore(
                                    retry_orig,
                                    session.should_restore_cursor(),
                                );
                                session.pen_hover_active = false;
                            } else {
                                session.pen_hover_active = true;
                            }
                            receipt = format!("{retry_receipt} [pen_retry]");
                        }
                        Err(e) => {
                            receipt = format!("{receipt} [pen_retry_err: {e}]");
                        }
                    }
                } else if use_pen_click && !next_keeps_pen {
                    let _ = input::pen_leave_and_restore(orig, session.should_restore_cursor());
                    session.pen_hover_active = false;
                }
                Ok(format!("{action_desc} {receipt}"))
            }
            "hover" | "move" => {
                let is_hover = op == "hover";
                let t = self.resolve_target(step)?;
                let default_dwell = if is_hover { 150 } else { 0 };
                let dwell_ms = opt_u64(step, "dwell_ms")
                    .unwrap_or(default_dwell)
                    .clamp(0, 5000);
                let verify_hwnd = effective_hwnd(if t.hwnd != 0 {
                    t.hwnd
                } else {
                    hwnd_at_point(t.x, t.y)
                });
                input::check_uipi_and_desktop(verify_hwnd).map_err(preflight_error)?;
                let vctx = if is_hover {
                    Some(self.begin_verify(verify_hwnd, Some((t.x, t.y)), None, false))
                } else {
                    None
                };
                if visual {
                    self.overlay.cursor_move(t.x, t.y, false, None);
                }
                let any_held = input::pen_in_contact() || input::has_held_mouse_buttons();
                let in_chain = session.has_open_gesture();
                let orig = session.step_orig(in_chain);
                if !is_hover && input::has_held_mouse_buttons() {
                    input::send_input_move_abs(t.x, t.y)?;
                    return Ok(format!("move ({},{}) [held]", t.x, t.y));
                }
                // Keep pen in-range through finish_verify on hover or while any contact/button is held.
                let hold_for_verify = is_hover || next_keeps_pen || any_held;
                session.pen_hover_active = hold_for_verify || input::pen_in_contact();
                input::pen_hover_abortable(t.x, t.y, dwell_ms, hold_for_verify, &self.state)?;
                let still_held = input::pen_in_contact() || input::has_held_mouse_buttons();
                session.pen_hover_active = next_keeps_pen || input::pen_in_contact();
                if let Some(ctx) = vctx {
                    let (receipt, _) = self.finish_verify_raw(ctx, VERIFY_SETTLE_MS);
                    if !next_keeps_pen && !still_held {
                        let _ = input::pen_leave_and_restore(
                            orig,
                            session.should_restore_cursor(),
                        );
                        session.pen_hover_active = false;
                    }
                    Ok(format!("hover ({},{}) dwell={dwell_ms}ms {receipt}", t.x, t.y))
                } else {
                    if !next_keeps_pen && !still_held {
                        let _ = input::pen_leave_and_restore(
                            orig,
                            session.should_restore_cursor(),
                        );
                        session.pen_hover_active = false;
                    }
                    Ok(format!("move ({},{})", t.x, t.y))
                }
            }
            "mouse_down" => {
                let button = opt_str(step, "button").unwrap_or("left");
                let btn = input::MouseBtn::parse(button)?;
                let mods = parse_step_modifiers(step)?;
                let has_target = step.get("ref").is_some()
                    || step.get("name").is_some()
                    || (step.get("x").is_some() && step.get("y").is_some());
                let (px, py) = if has_target {
                    let t = self.resolve_target(step)?;
                    check_click_guards(t.x, t.y, t.hwnd)?;
                    if visual {
                        self.overlay.cursor_move(t.x, t.y, false, None);
                    }
                    (Some(t.x), Some(t.y))
                } else {
                    input::check_uipi_and_desktop(effective_hwnd(0)).map_err(preflight_error)?;
                    (None, None)
                };
                let in_chain = session.has_open_gesture();
                let _ = session.step_orig(in_chain);
                input::mouse_down(px, py, btn, &mods)?;
                if matches!(btn, input::MouseBtn::Left | input::MouseBtn::Right) {
                    session.pen_hover_active = true;
                } else {
                    session.mouse_hold_active = true;
                }
                match (px, py) {
                    (Some(x), Some(y)) => Ok(format!("mouse_down {button} ({x},{y})")),
                    _ => Ok(format!("mouse_down {button}")),
                }
            }
            "mouse_up" => {
                let button = opt_str(step, "button").unwrap_or("left");
                let btn = input::MouseBtn::parse(button)?;
                let mods = parse_step_modifiers(step)?;
                let has_target = step.get("ref").is_some()
                    || step.get("name").is_some()
                    || (step.get("x").is_some() && step.get("y").is_some());
                let (px, py) = if has_target {
                    let t = self.resolve_target(step)?;
                    let vh = effective_hwnd(if t.hwnd != 0 {
                        t.hwnd
                    } else {
                        hwnd_at_point(t.x, t.y)
                    });
                    input::check_uipi_and_desktop(vh).map_err(preflight_error)?;
                    (Some(t.x), Some(t.y))
                } else {
                    input::check_uipi_and_desktop(effective_hwnd(0)).map_err(preflight_error)?;
                    (None, None)
                };
                let in_chain = session.has_open_gesture();
                let orig = session.step_orig(in_chain);
                input::mouse_up(px, py, btn, &mods)?;
                if !input::has_held_mouse_buttons() {
                    session.mouse_hold_active = false;
                }
                if !next_keeps_pen && !input::pen_in_contact() && !input::has_held_mouse_buttons() {
                    let _ = input::pen_leave_and_restore(orig, session.should_restore_cursor());
                    session.pen_hover_active = false;
                    session.mouse_hold_active = false;
                }
                match (px, py) {
                    (Some(x), Some(y)) => Ok(format!("mouse_up {button} ({x},{y})")),
                    _ => Ok(format!("mouse_up {button}")),
                }
            }
            "drag" => {
                let win_override = opt_nonempty_str(step, "window");
                let expected_hwnd = match win_override {
                    Some(q) => resolve_window_hwnd(Some(q))?,
                    None => 0,
                };
                let target_hwnd_opt = if expected_hwnd != 0 {
                    Some(expected_hwnd)
                } else {
                    None
                };
                let (x1, y1, h1) = if let Some(fr) = opt_u64(step, "from_ref") {
                    let rt = self.resolve_ref_id(fr, target_hwnd_opt)?;
                    (rt.x, rt.y, rt.hwnd)
                } else {
                    let (x, y) = parse_point(step.get("from"), "from")?;
                    (x, y, expected_hwnd)
                };
                let (x2, y2) = if let Some(tr) = opt_u64(step, "to_ref") {
                    let rt = self.resolve_ref_id(tr, target_hwnd_opt)?;
                    (rt.x, rt.y)
                } else {
                    parse_point(step.get("to"), "to")?
                };
                let button = opt_str(step, "button").unwrap_or("left");
                let btn = input::MouseBtn::parse(button)?;
                let mods = parse_step_modifiers(step)?;
                let duration_ms = opt_u64(step, "duration_ms").unwrap_or(160).clamp(40, 5000);
                let target_hwnd = effective_hwnd(if h1 != 0 {
                    h1
                } else if expected_hwnd != 0 {
                    expected_hwnd
                } else {
                    hwnd_at_point(x1, y1)
                });
                check_click_guards(x1, y1, h1)?;

                let in_chain = session.has_open_gesture();
                let orig = session.step_orig(in_chain);
                if session.pen_hover_active
                    && !matches!(btn, input::MouseBtn::Left | input::MouseBtn::Right)
                {
                    let _ = input::pen_leave_and_restore(orig, false);
                }
                session.pen_hover_active = false;

                let vctx = self.begin_verify(target_hwnd, Some((x1, y1)), None, false);
                if visual {
                    self.overlay.cursor_drag(x1, y1, x2, y2);
                }
                input::drag_mouse_ex(
                    x1,
                    y1,
                    x2,
                    y2,
                    btn,
                    &mods,
                    duration_ms,
                    orig,
                    &self.state,
                )?;
                let receipt = self.finish_verify(vctx, VERIFY_SETTLE_MS);
                let mod_note = if mods.is_empty() { "" } else { " +mods" };
                Ok(format!(
                    "drag {button}{mod_note} ({x1},{y1})->({x2},{y2}) {duration_ms}ms {receipt}"
                ))
            }
            "type" => {
                let text = step
                    .get("text")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "type requires 'text' string".to_string())?;
                let clear = opt_bool(step, "clear").unwrap_or(false);
                let enter = opt_bool(step, "enter").unwrap_or(false);
                let bg = opt_bool(step, "bg").unwrap_or(false);
                let has_target = step.get("ref").is_some()
                    || step.get("name").is_some()
                    || (step.get("x").is_some() && step.get("y").is_some());

                let (verify_hwnd, ctrl_pt, target_tags) = if has_target {
                    let t = self.resolve_target(step)?;
                    let vh = effective_hwnd(if t.hwnd != 0 {
                        t.hwnd
                    } else {
                        hwnd_at_point(t.x, t.y)
                    });
                    if bg {
                        input::check_uipi_and_desktop(vh).map_err(preflight_error)?;
                    } else {
                        check_click_guards(t.x, t.y, t.hwnd)?;
                    }
                    let mut tags = String::new();
                    if t.used_ocr {
                        tags.push_str(" [ocr]");
                    }
                    if let Some(ref note) = t.stale_note {
                        tags.push(' ');
                        tags.push_str(note);
                    }
                    (vh, Some((t.x, t.y)), tags)
                } else if bg {
                    return Err("type with bg=true requires a target (ref, name, or x/y)".into());
                } else {
                    let fg = effective_hwnd(0);
                    input::check_uipi_and_desktop(fg).map_err(preflight_error)?;
                    (fg, None, String::new())
                };

                let vctx = self.begin_verify(verify_hwnd, ctrl_pt, Some(text), clear);
                if let Some((x, y)) = ctrl_pt {
                    if visual {
                        self.overlay.cursor_move(x, y, true, None);
                    }
                    if bg {
                        let how = self.uia.bg_set_value(x, y, text.to_string())?;
                        if enter {
                            input::send_hotkey("enter")?;
                        }
                        let receipt = self.finish_verify(vctx, VERIFY_SETTLE_MS);
                        return Ok(format!(
                            "bg_type {} chars at ({x},{y}) via {how}{}{target_tags} {receipt}",
                            text.chars().count(),
                            if enter { " +enter" } else { "" }
                        ));
                    }
                    let in_chain = session.has_open_gesture();
                    let orig = session.step_orig(in_chain);
                    if session.pen_hover_active {
                        let _ = input::pen_leave_and_restore(orig, false);
                        session.pen_hover_active = false;
                    }
                    input::atomic_click_at(x, y, input::MouseBtn::Left, 1, &[], orig)?;
                    if !self.sleep_abortable(10) {
                        return Err(self.abort_err());
                    }
                }

                if clear {
                    input::send_hotkey("ctrl+a")?;
                    if !self.sleep_abortable(4) {
                        return Err(self.abort_err());
                    }
                    input::send_hotkey("backspace")?;
                    if !self.sleep_abortable(4) {
                        return Err(self.abort_err());
                    }
                }
                input::type_text(text, &self.state)?;
                if enter {
                    if !self.sleep_abortable(6) {
                        return Err(self.abort_err());
                    }
                    input::send_hotkey("enter")?;
                }
                let receipt = self.finish_verify(vctx, VERIFY_SETTLE_MS);
                Ok(format!(
                    "type {} chars{}{}{target_tags} {receipt}",
                    text.chars().count(),
                    if clear { " (cleared)" } else { "" },
                    if enter { " +enter" } else { "" }
                ))
            }
            "key" => {
                let keys = req_nonempty_str(step, "keys")?;
                let hold_ms = opt_u64(step, "hold_ms").unwrap_or(0).clamp(0, 5000);
                let repeat = opt_u64(step, "repeat").unwrap_or(1).clamp(1, 50) as u32;
                let fg = effective_hwnd(0);
                input::check_uipi_and_desktop(fg).map_err(preflight_error)?;
                let vctx = self.begin_verify(fg, None, None, false);
                input::send_hotkey_ex(keys, hold_ms, repeat, &self.state)?;
                let receipt = self.finish_verify(vctx, VERIFY_SETTLE_MS);
                if hold_ms == 0 && repeat == 1 {
                    Ok(format!("key '{keys}' {receipt}"))
                } else {
                    Ok(format!("key '{keys}' hold={hold_ms}ms repeat={repeat} {receipt}"))
                }
            }
            "key_down" => {
                let keys = req_nonempty_str(step, "keys")?;
                let fg = effective_hwnd(0);
                input::check_uipi_and_desktop(fg).map_err(preflight_error)?;
                input::key_down(keys)?;
                Ok(format!("key_down '{keys}'"))
            }
            "key_up" => {
                let keys = req_nonempty_str(step, "keys")?;
                let fg = effective_hwnd(0);
                input::check_uipi_and_desktop(fg).map_err(preflight_error)?;
                input::key_up(keys)?;
                Ok(format!("key_up '{keys}'"))
            }
            "scroll" => {
                let dx = opt_i64(step, "dx").unwrap_or(0) as i32;
                let dy = opt_i64(step, "dy").unwrap_or(0) as i32;
                let pixel_dx = opt_i64(step, "pixel_dx").unwrap_or(0) as i32;
                let pixel_dy = opt_i64(step, "pixel_dy").unwrap_or(0) as i32;
                if dx == 0 && dy == 0 && pixel_dx == 0 && pixel_dy == 0 {
                    return Err(
                        "scroll requires non-zero 'dx', 'dy', 'pixel_dx', or 'pixel_dy'".into(),
                    );
                }
                let mods = parse_step_modifiers(step)?;
                let bg = opt_bool(step, "bg").unwrap_or(false);
                if bg && !mods.is_empty() {
                    return Err("bg=true scroll does not support modifiers".into());
                }
                if bg && dx == 0 && dy == 0 {
                    return Err("bg=true scroll requires non-zero 'dx' or 'dy'".into());
                }
                let has_target = step.get("ref").is_some()
                    || step.get("name").is_some()
                    || (step.get("x").is_some() && step.get("y").is_some());
                let (px, py, scroll_hwnd) = if has_target {
                    let t = self.resolve_target(step)?;
                    if visual {
                        self.overlay.cursor_move(t.x, t.y, false, None);
                    }
                    let h = effective_hwnd(if t.hwnd != 0 {
                        t.hwnd
                    } else {
                        hwnd_at_point(t.x, t.y)
                    });
                    (Some(t.x), Some(t.y), h)
                } else {
                    (None, None, effective_hwnd(0))
                };
                input::check_uipi_and_desktop(scroll_hwnd).map_err(preflight_error)?;
                let vctx = self.begin_verify(scroll_hwnd, px.zip(py), None, false);
                if bg {
                    let (bx, by) = match (px, py) {
                        (Some(x), Some(y)) => (x, y),
                        _ => {
                            let r = capture_win_rect(scroll_hwnd);
                            if !r.is_valid() {
                                return Err(
                                    "bg=true scroll requires a target (ref, name, or x/y)".into(),
                                );
                            }
                            r.center()
                        }
                    };
                    let how = self.uia.bg_scroll(bx, by, dx, dy)?;
                    let receipt = self.finish_verify(vctx, VERIFY_SETTLE_MS);
                    Ok(format!("bg_scroll dx={dx} dy={dy} ({bx},{by}) via {how} {receipt}"))
                } else {
                    let in_chain = session.has_open_gesture();
                    let orig = session.step_orig(in_chain);
                    if session.pen_hover_active {
                        let _ = input::pen_leave_and_restore(orig, false);
                        session.pen_hover_active = false;
                    }
                    input::atomic_scroll_at(px, py, dx, dy, pixel_dx, pixel_dy, &mods, orig)?;
                    let receipt = self.finish_verify(vctx, VERIFY_SETTLE_MS);
                    let px_note = if pixel_dx != 0 || pixel_dy != 0 {
                        format!(" px=({pixel_dx},{pixel_dy})")
                    } else {
                        String::new()
                    };
                    let mod_note = if mods.is_empty() { "" } else { " +mods" };
                    Ok(format!("scroll dx={dx} dy={dy}{px_note}{mod_note} {receipt}"))
                }
            }
            "wait" => {
                let ms = opt_u64(step, "ms").unwrap_or(0).clamp(0, 10000);
                if !self.sleep_abortable(ms) {
                    return Err(self.abort_err());
                }
                Ok(format!("wait {ms}ms"))
            }
            "wait_ui" => {
                let name = req_nonempty_str(step, "name")?;
                let role_filter = opt_nonempty_str(step, "role");
                let window_q = opt_nonempty_str(step, "window");
                let timeout_ms = opt_u64(step, "timeout_ms").unwrap_or(3000).clamp(100, 30000);
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);

                loop {
                    if self.state.is_aborted() {
                        return Err(self.abort_err());
                    }
                    let hwnd = match window_q {
                        Some(q) => uia::find_window_by_query(q).map(|w| w.hwnd),
                        None => Some(0),
                    };
                    if let Some(h) = hwnd {
                        if let Ok(mut snap) = self.uia.find_elements(
                            h,
                            name,
                            role_filter,
                            DEFAULT_UIA_BUDGET_MS,
                            self.state.next_gen(),
                        ) {
                            if !snap.elements.is_empty() {
                                self.state.assign_stable_ids(&mut snap);
                                self.state.store_filtered_snapshot(snap.clone());
                                let el = &snap.elements[0];
                                return Ok(format!(
                                    "wait_ui matched #{} [{}] \"{}\"",
                                    el.id, el.role, el.name
                                ));
                            }
                        }
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "Timed out after {timeout_ms}ms waiting for UI element '{name}'"
                        ));
                    }
                    if !self.sleep_abortable(40) {
                        return Err(self.abort_err());
                    }
                }
            }
            other => Err(format!("Unknown act op '{other}'")),
        }
    }

    fn begin_verify(
        &self,
        target_hwnd: isize,
        click_pt: Option<(i32, i32)>,
        expected_text: Option<&str>,
        is_clear: bool,
    ) -> VerificationCtx {
        let win_rect = capture_win_rect(target_hwnd);
        let fg = unsafe { GetForegroundWindow().0 as isize };
        let popup_hwnd = if fg != 0 { fg } else { target_hwnd };
        let popups = count_popups_for_hwnd(popup_hwnd);
        let audio_peak = verify::query_system_audio_peak();
        let probe = verify::PreActionProbe::capture_before(click_pt, &win_rect, fg, popups, audio_peak);
        let pre_ctrl = click_pt.and_then(|(x, y)| self.uia.read_control_state(x, y));
        VerificationCtx {
            probe,
            pre_ctrl,
            target_hwnd,
            ctrl_pt: click_pt,
            expected_text: expected_text.map(|s| s.to_string()),
            is_clear,
        }
    }

    fn finish_verify(&self, ctx: VerificationCtx, settle_ms: u64) -> String {
        self.finish_verify_raw(ctx, settle_ms).0
    }

    fn finish_verify_raw(&self, ctx: VerificationCtx, settle_ms: u64) -> (String, &'static str) {
        let _ = verify::wait_visual_settle(&ctx.probe.win_rect, &self.state, 16, settle_ms);
        let fg = unsafe { GetForegroundWindow().0 as isize };
        let post_hwnd = if fg != 0 { fg } else { ctx.target_hwnd };
        let win_rect = if fg != 0 && fg != ctx.probe.fg_hwnd {
            capture_win_rect(fg)
        } else {
            capture_win_rect(ctx.target_hwnd)
        };
        let popups = count_popups_for_hwnd(post_hwnd);
        let audio_peak = verify::query_system_audio_peak();
        let post_ctrl = ctx.ctrl_pt.and_then(|(x, y)| self.uia.read_control_state(x, y));
        let (readback_changed, rb_note) = compare_readback(
            ctx.pre_ctrl.as_ref(),
            post_ctrl.as_ref(),
            ctx.expected_text.as_deref(),
            ctx.is_clear,
        );
        let v = verify::verify_after(
            &ctx.probe,
            fg,
            &win_rect,
            popups,
            audio_peak,
            readback_changed,
        );
        (format_verify_receipt(&v, rb_note.as_deref()), v.status)
    }

    fn resolve_ref_id(
        &self,
        ref_id: u64,
        target_hwnd: Option<isize>,
    ) -> Result<ResolvedTarget, String> {
        let el = self
            .state
            .find_ref(ref_id as u32)
            .ok_or_else(|| format!("ref #{ref_id} not found in last snapshot (run see/find)"))?;
        if let Some(th) = target_hwnd {
            if el.hwnd != th {
                return Err(format!(
                    "ref #{ref_id} belongs to a different window than requested"
                ));
            }
        }
        let (ox, oy) = el.rect.center();
        let (cx, cy, stale_note) = if el.role.starts_with("Ocr") {
            (ox, oy, None)
        } else {
            match self.uia.live_rect_for_ref(el.id) {
                uia::LiveRect::Fresh(live) => {
                    let (lx, ly) = live.center();
                    let dx = (lx - ox).abs();
                    let dy = (ly - oy).abs();
                    let note = if dx > 2 || dy > 2 {
                        Some(format!("[ref_shifted {dx},{dy}px]"))
                    } else {
                        None
                    };
                    (lx, ly, note)
                }
                uia::LiveRect::Stale => {
                    return Err(format!("[stale_ref] ref #{} is gone or offscreen", el.id));
                }
                uia::LiveRect::Untracked => (ox, oy, Some("[ref_untracked]".to_string())),
            }
        };
        Ok(ResolvedTarget {
            x: cx,
            y: cy,
            hwnd: el.hwnd,
            stale_note,
            used_ocr: el.role.starts_with("Ocr"),
        })
    }

    fn resolve_target(&self, step: &Value) -> Result<ResolvedTarget, String> {
        let win_override = opt_nonempty_str(step, "window");
        let target_hwnd = match win_override {
            Some(q) => Some(resolve_window_hwnd(Some(q))?),
            None => None,
        };
        if let Some(ref_id) = opt_u64(step, "ref") {
            return self.resolve_ref_id(ref_id, target_hwnd);
        }
        if let Some(name) = opt_nonempty_str(step, "name") {
            let role_filter = opt_nonempty_str(step, "role");
            let cached = self.state.last_snapshot.lock().ok().and_then(|g| {
                g.as_ref().and_then(|s| {
                    if s.captured_at.elapsed() > Duration::from_secs(15) {
                        return None;
                    }
                    if let Some(th) = target_hwnd {
                        if s.window_hwnd != th {
                            return None;
                        }
                    }
                    filter_elements(&s.elements, name, role_filter)
                        .first()
                        .filter(|e| target_hwnd.map(|th| e.hwnd == th).unwrap_or(true))
                        .map(|e| (*e).clone())
                })
            });
            let (el, used_ocr) = match cached {
                Some(e) => {
                    let is_ocr = e.role.starts_with("Ocr");
                    (e, is_ocr)
                }
                None => {
                    let hwnd = target_hwnd.unwrap_or(0);
                    let mut snap = self.uia.find_elements(
                        hwnd,
                        name,
                        role_filter,
                        DEFAULT_UIA_BUDGET_MS,
                        self.state.next_gen(),
                    )?;
                    let mut used_ocr = false;
                    if snap.elements.is_empty()
                        && snap.window_rect.is_valid()
                        && (snap.is_opaque_uia || role_filter.is_none())
                    {
                        if let Ok(matches) = ocr::find_text_ocr(&snap.window_rect, name) {
                            if !matches.is_empty() {
                                let hit_hwnd = effective_hwnd(snap.window_hwnd);
                                snap.elements =
                                    ocr_matches_to_elements(matches, hit_hwnd, MAX_OCR_FIND_HITS);
                                used_ocr = true;
                            }
                        }
                    }
                    if snap.elements.is_empty() {
                        return Err(format!("UI element not found matching '{name}'"));
                    }
                    self.state.assign_stable_ids(&mut snap);
                    self.state.store_filtered_snapshot(snap.clone());
                    (snap.elements.into_iter().next().unwrap(), used_ocr)
                }
            };
            let (cx, cy) = el.rect.center();
            return Ok(ResolvedTarget {
                x: cx,
                y: cy,
                hwnd: el.hwnd,
                stale_note: None,
                used_ocr,
            });
        }
        if step.get("x").is_some() && step.get("y").is_some() {
            let x = req_i32(step, "x")?;
            let y = req_i32(step, "y")?;
            return Ok(ResolvedTarget {
                x,
                y,
                hwnd: target_hwnd.unwrap_or(0),
                stale_note: None,
                used_ocr: false,
            });
        }
        Err("Target required: specify 'ref', 'name', or 'x' and 'y'".into())
    }

    fn sleep_abortable(&self, ms: u64) -> bool {
        let mut remaining = ms;
        while remaining > 0 {
            if self.state.is_aborted() {
                return false;
            }
            let chunk = remaining.min(25);
            input::precise_sleep_ms(chunk);
            remaining -= chunk;
        }
        !self.state.is_aborted()
    }

    fn abort_err(&self) -> String {
        "ABORTED_BY_USER_ESC".into()
    }

    fn finish_aborted(&self, logs: &mut Vec<String>, t0: Instant) -> ToolOutput {
        input::release_all_held_inputs();
        self.overlay.show_aborted();
        let tag = "ABORTED_BY_USER_ESC";
        logs.push(format!("{tag} (after {}ms)", t0.elapsed().as_millis()));
        ToolOutput {
            text: logs.join("\n"),
            image_jpeg_b64: None,
        }
    }
}

fn preflight_error(block: input::PreflightBlock) -> String {
    match block {
        input::PreflightBlock::UipiBlocked(msg) => format!("[uipi_blocked] {msg}"),
        input::PreflightBlock::SecureDesktop => {
            "[secure_desktop] UAC/Winlogon secure desktop active".to_string()
        }
        input::PreflightBlock::Occluded { by_exe, by_title } => {
            format!("[occluded: {by_exe} \"{by_title}\"]")
        }
    }
}

fn focus_verified(hwnd: isize, title: &str, exe: &str) -> Result<String, String> {
    input::check_uipi_and_desktop(hwnd).map_err(preflight_error)?;
    match input::focus_window(hwnd)? {
        true => Ok(format!("focus '{title}' ({exe})")),
        false => Err(format!(
            "[focus_failed] foreground did not move to '{title}' ({exe})"
        )),
    }
}

fn effective_hwnd(explicit: isize) -> isize {
    if explicit != 0 {
        explicit
    } else {
        unsafe { GetForegroundWindow().0 as isize }
    }
}

fn hwnd_at_point(x: i32, y: i32) -> isize {
    unsafe {
        let hit = WindowFromPoint(POINT { x, y });
        if hit.0.is_null() {
            return 0;
        }
        let root = GetAncestor(hit, GA_ROOT);
        let top = if !root.0.is_null() { root } else { hit };
        top.0 as isize
    }
}

fn check_click_guards(x: i32, y: i32, expected_hwnd: isize) -> Result<(), String> {
    let check_hwnd = if expected_hwnd != 0 {
        expected_hwnd
    } else {
        hwnd_at_point(x, y)
    };
    input::check_uipi_and_desktop(check_hwnd).map_err(preflight_error)?;
    if expected_hwnd != 0 {
        if let Err(block) = input::check_point_occlusion(x, y, expected_hwnd) {
            if matches!(block, input::PreflightBlock::Occluded { .. }) {
                let _ = input::focus_window(expected_hwnd);
                input::precise_sleep_ms(12);
                input::check_point_occlusion(x, y, expected_hwnd).map_err(preflight_error)?;
            } else {
                return Err(preflight_error(block));
            }
        }
    }
    Ok(())
}

fn capture_win_rect(hwnd: isize) -> Rect {
    if hwnd != 0 {
        unsafe {
            let h = HWND(hwnd as *mut c_void);
            let mut r = RECT::default();
            if DwmGetWindowAttribute(
                h,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut r as *mut _ as *mut c_void,
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok()
                && r.right > r.left
                && r.bottom > r.top
            {
                return Rect {
                    x: r.left,
                    y: r.top,
                    w: r.right - r.left,
                    h: r.bottom - r.top,
                };
            }
            if GetWindowRect(h, &mut r).is_ok() && r.right > r.left && r.bottom > r.top {
                return Rect {
                    x: r.left,
                    y: r.top,
                    w: r.right - r.left,
                    h: r.bottom - r.top,
                };
            }
        }
    }
    let m = capture::get_screen_metrics();
    Rect {
        x: 0,
        y: 0,
        w: m.primary_w,
        h: m.primary_h,
    }
}

fn count_popups_for_hwnd(hwnd: isize) -> usize {
    if hwnd == 0 {
        return 0;
    }
    let m = capture::get_screen_metrics();
    let virt = Rect {
        x: m.virt_x,
        y: m.virt_y,
        w: m.virt_w,
        h: m.virt_h,
    };
    unsafe {
        let h = HWND(hwnd as *mut c_void);
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == 0 {
            return 0;
        }
        uia::discover_popup_roots(h, pid, &virt).len()
    }
}

fn compare_readback(
    pre: Option<&uia::ControlReadback>,
    post: Option<&uia::ControlReadback>,
    expected_text: Option<&str>,
    is_clear: bool,
) -> (bool, Option<String>) {
    match (pre, post) {
        (Some(a), Some(b)) => {
            if a.toggle != b.toggle {
                return (
                    true,
                    Some(format!(
                        "toggle:{}->{}",
                        a.toggle.as_deref().unwrap_or("?"),
                        b.toggle.as_deref().unwrap_or("?")
                    )),
                );
            }
            if a.expanded != b.expanded {
                return (
                    true,
                    Some(format!(
                        "expanded:{}->{}",
                        a.expanded.map(|v| if v { "open" } else { "closed" }).unwrap_or("?"),
                        b.expanded.map(|v| if v { "open" } else { "closed" }).unwrap_or("?")
                    )),
                );
            }
            if a.selected != b.selected {
                return (
                    true,
                    Some(format!(
                        "selected:{}->{}",
                        a.selected.map(|v| if v { "1" } else { "0" }).unwrap_or("?"),
                        b.selected.map(|v| if v { "1" } else { "0" }).unwrap_or("?")
                    )),
                );
            }
            if a.value != b.value {
                let pv = b.value.as_deref().unwrap_or("");
                let note = if pv == "[PASSWORD]" {
                    "val=[PASSWORD]".to_string()
                } else {
                    format!("val=\"{}\"", short_label(pv, ""))
                };
                return (true, Some(note));
            }
            if let Some(exp) = expected_text {
                if !exp.is_empty() {
                    if let Some(ref pv) = b.value {
                        if pv == "[PASSWORD]" {
                            return (false, None);
                        }
                        let matched = if is_clear { pv == exp } else { pv.contains(exp) };
                        if matched {
                            return (true, Some(format!("val=\"{}\"", short_label(pv, ""))));
                        }
                    }
                }
            }
            (false, None)
        }
        (Some(_), None) => (true, Some("target_dismissed".to_string())),
        (None, Some(b)) => {
            if let Some(exp) = expected_text {
                if !exp.is_empty() {
                    if let Some(ref pv) = b.value {
                        if pv != "[PASSWORD]"
                            && (if is_clear { pv == exp } else { pv.contains(exp) })
                        {
                            return (true, Some(format!("val=\"{}\"", short_label(pv, ""))));
                        }
                    }
                }
            }
            (false, None)
        }
        (None, None) => (false, None),
    }
}

fn format_verify_receipt(v: &verify::StepVerification, rb_note: Option<&str>) -> String {
    let mut parts = String::new();
    parts.push_str(v.status);
    if let Some(rb) = rb_note {
        parts.push(' ');
        parts.push_str(rb);
    }
    if !v.detail.is_empty() {
        parts.push(' ');
        parts.push_str(&v.detail);
    }
    let capped = if parts.chars().count() > 110 {
        let mut s: String = parts.chars().take(109).collect();
        s.push('…');
        s
    } else {
        parts
    };
    format!("[{capped}]")
}

fn ocr_matches_to_elements(
    matches: Vec<ocr::OcrMatch>,
    hwnd: isize,
    limit: usize,
) -> Vec<UiElement> {
    matches
        .into_iter()
        .take(limit)
        .map(|m| {
            let value = if m.line != m.text && !m.line.is_empty() {
                Some(m.line)
            } else {
                None
            };
            UiElement {
                id: 0,
                role: "OcrText".into(),
                name: m.text,
                value,
                automation_id: String::new(),
                rect: m.rect,
                enabled: true,
                hwnd,
            }
        })
        .collect()
}

fn minimize_foreground_window() -> Result<(), String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return Err("No foreground window to minimize".into());
        }
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    Ok(())
}

pub(crate) fn is_uri_target(target: &str) -> bool {
    if target.contains("://") {
        return true;
    }
    if let Some((scheme, rest)) = target.split_once(':') {
        return scheme.len() >= 2
            && !rest.starts_with('\\')
            && !rest.starts_with('/')
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.');
    }
    false
}

pub(crate) fn default_capture_region(snap: &UiSnapshot, explicit: Option<Rect>) -> Option<Rect> {
    if explicit.is_some() {
        return explicit;
    }
    let mon = capture::get_monitor_rect_for_hwnd(snap.window_hwnd);
    let exe_l = snap.window_exe.to_ascii_lowercase();
    let is_shell = exe_l == "explorer.exe"
        && (snap.window_title.is_empty() || snap.window_title.eq_ignore_ascii_case("program manager"));
    if is_shell || !snap.window_rect.is_valid() {
        return mon;
    }
    if let Some(m) = mon {
        if snap.window_rect.w >= m.w.saturating_sub(40)
            && snap.window_rect.h >= m.h.saturating_sub(60)
        {
            return Some(m);
        }
        let x0 = (snap.window_rect.x - 12).max(m.x);
        let y0 = (snap.window_rect.y - 12).max(m.y);
        let x1 = (snap.window_rect.x + snap.window_rect.w + 12).min(m.x + m.w);
        let y1 = (snap.window_rect.y + snap.window_rect.h + 12).min(m.y + m.h);
        if x1 > x0 && y1 > y0 {
            return Some(Rect {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            });
        }
        return Some(m);
    }
    Some(Rect {
        x: snap.window_rect.x - 12,
        y: snap.window_rect.y - 12,
        w: snap.window_rect.w + 24,
        h: snap.window_rect.h + 24,
    })
}

pub(crate) fn normalize_pill_text(raw: &str, max_chars: usize) -> Option<String> {
    if max_chars == 0 {
        return None;
    }
    let mut collapsed = String::new();
    for word in raw.split_whitespace() {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(word);
    }
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= max_chars {
        return Some(collapsed);
    }
    let mut truncated: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
    while truncated.ends_with(' ') {
        truncated.pop();
    }
    truncated.push('…');
    Some(truncated)
}

fn humanize_window_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    let stripped = if base.len() >= 4 && base[base.len() - 4..].eq_ignore_ascii_case(".exe") {
        &base[..base.len() - 4]
    } else {
        base
    };
    normalize_pill_text(stripped, PILL_NAME_MAX_CHARS)
}

fn humanize_open_target(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some((scheme, rest)) = trimmed.split_once(':') {
        let scheme_l = scheme.to_ascii_lowercase();
        let is_scheme = scheme.len() >= 2
            && !rest.starts_with('\\')
            && !rest.starts_with('/')
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.');
        if trimmed.contains("://") || is_scheme {
            match scheme_l.as_str() {
                "spotify" => return Some("Spotify".to_string()),
                "ms-settings" => return Some("Настройки".to_string()),
                "tg" | "telegram" => return Some("Telegram".to_string()),
                "mailto" => return Some("Почта".to_string()),
                "tel" => return Some("Телефон".to_string()),
                "discord" => return Some("Discord".to_string()),
                "steam" => return Some("Steam".to_string()),
                "slack" => return Some("Slack".to_string()),
                "vscode" => return Some("VS Code".to_string()),
                "obsidian" => return Some("Obsidian".to_string()),
                "http" | "https" => {
                    let after = trimmed.split_once("://").map(|(_, r)| r).unwrap_or(rest);
                    let authority = after.split(['/', '?', '#']).next().unwrap_or("");
                    let host_port = authority.rsplit('@').next().unwrap_or(authority);
                    let host = host_port.split(':').next().unwrap_or(host_port).trim_end_matches('.');
                    let host = if host.len() >= 4 && host[..4].eq_ignore_ascii_case("www.") {
                        &host[4..]
                    } else {
                        host
                    };
                    return normalize_pill_text(host, PILL_NAME_MAX_CHARS);
                }
                "file" => {
                    let path = trimmed.split_once("://").map(|(_, r)| r).unwrap_or(rest);
                    let path = path.trim_start_matches('/');
                    let base = path.rsplit(['\\', '/']).find(|s| !s.is_empty()).unwrap_or("");
                    return humanize_window_name(base);
                }
                _ => return None,
            }
        }
    }
    if lower.contains('\\') || lower.contains('/') {
        let base = trimmed.rsplit(['\\', '/']).find(|s| !s.is_empty()).unwrap_or("");
        return humanize_window_name(base);
    }
    humanize_window_name(trimmed)
}

fn humanize_hotkey(raw: &str) -> &'static str {
    let parts: Vec<String> = input::tokenize_hotkey(raw)
        .into_iter()
        .map(|p| {
            let s = p.trim().to_ascii_lowercase();
            match s.as_str() {
                "control" | "lctrl" | "rctrl" => "ctrl".to_string(),
                "escape" => "esc".to_string(),
                "return" => "enter".to_string(),
                "lalt" | "ralt" | "menu" => "alt".to_string(),
                "lshift" | "rshift" => "shift".to_string(),
                "lwin" | "rwin" | "meta" | "super" => "win".to_string(),
                "prtsc" | "print_screen" => "printscreen".to_string(),
                "context_menu" => "apps".to_string(),
                "+" => "plus".to_string(),
                _ => s,
            }
        })
        .filter(|p| !p.is_empty())
        .collect();
    match parts.join("+").as_str() {
        "ctrl+c" | "ctrl+insert" => "Копирую",
        "ctrl+v" | "shift+insert" => "Вставляю",
        "ctrl+x" => "Вырезаю",
        "ctrl+z" => "Отменяю",
        "ctrl+y" | "ctrl+shift+z" => "Повторяю",
        "ctrl+s" => "Сохраняю",
        "ctrl+f" => "Ищу",
        "ctrl+t" => "Новая вкладка",
        "ctrl+w" => "Закрываю вкладку",
        "alt+tab" | "alt+shift+tab" => "Переключаю окно",
        "esc" => "Закрываю",
        "enter" => "Подтверждаю",
        "browser_back" | "alt+left" => "Назад",
        "browser_forward" | "alt+right" => "Вперёд",
        "browser_refresh" | "f5" | "ctrl+r" => "Обновляю",
        "media_play_pause" | "play_pause" => "Пауза / Играть",
        "media_next" => "Следующий трек",
        "media_prev" => "Предыдущий трек",
        "media_stop" => "Стоп",
        "vol_up" => "Громче",
        "vol_down" => "Тише",
        "vol_mute" => "Без звука",
        "f11" => "Полный экран",
        "win" => "Открываю Пуск",
        "win+d" => "Рабочий стол",
        "win+e" => "Проводник",
        "win+shift+s" | "printscreen" => "Снимок экрана",
        "apps" | "shift+f10" => "Контекстное меню",
        "ctrl+plus" | "ctrl+equal" => "Приближаю",
        "ctrl+-" | "ctrl+minus" => "Отдаляю",
        "ctrl+0" => "Масштаб 100%",
        _ => "Нажимаю клавиши",
    }
}

fn role_click_fallback(role: &str) -> &'static str {
    let r = role.trim().to_ascii_lowercase();
    if matches!(
        r.as_str(),
        "button" | "splitbutton" | "togglebutton" | "hyperlink" | "link"
    ) {
        "Нажимаю кнопку"
    } else if matches!(
        r.as_str(),
        "menuitem"
            | "listitem"
            | "treeitem"
            | "tabitem"
            | "tab"
            | "combobox"
            | "checkbox"
            | "radiobutton"
            | "option"
            | "menu"
    ) {
        "Выбираю пункт"
    } else {
        "Нажимаю"
    }
}

fn lookup_ref_element(step: &Value, state: &AppState) -> Option<UiElement> {
    let ref_id = opt_u64(step, "ref").and_then(|r| u32::try_from(r).ok())?;
    state.find_ref(ref_id)
}

pub(crate) fn step_pill_label(op: &str, step: &Value, state: &AppState) -> Option<String> {
    match op {
        "wait_idle" | "move" | "mouse_up" | "key_up" => None,
        "hover" => {
            if let Some(n) = opt_nonempty_str(step, "name").and_then(|s| normalize_pill_text(s, PILL_NAME_MAX_CHARS)) {
                return Some(format!("Навожу на «{n}»"));
            }
            if let Some(el) = lookup_ref_element(step, state) {
                if let Some(n) = normalize_pill_text(&el.name, PILL_NAME_MAX_CHARS) {
                    return Some(format!("Навожу на «{n}»"));
                }
            }
            Some("Навожу курсор".to_string())
        }
        "mouse_down" => Some("Удерживаю…".to_string()),
        "key_down" => Some("Зажимаю клавишу".to_string()),
        "wait" => match opt_u64(step, "ms") {
            Some(ms) if ms < SHORT_WAIT_SKIP_MS => None,
            _ => Some("Секунду…".to_string()),
        },
        "focus" | "launch_or_focus" => match opt_nonempty_str(step, "window").and_then(humanize_window_name) {
            Some(w) => Some(format!("Открываю «{w}»")),
            None => Some("Открываю приложение".to_string()),
        },
        "open" => match opt_nonempty_str(step, "target").and_then(humanize_open_target) {
            Some(t) => Some(format!("Открываю {t}")),
            None => Some("Открываю…".to_string()),
        },
        "click" => {
            let btn = opt_str(step, "button").unwrap_or("left").trim().to_ascii_lowercase();
            let count = opt_u64(step, "count").unwrap_or(1);
            let is_right = matches!(btn.as_str(), "right" | "rmb");
            let resolved_name = opt_nonempty_str(step, "name")
                .and_then(|s| normalize_pill_text(s, PILL_NAME_MAX_CHARS))
                .or_else(|| {
                    lookup_ref_element(step, state)
                        .and_then(|el| normalize_pill_text(&el.name, PILL_NAME_MAX_CHARS))
                });
            if is_right {
                return Some(match resolved_name {
                    Some(n) => format!("Открываю меню «{n}»"),
                    None => "Контекстное меню".to_string(),
                });
            }
            if count == 2 {
                return Some(match resolved_name {
                    Some(n) => format!("Открываю «{n}»"),
                    None => "Двойной клик".to_string(),
                });
            }
            if let Some(n) = resolved_name {
                return Some(format!("Нажимаю «{n}»"));
            }
            if let Some(el) = lookup_ref_element(step, state) {
                return Some(role_click_fallback(&el.role).to_string());
            }
            Some("Нажимаю".to_string())
        }
        "click_text" => match opt_nonempty_str(step, "text").and_then(|s| normalize_pill_text(s, PILL_NAME_MAX_CHARS)) {
            Some(t) => Some(format!("Нажимаю «{t}»")),
            None => Some("Нажимаю".to_string()),
        },
        "drag" => Some("Перетаскиваю".to_string()),
        "type" => {
            let resolved_name = opt_nonempty_str(step, "name")
                .and_then(|s| normalize_pill_text(s, PILL_NAME_MAX_CHARS))
                .or_else(|| {
                    lookup_ref_element(step, state)
                        .and_then(|el| normalize_pill_text(&el.name, PILL_NAME_MAX_CHARS))
                });
            match resolved_name {
                Some(n) => Some(format!("Пишу в «{n}»")),
                None => Some("Печатаю текст".to_string()),
            }
        }
        "key" => Some(
            opt_nonempty_str(step, "keys")
                .map(humanize_hotkey)
                .unwrap_or("Нажимаю клавиши")
                .to_string(),
        ),
        "scroll" => {
            let dy = opt_i64(step, "dy").unwrap_or(0);
            let dx = opt_i64(step, "dx").unwrap_or(0);
            let pixel_dy = opt_i64(step, "pixel_dy").unwrap_or(0);
            let pixel_dx = opt_i64(step, "pixel_dx").unwrap_or(0);
            let eff_dy = if dy != 0 { dy } else { pixel_dy };
            let eff_dx = if dx != 0 { dx } else { pixel_dx };
            let lbl = if step_has_modifier(step, "ctrl") && eff_dy != 0 {
                if eff_dy > 0 {
                    "Приближаю"
                } else {
                    "Отдаляю"
                }
            } else if eff_dy < 0 {
                "Листаю вниз"
            } else if eff_dy > 0 {
                "Листаю вверх"
            } else if eff_dx != 0 {
                "Листаю вбок"
            } else {
                "Листаю"
            };
            Some(lbl.to_string())
        }
        "wait_ui" => match opt_nonempty_str(step, "name").and_then(|s| normalize_pill_text(s, PILL_NAME_MAX_CHARS)) {
            Some(n) => Some(format!("Жду «{n}»")),
            None => Some("Загружается…".to_string()),
        },
        "wait_window" => match opt_nonempty_str(step, "window").and_then(humanize_window_name) {
            Some(w) => Some(format!("Жду «{w}»")),
            None => Some("Открывается…".to_string()),
        },
        _ => Some("Выполняю…".to_string()),
    }
}

pub(crate) fn cap_lines_to_chars(lines: &[String], max_chars: usize) -> String {
    if max_chars == 0 || lines.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for (idx, line) in lines.iter().enumerate() {
        let sep = if idx == 0 { 0 } else { 1 };
        let line_len = line.chars().count();
        let remaining = lines.len().saturating_sub(idx);
        let reserve = if idx > 0 && remaining > 1 { 24 } else { 0 };
        if used + sep + line_len + reserve <= max_chars {
            if sep == 1 {
                out.push('\n');
                used += 1;
            }
            out.push_str(line);
            used += line_len;
        } else if idx == 0 {
            let mut s: String = line.chars().take(max_chars.saturating_sub(1)).collect();
            if max_chars > 0 && line_len > max_chars {
                s.push('…');
            }
            return s;
        } else {
            let suffix = format!("\n… (+{remaining} more)");
            if used + suffix.chars().count() <= max_chars {
                out.push_str(&suffix);
            }
            break;
        }
    }
    out
}

fn resolve_window_hwnd(window_q: Option<&str>) -> Result<isize, String> {
    match window_q {
        Some(q) => uia::find_window_by_query(q)
            .map(|w| w.hwnd)
            .ok_or_else(|| format!("Window not found matching '{q}'")),
        None => Ok(0),
    }
}

fn format_snapshot(snap: &UiSnapshot, cap: Option<&capture::CapturedJpeg>) -> String {
    let m = capture::get_screen_metrics();
    let mut lines = Vec::with_capacity(snap.elements.len() + 1);
    let status = if snap.is_opaque_uia {
        OPAQUE_UIA_HINT
    } else if snap.complete {
        "complete"
    } else {
        "partial"
    };
    let doc_tag = if snap.has_document { ", Document" } else { "" };
    let mut header = format!(
        "Window: {} ({}) rect=({},{} {}x{}) | Screen: {}x{} | Cursor: ({},{}) | UIA: {}ms ({} elems, gen={}, {}{})",
        snap.window_title,
        snap.window_exe,
        snap.window_rect.x,
        snap.window_rect.y,
        snap.window_rect.w,
        snap.window_rect.h,
        m.primary_w,
        m.primary_h,
        m.cursor_x,
        m.cursor_y,
        snap.elapsed_ms,
        snap.elements.len(),
        snap.generation,
        status,
        doc_tag
    );
    if let Some(c) = cap {
        header.push_str(&format!(
            " | JPEG: {}x{} {}B {}ms",
            c.out_w, c.out_h, c.bytes, c.elapsed_ms
        ));
    }
    lines.push(header);
    if !snap.popups.is_empty() {
        let p_items: Vec<String> = snap
            .popups
            .iter()
            .map(|p| {
                let (cx, cy) = p.rect.center();
                format!("[{} {}x{} @({},{})]", p.kind, p.rect.w, p.rect.h, cx, cy)
            })
            .collect();
        lines.push(format!("Popups: {}", p_items.join(" ")));
    }
    if !snap.observations.is_empty() {
        lines.push(format!("Obs: {}", snap.observations.join(" | ")));
    }
    for el in &snap.elements {
        lines.push(format_element(el));
    }
    cap_lines_to_chars(&lines, MAX_UIA_TEXT_CHARS)
}

fn format_element(el: &UiElement) -> String {
    let (cx, cy) = el.rect.center();
    let mut line = format!(
        "#{} [{}] \"{}\" @({},{}) [{},{} {}x{}]",
        el.id, el.role, el.name, cx, cy, el.rect.x, el.rect.y, el.rect.w, el.rect.h
    );
    if el.name.is_empty() && !el.automation_id.is_empty() {
        line.push_str(&format!(" aid=\"{}\"", el.automation_id));
    }
    if let Some(val) = &el.value {
        line.push_str(&format!(" val=\"{val}\""));
    }
    if !el.enabled {
        line.push_str(" [disabled]");
    }
    line
}

fn short_label(name: &str, role: &str) -> String {
    let src = if name.trim().is_empty() { role } else { name };
    if src.chars().count() <= 24 {
        src.to_string()
    } else {
        let mut s: String = src.chars().take(24).collect();
        s.push('…');
        s
    }
}

pub(crate) fn filter_elements<'a>(
    elements: &'a [UiElement],
    query: &str,
    role_filter: Option<&str>,
) -> Vec<&'a UiElement> {
    let q = query.trim().to_lowercase();
    let rf = role_filter.map(|r| r.trim().to_lowercase());
    elements
        .iter()
        .filter(|el| {
            if let Some(ref r) = rf {
                if !r.is_empty() && !el.role.to_lowercase().contains(r) {
                    return false;
                }
            }
            el.name.to_lowercase().contains(&q)
                || el.automation_id.to_lowercase().contains(&q)
                || el
                    .value
                    .as_deref()
                    .map(|v| v.to_lowercase().contains(&q))
                    .unwrap_or(false)
        })
        .collect()
}

pub(crate) fn parse_region(val: Option<&Value>) -> Result<Option<Rect>, String> {
    let arr = match val {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(a)) => a,
        Some(_) => return Err("'region' must be an array [x, y, w, h]".into()),
    };
    if arr.len() != 4 {
        return Err("'region' must have exactly 4 elements [x, y, w, h]".into());
    }
    let x = val_as_i32(&arr[0], "region[0]")?;
    let y = val_as_i32(&arr[1], "region[1]")?;
    let w = val_as_i32(&arr[2], "region[2]")?;
    let h = val_as_i32(&arr[3], "region[3]")?;
    if w <= 0 || h <= 0 {
        return Err("'region' width and height must be > 0".into());
    }
    if w > capture::MAX_CAPTURE_DIM || h > capture::MAX_CAPTURE_DIM {
        return Err(format!(
            "'region' width and height must be <= {}",
            capture::MAX_CAPTURE_DIM
        ));
    }
    if x.checked_add(w).is_none() || y.checked_add(h).is_none() {
        return Err("'region' coordinates overflow i32".into());
    }
    Ok(Some(Rect { x, y, w, h }))
}

pub(crate) fn parse_point(val: Option<&Value>, field: &str) -> Result<(i32, i32), String> {
    let arr = val
        .and_then(|v| v.as_array())
        .ok_or_else(|| format!("'{field}' must be an array [x, y]"))?;
    if arr.len() != 2 {
        return Err(format!("'{field}' must have exactly 2 elements [x, y]"));
    }
    Ok((
        val_as_i32(&arr[0], &format!("{field}[0]"))?,
        val_as_i32(&arr[1], &format!("{field}[1]"))?,
    ))
}

fn val_as_i32(v: &Value, name: &str) -> Result<i32, String> {
    v.as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| format!("'{name}' must be a 32-bit integer"))
}

fn req_i32(obj: &Value, key: &str) -> Result<i32, String> {
    obj.get(key)
        .ok_or_else(|| format!("missing required integer '{key}'"))
        .and_then(|v| val_as_i32(v, key))
}

fn opt_i64(obj: &Value, key: &str) -> Option<i64> {
    obj.get(key).and_then(|v| v.as_i64())
}

fn opt_u64(obj: &Value, key: &str) -> Option<u64> {
    obj.get(key).and_then(|v| v.as_u64())
}

fn opt_bool(obj: &Value, key: &str) -> Option<bool> {
    obj.get(key).and_then(|v| v.as_bool())
}

fn opt_str<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.get(key).and_then(|v| v.as_str())
}

fn opt_nonempty_str<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    opt_str(obj, key).map(str::trim).filter(|s| !s.is_empty())
}

fn req_nonempty_str<'a>(obj: &'a Value, key: &str) -> Result<&'a str, String> {
    opt_nonempty_str(obj, key)
        .ok_or_else(|| format!("missing or empty required string '{key}'"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{parse_vk, scale_abs_coord};
    use crate::overlay::parse_hex_color;
    use serde_json::json;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_RETURN, VK_F5};

    #[test]
    fn hotkey_parse_vk_cases() {
        assert_eq!(parse_vk("ctrl").unwrap(), VK_CONTROL);
        assert_eq!(parse_vk("Enter").unwrap(), VK_RETURN);
        assert_eq!(parse_vk("f5").unwrap(), VK_F5);
        assert_eq!(parse_vk("a").unwrap().0, b'A' as u16);
        assert_eq!(parse_vk("9").unwrap().0, b'9' as u16);
        assert!(parse_vk("nonexistent").is_err());
        assert!(parse_vk("!").is_err());
    }

    #[test]
    fn hex_color_parsing() {
        assert_eq!(parse_hex_color(Some("#00E5FF"), [1, 2, 3]), [0, 229, 255]);
        assert_eq!(parse_hex_color(Some("ff8800"), [1, 2, 3]), [255, 136, 0]);
        assert_eq!(parse_hex_color(Some("#bad"), [1, 2, 3]), [1, 2, 3]);
        assert_eq!(parse_hex_color(None, [9, 8, 7]), [9, 8, 7]);
    }

    #[test]
    fn coordinate_scaling_virtual_desktop() {
        // Primary 1920x1080 at origin 0,0
        assert_eq!(scale_abs_coord(0, 0, 1920), 0);
        assert_eq!(scale_abs_coord(1919, 0, 1920), 65535);
        // Secondary monitor shifted left: origin -1920, total width 3840
        assert_eq!(scale_abs_coord(-1920, -1920, 3840), 0);
        assert_eq!(scale_abs_coord(1919, -1920, 3840), 65535);
        // Out of bounds clamps cleanly
        assert_eq!(scale_abs_coord(-5000, 0, 1920), 0);
        assert_eq!(scale_abs_coord(5000, 0, 1920), 65535);
    }

    #[test]
    fn region_and_point_validation() {
        assert!(parse_region(None).unwrap().is_none());
        let r = parse_region(Some(&json!([10, 20, 300, 200]))).unwrap().unwrap();
        assert_eq!((r.x, r.y, r.w, r.h), (10, 20, 300, 200));
        assert!(parse_region(Some(&json!([0, 0, 0, 100]))).is_err());
        assert!(parse_region(Some(&json!([0, 0, 320, 70000]))).is_err());
        assert!(parse_region(Some(&json!([i32::MAX, 0, 10, 10]))).is_err());
        assert!(parse_region(Some(&json!([1, 2, 3]))).is_err());
        assert!(parse_region(Some(&json!("bad"))).is_err());

        assert_eq!(parse_point(Some(&json!([-5, 42])), "from").unwrap(), (-5, 42));
        assert!(parse_point(Some(&json!([1])), "to").is_err());
        assert!(parse_point(None, "to").is_err());
    }

    #[test]
    fn extended_vk_and_capture_clamp_and_esc_logic() {
        use crate::capture::clamp_capture_region;
        use crate::input::is_extended_vk;
        use crate::safety::evaluate_esc_press;
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DELETE, VK_LEFT, VK_RCONTROL, VK_SHIFT};

        assert!(is_extended_vk(VK_LEFT));
        assert!(is_extended_vk(VK_DELETE));
        assert!(is_extended_vk(VK_RCONTROL));
        assert!(!is_extended_vk(VK_SHIFT));

        // Clamp negative secondary monitor region cleanly inside virtual desktop (-1920..1920)
        let r = clamp_capture_region(&Rect { x: -2000, y: -50, w: 500, h: 400 }, -1920, 0, 3840, 1080).unwrap();
        assert_eq!((r.x, r.y, r.w, r.h), (-1920, 0, 420, 350));
        assert!(clamp_capture_region(&Rect { x: 5000, y: 0, w: 100, h: 100 }, 0, 0, 1920, 1080).is_err());

        // Monotonic Escx2: first press records timestamp, auto-repeat ignored, second press <=800ms triggers
        assert_eq!(evaluate_esc_press(0, 100, false), (false, 100));
        assert_eq!(evaluate_esc_press(100, 150, true), (false, 100)); // auto-repeat ignored
        assert_eq!(evaluate_esc_press(100, 750, false), (true, 0));
        assert_eq!(evaluate_esc_press(100, 950, false), (false, 950)); // >800ms resets window
        assert_eq!(evaluate_esc_press(500, 400, false), (false, 400)); // non-monotonic guard
    }

    #[test]
    fn element_filtering_matches_name_aid_value_and_role() {
        let elems = vec![
            UiElement {
                id: 1,
                role: "Button".into(),
                name: "Submit Order".into(),
                value: None,
                automation_id: "btnSubmit".into(),
                rect: Rect { x: 10, y: 20, w: 100, h: 30 },
                enabled: true,
                hwnd: 1,
            },
            UiElement {
                id: 2,
                role: "Edit".into(),
                name: "Search".into(),
                value: Some("hello world".into()),
                automation_id: "searchBox".into(),
                rect: Rect { x: 10, y: 60, w: 200, h: 24 },
                enabled: true,
                hwnd: 1,
            },
        ];
        assert_eq!(filter_elements(&elems, "btnsubmit", None).len(), 1);
        assert_eq!(filter_elements(&elems, "hello", Some("edit"))[0].id, 2);
        assert!(filter_elements(&elems, "hello", Some("button")).is_empty());
        assert_eq!(filter_elements(&elems, "submit", Some("Button"))[0].id, 1);
    }

    #[test]
    fn cap_lines_and_uri_and_step_labels() {
        let mut many = Vec::new();
        for i in 0..200 {
            many.push(format!("#{i} [Button] \"Item {i}\" @(100,200) [50,180 100x40]"));
        }
        let capped = cap_lines_to_chars(&many, MAX_UIA_TEXT_CHARS);
        assert!(capped.chars().count() <= MAX_UIA_TEXT_CHARS);
        assert!(capped.contains("more)"));

        assert!(is_uri_target("https://example.com"));
        assert!(is_uri_target("spotify:collection:tracks"));
        assert!(is_uri_target("ms-settings:sound"));
        assert!(!is_uri_target(r"C:\Windows\notepad.exe"));
        assert!(!is_uri_target("notepad.exe"));

        let state = AppState::new();
        assert_eq!(
            step_pill_label("launch_or_focus", &json!({ "window": "Spotify.exe" }), &state),
            Some("Открываю «Spotify»".to_string())
        );
        assert_eq!(step_pill_label("wait_idle", &json!({}), &state), None);
        assert_eq!(step_pill_label("move", &json!({ "x": 10, "y": 20 }), &state), None);
        assert_eq!(step_pill_label("wait", &json!({ "ms": 200 }), &state), None);
        assert_eq!(
            step_pill_label("wait", &json!({ "ms": 500 }), &state),
            Some("Секунду…".to_string())
        );
    }

    #[test]
    fn step_pill_label_has_zero_technical_leaks_and_resolves_refs() {
        let state = AppState::new();
        let snap = UiSnapshot {
            window_hwnd: 1,
            window_title: "App".into(),
            window_exe: "app.exe".into(),
            window_rect: Rect { x: 0, y: 0, w: 800, h: 600 },
            generation: 1,
            captured_at: Instant::now(),
            elements: vec![
                UiElement {
                    id: 43,
                    role: "Button".into(),
                    name: "  Отправить\nсообщение ".into(),
                    value: None,
                    automation_id: String::new(),
                    rect: Rect { x: 10, y: 20, w: 80, h: 30 },
                    enabled: true,
                    hwnd: 1,
                },
                UiElement {
                    id: 44,
                    role: "Button".into(),
                    name: "   ".into(),
                    value: None,
                    automation_id: String::new(),
                    rect: Rect { x: 10, y: 60, w: 80, h: 30 },
                    enabled: true,
                    hwnd: 1,
                },
                UiElement {
                    id: 45,
                    role: "MenuItem".into(),
                    name: String::new(),
                    value: None,
                    automation_id: String::new(),
                    rect: Rect { x: 10, y: 100, w: 80, h: 30 },
                    enabled: true,
                    hwnd: 1,
                },
                UiElement {
                    id: 46,
                    role: "Edit".into(),
                    name: "Поиск".into(),
                    value: None,
                    automation_id: String::new(),
                    rect: Rect { x: 10, y: 140, w: 200, h: 30 },
                    enabled: true,
                    hwnd: 1,
                },
            ],
            popups: Vec::new(),
            observations: Vec::new(),
            elapsed_ms: 1,
            complete: true,
            has_document: false,
            is_opaque_uia: false,
        };
        state.store_snapshot(snap);

        assert_eq!(
            step_pill_label("click", &json!({ "ref": 43 }), &state),
            Some("Нажимаю «Отправить сообщение»".to_string())
        );
        assert_eq!(
            step_pill_label("click", &json!({ "ref": 44 }), &state),
            Some("Нажимаю кнопку".to_string())
        );
        assert_eq!(
            step_pill_label("click", &json!({ "ref": 45 }), &state),
            Some("Выбираю пункт".to_string())
        );
        assert_eq!(
            step_pill_label("click", &json!({ "ref": 999 }), &state),
            Some("Нажимаю".to_string())
        );
        assert_eq!(
            step_pill_label("click", &json!({ "x": 120, "y": 340 }), &state),
            Some("Нажимаю".to_string())
        );
        assert_eq!(
            step_pill_label("type", &json!({ "ref": 46, "text": "super_secret_pw" }), &state),
            Some("Пишу в «Поиск»".to_string())
        );
        let typed = step_pill_label("type", &json!({ "text": "super_secret_pw" }), &state).unwrap();
        assert_eq!(typed, "Печатаю текст");
        assert!(!typed.contains("secret"));

        assert_eq!(
            step_pill_label("focus", &json!({ "window": r"C:\Apps\Telegram.EXE" }), &state),
            Some("Открываю «Telegram»".to_string())
        );
        assert_eq!(
            step_pill_label("focus", &json!({}), &state),
            Some("Открываю приложение".to_string())
        );
        assert_eq!(
            step_pill_label("open", &json!({ "target": "spotify:collection:tracks" }), &state),
            Some("Открываю Spotify".to_string())
        );
        assert_eq!(
            step_pill_label("open", &json!({ "target": "ms-settings:sound" }), &state),
            Some("Открываю Настройки".to_string())
        );
        assert_eq!(
            step_pill_label("open", &json!({ "target": "tg://resolve?domain=news" }), &state),
            Some("Открываю Telegram".to_string())
        );
        assert_eq!(
            step_pill_label("open", &json!({ "target": "https://www.example.com/path?tok=1" }), &state),
            Some("Открываю example.com".to_string())
        );
        assert_eq!(
            step_pill_label("open", &json!({ "target": r"C:\Windows\notepad.exe" }), &state),
            Some("Открываю notepad".to_string())
        );
        assert_eq!(
            step_pill_label("open", &json!({ "target": "customscheme://secret/token" }), &state),
            Some("Открываю…".to_string())
        );

        let key_cases = [
            ("Ctrl+C", "Копирую"),
            ("ctrl+v", "Вставляю"),
            ("ctrl+x", "Вырезаю"),
            ("ctrl+z", "Отменяю"),
            ("ctrl+s", "Сохраняю"),
            ("ctrl+f", "Ищу"),
            ("ctrl+t", "Новая вкладка"),
            ("ctrl+w", "Закрываю вкладку"),
            ("alt+tab", "Переключаю окно"),
            ("Escape", "Закрываю"),
            ("enter", "Подтверждаю"),
            ("browser_back", "Назад"),
            ("browser_forward", "Вперёд"),
            ("browser_refresh", "Обновляю"),
            ("media_play_pause", "Пауза / Играть"),
            ("vol_up", "Громче"),
            ("ctrl+shift+alt+k", "Нажимаю клавиши"),
        ];
        for (raw, expected) in key_cases {
            let got = step_pill_label("key", &json!({ "keys": raw }), &state).unwrap();
            assert_eq!(got, expected, "hotkey {raw}");
            assert!(!got.contains("ctrl") && !got.contains("browser_") && !got.contains("media_") && !got.contains("vol_"));
        }

        assert_eq!(
            step_pill_label("scroll", &json!({ "dy": -4 }), &state),
            Some("Листаю вниз".to_string())
        );
        assert_eq!(
            step_pill_label("scroll", &json!({ "dy": 4 }), &state),
            Some("Листаю вверх".to_string())
        );
        assert_eq!(
            step_pill_label("scroll", &json!({ "dx": 2 }), &state),
            Some("Листаю вбок".to_string())
        );
        assert_eq!(
            step_pill_label("wait_ui", &json!({ "name": "Готово" }), &state),
            Some("Жду «Готово»".to_string())
        );
        assert_eq!(
            step_pill_label("wait_ui", &json!({}), &state),
            Some("Загружается…".to_string())
        );
        assert_eq!(
            step_pill_label("wait_window", &json!({ "window": "Spotify.exe" }), &state),
            Some("Жду «Spotify»".to_string())
        );
        assert_eq!(
            step_pill_label("wait_window", &json!({}), &state),
            Some("Открывается…".to_string())
        );

        let sum = normalize_pill_text("  Очень   длинное\nописание задачи для проверки лимита  ", PILL_SUMMARY_MAX_CHARS).unwrap();
        assert!(sum.chars().count() <= PILL_SUMMARY_MAX_CHARS);
        assert!(!sum.contains('\n') && !sum.contains("  "));

        for lbl in [
            step_pill_label("click", &json!({ "ref": 43 }), &state),
            step_pill_label("wait", &json!({ "ms": 750 }), &state),
            step_pill_label("open", &json!({ "target": "spotify:track:123" }), &state),
            step_pill_label("key", &json!({ "keys": "ctrl+shift+s" }), &state),
        ]
        .into_iter()
        .flatten()
        {
            assert!(!lbl.contains('#') && !lbl.contains("мс") && !lbl.contains("://") && !lbl.contains("spotify:"));
        }
    }

    #[test]
    fn format_snapshot_reports_opaque_and_document() {
        let snap = UiSnapshot {
            window_hwnd: 42,
            window_title: "Ghostty".into(),
            window_exe: "ghostty.exe".into(),
            window_rect: Rect { x: 0, y: 0, w: 800, h: 600 },
            generation: 7,
            captured_at: Instant::now(),
            elements: Vec::new(),
            popups: Vec::new(),
            observations: Vec::new(),
            complete: false,
            elapsed_ms: 2,
            has_document: true,
            is_opaque_uia: true,
        };
        let out = format_snapshot(&snap, None);
        assert!(out.contains(OPAQUE_UIA_HINT));
        assert!(out.contains("Document"));
        assert!(out.chars().count() <= MAX_UIA_TEXT_CHARS);
    }

    #[test]
    fn format_snapshot_surfaces_popups_and_observations_and_click_text_label() {
        use crate::state::PopupSummary;
        let snap = UiSnapshot {
            window_hwnd: 99,
            window_title: "Calendar".into(),
            window_exe: "zen.exe".into(),
            window_rect: Rect { x: 0, y: 0, w: 1200, h: 800 },
            generation: 12,
            captured_at: Instant::now(),
            elements: Vec::new(),
            popups: vec![PopupSummary {
                hwnd: 100,
                class_name: "#32768".into(),
                kind: "win32_menu".into(),
                rect: Rect { x: 100, y: 120, w: 200, h: 100 },
            }],
            observations: vec!["Saved successfully".into()],
            complete: true,
            elapsed_ms: 5,
            has_document: false,
            is_opaque_uia: false,
        };
        let out = format_snapshot(&snap, None);
        assert!(out.contains("Popups: [win32_menu 200x100 @(200,170)]"));
        assert!(out.contains("Obs: Saved successfully"));
        assert!(out.chars().count() <= MAX_UIA_TEXT_CHARS);
        let state = AppState::new();
        assert_eq!(
            step_pill_label("click_text", &json!({ "text": "Play" }), &state),
            Some("Нажимаю «Play»".to_string())
        );
        assert_eq!(
            preflight_error(input::PreflightBlock::SecureDesktop),
            "[secure_desktop] UAC/Winlogon secure desktop active"
        );
    }

    #[test]
    fn bg_click_rejects_right_double_or_modified() {
        let ctrl = input::parse_modifiers(&["ctrl"]).unwrap();
        assert!(validate_bg_click(input::MouseBtn::Left, "left", 1, &[]).is_ok());
        assert!(validate_bg_click(input::MouseBtn::Right, "right", 1, &[]).is_err());
        assert!(validate_bg_click(input::MouseBtn::Middle, "middle", 1, &[]).is_err());
        assert!(validate_bg_click(input::MouseBtn::X1, "x1", 1, &[]).is_err());
        assert!(validate_bg_click(input::MouseBtn::Left, "left", 2, &[]).is_err());
        assert!(validate_bg_click(input::MouseBtn::Left, "left", 1, &ctrl).is_err());
        assert!(op_keeps_pen_chain(Some("hover")));
        assert!(op_keeps_pen_chain(Some("move")));
        assert!(op_keeps_pen_chain(Some("mouse_up")));
        assert!(op_keeps_pen_chain(Some("click")));
        assert!(!op_keeps_pen_chain(Some("wait")));
        assert!(!op_keeps_pen_chain(None));
        assert!(is_abort_error("ABORTED_BY_USER_ESC"));
        assert!(!is_abort_error("ABORTED_BY_USER_MOUSE"));
    }

    #[test]
    fn act_session_guard_tracks_open_gesture_and_step_orig() {
        let state = AppState::new();
        let mut session = ActSessionGuard::new(Arc::clone(&state));
        assert!(state.is_act_active());
        assert!(!session.has_open_gesture());
        assert!(!session.should_restore_cursor());

        let first = session.step_orig(false);
        assert!(session.should_restore_cursor() || first == POINT { x: 0, y: 0 });
        session.last_step_orig = Some(POINT { x: 123, y: 456 });
        assert_eq!(session.step_orig(true), POINT { x: 123, y: 456 });
        session.pen_hover_active = true;
        assert!(session.has_open_gesture());
        session.pen_hover_active = false;
        session.mouse_hold_active = true;
        assert!(session.has_open_gesture());
        session.mouse_hold_active = false;
        assert!(!session.has_open_gesture());
        drop(session);
        assert!(!state.is_act_active());
    }

    #[test]
    fn wave4_pill_labels_for_new_ops_and_hotkeys() {
        let state = AppState::new();
        assert_eq!(
            step_pill_label("hover", &json!({ "name": "Меню" }), &state),
            Some("Навожу на «Меню»".to_string())
        );
        assert_eq!(
            step_pill_label("hover", &json!({ "x": 10, "y": 20 }), &state),
            Some("Навожу курсор".to_string())
        );
        assert_eq!(
            step_pill_label("click", &json!({ "button": "right", "name": "Файл" }), &state),
            Some("Открываю меню «Файл»".to_string())
        );
        assert_eq!(
            step_pill_label("click", &json!({ "button": "right", "x": 1, "y": 2 }), &state),
            Some("Контекстное меню".to_string())
        );
        assert_eq!(
            step_pill_label("click", &json!({ "count": 2, "name": "Папка" }), &state),
            Some("Открываю «Папка»".to_string())
        );
        assert_eq!(
            step_pill_label("click", &json!({ "count": 2, "x": 1, "y": 2 }), &state),
            Some("Двойной клик".to_string())
        );
        assert_eq!(
            step_pill_label("mouse_down", &json!({}), &state),
            Some("Удерживаю…".to_string())
        );
        assert_eq!(step_pill_label("mouse_up", &json!({}), &state), None);
        assert_eq!(
            step_pill_label("key_down", &json!({ "keys": "shift" }), &state),
            Some("Зажимаю клавишу".to_string())
        );
        assert_eq!(step_pill_label("key_up", &json!({ "keys": "shift" }), &state), None);
        assert_eq!(
            step_pill_label("scroll", &json!({ "dy": 2, "modifiers": ["ctrl"] }), &state),
            Some("Приближаю".to_string())
        );
        assert_eq!(
            step_pill_label("scroll", &json!({ "pixel_dy": -40, "modifiers": ["ctrl"] }), &state),
            Some("Отдаляю".to_string())
        );
        for (raw, expected) in [
            ("win", "Открываю Пуск"),
            ("win+d", "Рабочий стол"),
            ("win+e", "Проводник"),
            ("win+shift+s", "Снимок экрана"),
            ("printscreen", "Снимок экрана"),
            ("apps", "Контекстное меню"),
            ("menu+tab", "Переключаю окно"),
            ("shift+f10", "Контекстное меню"),
            ("ctrl++", "Приближаю"),
            ("ctrl+plus", "Приближаю"),
            ("ctrl+equal", "Приближаю"),
            ("ctrl+-", "Отдаляю"),
            ("ctrl+minus", "Отдаляю"),
            ("ctrl+0", "Масштаб 100%"),
        ] {
            let got = step_pill_label("key", &json!({ "keys": raw }), &state).unwrap();
            assert_eq!(got, expected, "hotkey {raw}");
            assert!(!got.contains('#') && !got.contains("мс") && !got.contains("ctrl"));
        }
    }
}
