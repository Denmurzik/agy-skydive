use crate::capture::{capture_and_write_live_jpeg, get_screen_metrics};
use crate::input::precise_sleep_ms;
use crate::state::{AppState, PopupSummary, Rect, UiElement, UiSnapshot, WindowInfo};
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_void, OsString};
use std::os::windows::ffi::OsStringExt;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{Interface, BSTR, PWSTR, VARIANT};
use windows::Win32::Foundation::{
    BOOL, CloseHandle, HMODULE, HWND, LPARAM, POINT, RECT,
};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded,
    ExpandCollapseState_LeafNode, ExpandCollapseState_PartiallyExpanded, HWINEVENTHOOK,
    IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
    IUIAutomationLegacyIAccessiblePattern, IUIAutomationScrollPattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTextPattern, IUIAutomationTogglePattern,
    IUIAutomationValuePattern, ScrollAmount_NoAmount, ScrollAmount_SmallDecrement,
    ScrollAmount_SmallIncrement, SetWinEventHook, ToggleState_Indeterminate, ToggleState_Off,
    ToggleState_On,
    TreeScope_Descendants, TreeScope_Element, UnhookWinEvent, UIA_AutomationIdPropertyId,
    UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId,
    UIA_ComboBoxControlTypeId, UIA_CONTROLTYPE_ID, UIA_ControlTypePropertyId,
    UIA_CustomControlTypeId, UIA_DataItemControlTypeId, UIA_DocumentControlTypeId,
    UIA_E_ELEMENTNOTAVAILABLE, UIA_EditControlTypeId, UIA_ExpandCollapsePatternId,
    UIA_GroupControlTypeId, UIA_HyperlinkControlTypeId, UIA_InvokePatternId,
    UIA_IsControlElementPropertyId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
    UIA_IsPasswordPropertyId, UIA_LegacyIAccessibleNamePropertyId, UIA_LegacyIAccessiblePatternId,
    UIA_LegacyIAccessibleValuePropertyId, UIA_ListItemControlTypeId, UIA_LiveSettingPropertyId,
    UIA_MenuControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId, UIA_PaneControlTypeId,
    UIA_RadioButtonControlTypeId, UIA_ScrollPatternId, UIA_SelectionItemPatternId,
    UIA_SliderControlTypeId,
    UIA_SplitButtonControlTypeId, UIA_StatusBarControlTypeId, UIA_TabItemControlTypeId,
    UIA_TextControlTypeId, UIA_TextPatternId, UIA_TogglePatternId, UIA_ToolTipControlTypeId,
    UIA_TreeItemControlTypeId, UIA_ValuePatternId, UIA_ValueValuePropertyId,
    UIA_WindowControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW,
    GetForegroundWindow, GetGUIThreadInfo, GetMessageW, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, TranslateMessage, EVENT_OBJECT_FOCUS, EVENT_OBJECT_HIDE,
    EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_SELECTION, EVENT_OBJECT_SHOW, EVENT_OBJECT_STATECHANGE,
    EVENT_OBJECT_VALUECHANGE, EVENT_SYSTEM_FOREGROUND, GA_ROOT, GUITHREADINFO, GWL_EXSTYLE,
    GWL_STYLE, GW_OWNER, MSG, OBJID_CARET, OBJID_CURSOR, OBJID_HSCROLL,
    OBJID_SIZEGRIP, OBJID_SOUND, OBJID_SYSMENU, OBJID_VSCROLL, OBJID_WINDOW,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

pub const OVERLAY_CLASS_NAME: &str = "AgySkydiveOverlayWnd";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PopupRoot {
    pub hwnd: HWND,
    pub class_name: String,
    pub rect: Rect,
    pub kind: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlReadback {
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub toggle: Option<String>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
}

const MAX_DATA_ITEMS: usize = 24;
const MAX_BROWSER_CHROME: usize = 24;
const MAX_BROWSER_TABS: usize = 7;
const MAX_BROWSER_MENU_ITEMS: usize = 4;
const MAX_POPUP_ROOTS: usize = 4;
const MAX_POPUP_ELEMENTS: usize = 32;
const MAX_OBSERVATIONS: usize = 4;
const MAX_OBS_SCAN: usize = 120;
const MAX_POPUP_OBS_SCAN: usize = 40;
const MAX_FIND_SCAN: usize = 2500;
const MAX_FIND_RESULTS: usize = 40;
const RETAINED_RING_CAP: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveRect {
    Fresh(Rect),
    Stale,
    Untracked,
}
const HOT_CACHE_MAX_AGE_MS: u64 = 900;
const HOT_DEBOUNCE_MS: u64 = 45;
const LIVE_JPEG_DEBOUNCE_MS: u64 = 250;
const OPAQUE_TTL_SECS: u64 = 60;
const LAZY_WEB_TTL_SECS: u64 = 15;
const PID_EXE_TTL_SECS: u64 = 30;
const PID_EXE_MAX_ENTRIES: usize = 512;

const INTERACTIVE_TYPES: [UIA_CONTROLTYPE_ID; 15] = [
    UIA_ButtonControlTypeId,
    UIA_EditControlTypeId,
    UIA_HyperlinkControlTypeId,
    UIA_MenuItemControlTypeId,
    UIA_TabItemControlTypeId,
    UIA_CheckBoxControlTypeId,
    UIA_RadioButtonControlTypeId,
    UIA_ComboBoxControlTypeId,
    UIA_ListItemControlTypeId,
    UIA_TreeItemControlTypeId,
    UIA_SliderControlTypeId,
    UIA_SplitButtonControlTypeId,
    UIA_DocumentControlTypeId,
    UIA_DataItemControlTypeId,
    UIA_CustomControlTypeId,
];

struct PendingHot {
    hwnd: isize,
    epoch: u64,
    due_at: Instant,
}

struct LiveWake {
    warm_hwnd: Option<isize>,
    capture_hwnd: Option<isize>,
    capture_due: Option<Instant>,
}

struct HookCtx {
    state: Arc<AppState>,
    uia_tx: Mutex<Sender<UiaReq>>,
    pending_hot: Arc<Mutex<Option<PendingHot>>>,
    live_wake: Arc<(Mutex<LiveWake>, Condvar)>,
    last_fg_hwnd: AtomicIsize,
    last_obj_bump_ms: AtomicU64,
    origin: Instant,
}

static HOOK_CTX: OnceLock<HookCtx> = OnceLock::new();
static PID_EXE_CACHE: OnceLock<Mutex<HashMap<u32, (Instant, String)>>> = OnceLock::new();
static LAZY_WEB_PIDS: OnceLock<Mutex<HashMap<u32, Instant>>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DpiScale {
    pub uia_x: i32,
    pub uia_y: i32,
    pub win_x: i32,
    pub win_y: i32,
    pub ratio: f32,
}

struct RetainedElem {
    id: u32,
    hwnd: isize,
    role: String,
    automation_id: String,
    name: String,
    rect_hint: Rect,
    clip_rect: Rect,
    dpi_scale: Option<DpiScale>,
    el: IUIAutomationElement,
}

struct RetainedFrame {
    generation: u64,
    window_hwnd: isize,
    elems: Vec<RetainedElem>,
}

enum UiaReq {
    Snapshot {
        hwnd: isize,
        max_elements: usize,
        budget_ms: u64,
        generation: u64,
        reply: Sender<Result<UiSnapshot, String>>,
    },
    Find {
        hwnd: isize,
        query: String,
        role: Option<String>,
        budget_ms: u64,
        generation: u64,
        reply: Sender<Result<UiSnapshot, String>>,
    },
    PokeHot,
    BgClick {
        x: i32,
        y: i32,
        reply: Sender<Result<String, String>>,
    },
    BgSetValue {
        x: i32,
        y: i32,
        text: String,
        reply: Sender<Result<String, String>>,
    },
    BgScroll {
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
        reply: Sender<Result<String, String>>,
    },
    ReadControlState {
        x: i32,
        y: i32,
        reply: Sender<Option<ControlReadback>>,
    },
    LiveRectForRef {
        generation: u64,
        window_hwnd: isize,
        id: u32,
        target: Option<UiElement>,
        reply: Sender<LiveRect>,
    },
}

struct UiaConditions {
    interactive: IUIAutomationCondition,
    document: IUIAutomationCondition,
    not_offscreen: IUIAutomationCondition,
    is_control: IUIAutomationCondition,
    obs: Option<IUIAutomationCondition>,
}

#[derive(Clone)]
pub struct UiaClient {
    tx: Sender<UiaReq>,
    state: Arc<AppState>,
}

impl UiaClient {
    pub fn spawn(state: Arc<AppState>) -> Self {
        let (tx, rx) = mpsc::channel::<UiaReq>();
        let pending_hot: Arc<Mutex<Option<PendingHot>>> = Arc::new(Mutex::new(None));
        let live_wake = Arc::new((
            Mutex::new(LiveWake {
                warm_hwnd: None,
                capture_hwnd: None,
                capture_due: None,
            }),
            Condvar::new(),
        ));

        let worker_state = Arc::clone(&state);
        let worker_pending = Arc::clone(&pending_hot);
        thread::Builder::new()
            .name("skydive-uia-mta".into())
            .spawn(move || uia_thread_main(rx, worker_state, worker_pending))
            .expect("spawn uia thread");

        let live_wake_bg = Arc::clone(&live_wake);
        thread::Builder::new()
            .name("skydive-live-cap".into())
            .spawn(move || live_warmup_and_cap_loop(live_wake_bg))
            .expect("spawn live cap thread");

        let init_fg = unsafe {
            let fg = GetForegroundWindow();
            if fg.0.is_null() {
                0
            } else {
                let root = GetAncestor(fg, GA_ROOT);
                if !root.0.is_null() {
                    root.0 as isize
                } else {
                    fg.0 as isize
                }
            }
        };

        let _ = HOOK_CTX.set(HookCtx {
            state: Arc::clone(&state),
            uia_tx: Mutex::new(tx.clone()),
            pending_hot,
            live_wake,
            last_fg_hwnd: AtomicIsize::new(init_fg),
            last_obj_bump_ms: AtomicU64::new(0),
            origin: Instant::now(),
        });

        let _ = thread::Builder::new()
            .name("skydive-winevent".into())
            .spawn(win_event_thread_main);

        Self { tx, state }
    }

    pub fn snapshot_fast(
        &self,
        hwnd: isize,
        max_elements: usize,
        budget_ms: u64,
        generation: u64,
        allow_hot: bool,
    ) -> Result<UiSnapshot, String> {
        if allow_hot {
            let target_hwnd = if hwnd != 0 {
                hwnd
            } else {
                unsafe { GetForegroundWindow().0 as isize }
            };
            let epoch = self.state.current_dirty_epoch();
            if let Some(mut snap) =
                self.state
                    .get_hot_snapshot(target_hwnd, epoch, HOT_CACHE_MAX_AGE_MS)
            {
                if snap.complete || snap.is_opaque_uia || snap.elements.len() >= max_elements {
                    if snap.elements.len() > max_elements {
                        snap.elements.truncate(max_elements);
                        snap.complete = false;
                    }
                    snap.generation = generation;
                    snap.elapsed_ms = 0;
                    return Ok(snap);
                }
            }
        }

        let (rtx, rrx) = mpsc::channel();
        self.tx
            .send(UiaReq::Snapshot {
                hwnd,
                max_elements,
                budget_ms,
                generation,
                reply: rtx,
            })
            .map_err(|_| "UIA worker channel closed".to_string())?;
        rrx.recv_timeout(Duration::from_millis(budget_ms + 2500))
            .map_err(|_| "UIA snapshot timed out".to_string())?
    }

    pub fn find_elements(
        &self,
        hwnd: isize,
        query: &str,
        role: Option<&str>,
        budget_ms: u64,
        generation: u64,
    ) -> Result<UiSnapshot, String> {
        let q = query.trim().to_string();
        let r = role.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if q.is_empty() && r.is_none() {
            return self.snapshot_fast(hwnd, 140, budget_ms, generation, true);
        }
        let (rtx, rrx) = mpsc::channel();
        self.tx
            .send(UiaReq::Find {
                hwnd,
                query: q,
                role: r,
                budget_ms,
                generation,
                reply: rtx,
            })
            .map_err(|_| "UIA worker channel closed".to_string())?;
        rrx.recv_timeout(Duration::from_millis(budget_ms + 2500))
            .map_err(|_| "UIA find timed out".to_string())?
    }

    pub fn bg_click(&self, x: i32, y: i32) -> Result<String, String> {
        let (rtx, rrx) = mpsc::channel();
        self.tx
            .send(UiaReq::BgClick { x, y, reply: rtx })
            .map_err(|_| "UIA worker closed".to_string())?;
        rrx.recv_timeout(Duration::from_millis(1200))
            .map_err(|_| "UIA bg_click timed out".to_string())?
    }

    pub fn bg_set_value(&self, x: i32, y: i32, text: String) -> Result<String, String> {
        let (rtx, rrx) = mpsc::channel();
        self.tx
            .send(UiaReq::BgSetValue {
                x,
                y,
                text,
                reply: rtx,
            })
            .map_err(|_| "UIA worker closed".to_string())?;
        rrx.recv_timeout(Duration::from_millis(1200))
            .map_err(|_| "UIA bg_set_value timed out".to_string())?
    }

    pub fn bg_scroll(&self, x: i32, y: i32, dx: i32, dy: i32) -> Result<String, String> {
        let (rtx, rrx) = mpsc::channel();
        self.tx
            .send(UiaReq::BgScroll {
                x,
                y,
                dx,
                dy,
                reply: rtx,
            })
            .map_err(|_| "UIA worker closed".to_string())?;
        rrx.recv_timeout(Duration::from_millis(1200))
            .map_err(|_| "UIA bg_scroll timed out".to_string())?
    }

    pub fn read_control_state(&self, x: i32, y: i32) -> Option<ControlReadback> {
        let (rtx, rrx) = mpsc::channel();
        self.tx
            .send(UiaReq::ReadControlState { x, y, reply: rtx })
            .ok()?;
        rrx.recv_timeout(Duration::from_millis(350)).ok().flatten()
    }

    pub fn live_rect_for_ref(&self, id: u32) -> LiveRect {
        if id == 0 {
            return LiveRect::Untracked;
        }
        let cached = self.state.last_snapshot.lock().ok().and_then(|g| {
            let snap = g.as_ref()?;
            let el = snap.elements.iter().find(|e| e.id == id)?.clone();
            Some((snap.generation, snap.window_hwnd, el))
        });
        let (generation, window_hwnd, target) = match cached {
            Some((g, w, e)) => (g, w, Some(e)),
            None => (0, 0, None),
        };
        let (rtx, rrx) = mpsc::channel();
        if self
            .tx
            .send(UiaReq::LiveRectForRef {
                generation,
                window_hwnd,
                id,
                target,
                reply: rtx,
            })
            .is_err()
        {
            return LiveRect::Untracked;
        }
        rrx.recv_timeout(Duration::from_millis(250))
            .unwrap_or(LiveRect::Untracked)
    }
}

fn is_lazy_web_pid(pid: u32, ttl_secs: u64) -> bool {
    if pid == 0 {
        return false;
    }
    let cache = LAZY_WEB_PIDS.get_or_init(|| Mutex::new(HashMap::new()));
    let Ok(mut guard) = cache.lock() else {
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

fn mark_lazy_web_pid(pid: u32) {
    if pid == 0 {
        return;
    }
    let cache = LAZY_WEB_PIDS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 256 && !guard.contains_key(&pid) {
            guard.retain(|_, ts| ts.elapsed() <= Duration::from_secs(LAZY_WEB_TTL_SECS));
        }
        guard.insert(pid, Instant::now());
    }
}

fn clear_lazy_web_pid(pid: u32) {
    if pid == 0 {
        return;
    }
    if let Some(cache) = LAZY_WEB_PIDS.get() {
        if let Ok(mut guard) = cache.lock() {
            guard.remove(&pid);
        }
    }
}

fn window_class_name(hwnd: HWND) -> String {
    unsafe {
        let mut cls = [0u16; 96];
        let clen = GetClassNameW(hwnd, &mut cls);
        if clen > 0 {
            String::from_utf16_lossy(&cls[..(clen as usize).min(cls.len())])
        } else {
            String::new()
        }
    }
}

fn is_overlay_hwnd(hwnd: HWND) -> bool {
    window_class_name(hwnd) == OVERLAY_CLASS_NAME
}

/// Wakes lazy Chromium/Electron/CEF/Gecko/UWP accessibility trees by messaging `WM_GETOBJECT`
/// directly to child renderer HWNDs (`Chrome_RenderWidgetHostHWND`, etc.).
/// Returns `true` if a web/renderer child host (`Chrome_RenderWidgetHostHWND` / Gecko compositor) exists.
#[allow(dead_code)]
pub unsafe fn wake_renderer_accessibility(top_hwnd: HWND) -> bool {
    wake_renderer_accessibility_with_uia(top_hwnd, None)
}

unsafe fn wake_renderer_accessibility_with_uia(
    top_hwnd: HWND,
    uia: Option<&IUIAutomation>,
) -> bool {
    if top_hwnd.0.is_null() || !IsWindow(top_hwnd).as_bool() || is_overlay_hwnd(top_hwnd) {
        return false;
    }
    struct ChildCtx {
        wake_targets: Vec<HWND>,
        found_web_host: bool,
    }
    unsafe extern "system" fn enum_child(ch: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut ChildCtx);
        let cls = window_class_name(ch);
        if cls == "Chrome_RenderWidgetHostHWND" || cls == "MozillaCompositorWindowClass" {
            ctx.found_web_host = true;
            if ctx.wake_targets.len() < 4 {
                ctx.wake_targets.push(ch);
            }
        } else if cls == "Windows.UI.Core.CoreWindow" && ctx.wake_targets.len() < 4 {
            ctx.wake_targets.push(ch);
        }
        BOOL(1)
    }

    let mut ctx = ChildCtx {
        wake_targets: Vec::new(),
        found_web_host: false,
    };
    let _ = EnumChildWindows(
        top_hwnd,
        Some(enum_child),
        LPARAM(&mut ctx as *mut ChildCtx as isize),
    );
    if let Some(u) = uia {
        // Trigger UIA accessibility wake directly via ElementFromHandle (no leaked LresultFromObject stubs).
        let _ = u.ElementFromHandle(top_hwnd);
        for ch in &ctx.wake_targets {
            let _ = u.ElementFromHandle(*ch);
        }
    }
    ctx.found_web_host
}

fn live_warmup_and_cap_loop(wake: Arc<(Mutex<LiveWake>, Condvar)>) {
    let (lock, cvar) = &*wake;
    let _com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let warm_uia: Option<IUIAutomation> =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() };
    loop {
        let (warm_hwnd, capture_target) = {
            let mut st = match lock.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            loop {
                if let Some(hw) = st.warm_hwnd.take() {
                    break (Some(hw), None);
                }
                if let Some(due) = st.capture_due {
                    let now = Instant::now();
                    if now >= due {
                        let hw = st.capture_hwnd.take();
                        st.capture_due = None;
                        break (None, hw);
                    }
                    let wait = due.saturating_duration_since(now);
                    let Ok((g, _)) = cvar.wait_timeout(st, wait) else {
                        return;
                    };
                    st = g;
                    continue;
                }
                let Ok(g) = cvar.wait(st) else {
                    return;
                };
                st = g;
            }
        };

        if let Some(hw) = warm_hwnd {
            unsafe {
                let _ = wake_renderer_accessibility_with_uia(
                    HWND(hw as *mut c_void),
                    warm_uia.as_ref(),
                );
            }
        }
        if let Some(hw) = capture_target {
            unsafe {
                let hwnd = HWND(hw as *mut c_void);
                if IsWindow(hwnd).as_bool() && !IsIconic(hwnd).as_bool() && !is_overlay_hwnd(hwnd) {
                    let fg = GetForegroundWindow();
                    if fg == hwnd {
                        if let Some(info) = window_info_from_hwnd(hwnd, fg) {
                            if info.rect.w > 40 && info.rect.h > 40 {
                                let roi = Rect {
                                    x: info.rect.x - 12,
                                    y: info.rect.y - 12,
                                    w: info.rect.w + 24,
                                    h: info.rect.h + 24,
                                };
                                let _ = capture_and_write_live_jpeg(Some(roi), 1024, 62);
                            }
                        }
                    }
                }
            }
        }
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _id_thread: u32,
    _time: u32,
) {
    let Some(ctx) = HOOK_CTX.get() else {
        return;
    };
    if hwnd.0.is_null() {
        return;
    }

    if event == EVENT_SYSTEM_FOREGROUND {
        if is_overlay_hwnd(hwnd) {
            return;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        let fg = if !root.0.is_null() { root } else { hwnd };
        let fg_val = fg.0 as isize;
        ctx.last_fg_hwnd.store(fg_val, Ordering::Release);
        let epoch = ctx.state.bump_dirty();

        // Schedule immediate WM_GETOBJECT wake + 250ms debounced foreground live JPEG.
        if let Ok(mut lw) = ctx.live_wake.0.lock() {
            lw.warm_hwnd = Some(fg_val);
            lw.capture_hwnd = Some(fg_val);
            lw.capture_due = Some(Instant::now() + Duration::from_millis(LIVE_JPEG_DEBOUNCE_MS));
            ctx.live_wake.1.notify_one();
        }
        schedule_hot_refresh(ctx, fg_val, epoch);
        return;
    }

    // Object mutation events: filter to meaningful structural/value updates on the foreground window.
    if !matches!(
        event,
        EVENT_OBJECT_SHOW
            | EVENT_OBJECT_HIDE
            | EVENT_OBJECT_FOCUS
            | EVENT_OBJECT_SELECTION
            | EVENT_OBJECT_STATECHANGE
            | EVENT_OBJECT_NAMECHANGE
            | EVENT_OBJECT_VALUECHANGE
    ) {
        return;
    }
    if id_object > OBJID_WINDOW.0
        || id_object == OBJID_SYSMENU.0
        || id_object == OBJID_VSCROLL.0
        || id_object == OBJID_HSCROLL.0
        || id_object == OBJID_SIZEGRIP.0
        || id_object == OBJID_CARET.0
        || id_object == OBJID_CURSOR.0
        || id_object == OBJID_SOUND.0
    {
        return;
    }
    let last_fg = ctx.last_fg_hwnd.load(Ordering::Acquire);
    if last_fg == 0 {
        return;
    }
    let root = GetAncestor(hwnd, GA_ROOT);
    let top_val = if !root.0.is_null() {
        root.0 as isize
    } else {
        hwnd.0 as isize
    };
    if top_val != last_fg {
        return;
    }

    let now_ms = ctx.origin.elapsed().as_millis() as u64;
    let prev_ms = ctx.last_obj_bump_ms.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev_ms) < 25 {
        return;
    }
    ctx.last_obj_bump_ms.store(now_ms, Ordering::Relaxed);
    let epoch = ctx.state.bump_dirty();
    schedule_hot_refresh(ctx, last_fg, epoch);
}

fn schedule_hot_refresh(ctx: &HookCtx, hwnd: isize, epoch: u64) {
    let should_poke = if let Ok(mut slot) = ctx.pending_hot.lock() {
        let was_none = slot.is_none();
        *slot = Some(PendingHot {
            hwnd,
            epoch,
            due_at: Instant::now() + Duration::from_millis(HOT_DEBOUNCE_MS),
        });
        was_none
    } else {
        false
    };
    if should_poke {
        if let Ok(tx) = ctx.uia_tx.lock() {
            let _ = tx.send(UiaReq::PokeHot);
        }
    }
}

fn win_event_thread_main() {
    unsafe {
        // Two targeted hooks spanning EVENT_SYSTEM_FOREGROUND..EVENT_OBJECT_VALUECHANGE without
        // drowning the message queue in scroll/move/location spam.
        let h_fg = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            HMODULE::default(),
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        let h_obj = SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_VALUECHANGE,
            HMODULE::default(),
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if h_fg.0.is_null() && h_obj.0.is_null() {
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if !h_fg.0.is_null() {
            let _ = UnhookWinEvent(h_fg);
        }
        if !h_obj.0.is_null() {
            let _ = UnhookWinEvent(h_obj);
        }
    }
}

fn uia_thread_main(
    rx: Receiver<UiaReq>,
    state: Arc<AppState>,
    pending_hot: Arc<Mutex<Option<PendingHot>>>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let uia: Result<IUIAutomation, _> =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER);
        let cache_req = uia.as_ref().ok().and_then(|u| build_cache_request(u).ok());
        let conds = uia.as_ref().ok().and_then(|u| build_conditions(u).ok());
        let mut retained: VecDeque<RetainedFrame> = VecDeque::with_capacity(RETAINED_RING_CAP);
        let mut hot_retained: Option<RetainedFrame> = None;

        loop {
            let maybe_due = pending_hot
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|p| p.due_at));

            let req = if let Some(due) = maybe_due {
                let wait = due.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(r) => Some(r),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match rx.recv() {
                    Ok(r) => Some(r),
                    Err(_) => break,
                }
            };

            if let Some(req) = req {
                handle_uia_req(
                    req,
                    &uia,
                    &cache_req,
                    &conds,
                    &state,
                    &mut retained,
                    &hot_retained,
                );
                continue;
            }

            // Timeout fired: run debounced background hot snapshot if still current.
            let task = pending_hot.lock().ok().and_then(|mut g| {
                let ready = g.as_ref().is_some_and(|p| Instant::now() >= p.due_at);
                if ready {
                    g.take()
                } else {
                    None
                }
            });
            if let Some(hot) = task {
                if hot.epoch != state.current_dirty_epoch() {
                    continue;
                }
                if let (Ok(u), Some(cr)) = (&uia, &cache_req) {
                    let gen = state.snapshot_gen.load(Ordering::Relaxed);
                    if let Ok((snap, ret_elems)) = collect_snapshot(
                        u,
                        cr,
                        conds.as_ref(),
                        &state,
                        hot.hwnd,
                        140,
                        180,
                        gen,
                        false,
                    ) {
                        if hot.epoch == state.current_dirty_epoch() {
                            hot_retained = Some(RetainedFrame {
                                generation: snap.generation,
                                window_hwnd: snap.window_hwnd,
                                elems: ret_elems,
                            });
                            state.store_hot_snapshot(hot.epoch, snap);
                        }
                    }
                }
            }
        }
    }
}

fn push_retained_frame(ring: &mut VecDeque<RetainedFrame>, frame: RetainedFrame) {
    if ring.len() >= RETAINED_RING_CAP {
        ring.pop_front();
    }
    ring.push_back(frame);
}

unsafe fn resolve_live_rect(
    ring: &VecDeque<RetainedFrame>,
    hot_retained: Option<&RetainedFrame>,
    generation: u64,
    window_hwnd: isize,
    id: u32,
    target: Option<&UiElement>,
) -> LiveRect {
    fn find_in_frame<'a>(
        frame: &'a RetainedFrame,
        id: u32,
        target: Option<&UiElement>,
    ) -> Option<&'a RetainedElem> {
        if let Some(t) = target {
            frame
                .elems
                .iter()
                .filter(|re| {
                    re.hwnd == t.hwnd
                        && re.role == t.role
                        && re.automation_id == t.automation_id
                        && re.name == t.name
                })
                .min_by_key(|re| {
                    (re.rect_hint.x - t.rect.x).abs() as i64
                        + (re.rect_hint.y - t.rect.y).abs() as i64
                })
        } else {
            frame.elems.iter().find(|re| re.id == id)
        }
    }

    let matched = if generation != 0 {
        ring.iter()
            .rev()
            .find(|f| f.generation == generation && (window_hwnd == 0 || f.window_hwnd == window_hwnd))
            .and_then(|f| find_in_frame(f, id, target))
            .or_else(|| {
                ring.iter()
                    .rev()
                    .filter(|f| window_hwnd == 0 || f.window_hwnd == window_hwnd)
                    .find_map(|f| find_in_frame(f, id, target))
            })
            .or_else(|| {
                hot_retained
                    .filter(|f| window_hwnd == 0 || f.window_hwnd == window_hwnd)
                    .and_then(|f| find_in_frame(f, id, target))
            })
    } else {
        ring.iter()
            .rev()
            .find_map(|f| find_in_frame(f, id, target))
            .or_else(|| hot_retained.and_then(|f| find_in_frame(f, id, target)))
    };

    let Some(matched) = matched else {
        return LiveRect::Untracked;
    };

    if matched.el.CurrentIsOffscreen().map(|b| b.as_bool()).unwrap_or(false) {
        return LiveRect::Stale;
    }
    let r = match matched.el.CurrentBoundingRectangle() {
        Ok(r) => r,
        Err(e) => {
            let _ = e.code().0 as u32 == UIA_E_ELEMENTNOTAVAILABLE;
            return LiveRect::Stale;
        }
    };
    let raw = Rect {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    };
    let scaled = apply_dpi_scale(&raw, matched.dpi_scale);
    let m = get_screen_metrics();
    let virt = Rect {
        x: m.virt_x,
        y: m.virt_y,
        w: m.virt_w,
        h: m.virt_h,
    };
    match clip_rect_to_viewport(&scaled, &matched.clip_rect, &virt) {
        Some(clipped) => LiveRect::Fresh(clipped),
        None => LiveRect::Stale,
    }
}

unsafe fn handle_uia_req(
    req: UiaReq,
    uia: &windows::core::Result<IUIAutomation>,
    cache_req: &Option<IUIAutomationCacheRequest>,
    conds: &Option<UiaConditions>,
    state: &AppState,
    retained: &mut VecDeque<RetainedFrame>,
    hot_retained: &Option<RetainedFrame>,
) {
    match req {
        UiaReq::PokeHot => {}
        UiaReq::Snapshot {
            hwnd,
            max_elements,
            budget_ms,
            generation,
            reply,
        } => {
            let epoch_before = state.current_dirty_epoch();
            let res = match (uia, cache_req) {
                (Ok(u), Some(cr)) => collect_snapshot(
                    u,
                    cr,
                    conds.as_ref(),
                    state,
                    hwnd,
                    max_elements,
                    budget_ms,
                    generation,
                    true,
                ),
                (Err(e), _) => Err(format!("IUIAutomation init failed: {e}")),
                (_, None) => Err("UIA cache request init failed".into()),
            };
            let out = res.map(|(snap, ret_elems)| {
                push_retained_frame(
                    retained,
                    RetainedFrame {
                        generation: snap.generation,
                        window_hwnd: snap.window_hwnd,
                        elems: ret_elems,
                    },
                );
                if max_elements >= 100 && epoch_before == state.current_dirty_epoch() {
                    state.store_hot_snapshot(epoch_before, snap.clone());
                }
                snap
            });
            let _ = reply.send(out);
        }
        UiaReq::Find {
            hwnd,
            query,
            role,
            budget_ms,
            generation,
            reply,
        } => {
            let res = match (uia, cache_req) {
                (Ok(u), Some(cr)) => collect_find(
                    u,
                    cr,
                    conds.as_ref(),
                    state,
                    hwnd,
                    &query,
                    role.as_deref(),
                    budget_ms,
                    generation,
                ),
                (Err(e), _) => Err(format!("IUIAutomation init failed: {e}")),
                (_, None) => Err("UIA cache request init failed".into()),
            };
            let out = res.map(|(snap, ret_elems)| {
                if !ret_elems.is_empty() {
                    push_retained_frame(
                        retained,
                        RetainedFrame {
                            generation: snap.generation,
                            window_hwnd: snap.window_hwnd,
                            elems: ret_elems,
                        },
                    );
                }
                snap
            });
            let _ = reply.send(out);
        }
        UiaReq::BgClick { x, y, reply } => {
            let res = match uia {
                Ok(u) => try_bg_click(u, x, y),
                Err(e) => Err(format!("UIA unavailable: {e}")),
            };
            let _ = reply.send(res);
        }
        UiaReq::BgSetValue { x, y, text, reply } => {
            let res = match uia {
                Ok(u) => try_bg_set_value(u, x, y, &text),
                Err(e) => Err(format!("UIA unavailable: {e}")),
            };
            let _ = reply.send(res);
        }
        UiaReq::BgScroll {
            x,
            y,
            dx,
            dy,
            reply,
        } => {
            let res = match uia {
                Ok(u) => try_bg_scroll(u, x, y, dx, dy),
                Err(e) => Err(format!("UIA unavailable: {e}")),
            };
            let _ = reply.send(res);
        }
        UiaReq::ReadControlState { x, y, reply } => {
            let res = match uia {
                Ok(u) => read_control_state_at(u, x, y),
                Err(_) => None,
            };
            let _ = reply.send(res);
        }
        UiaReq::LiveRectForRef {
            generation,
            window_hwnd,
            id,
            target,
            reply,
        } => {
            let res = resolve_live_rect(
                retained,
                hot_retained.as_ref(),
                generation,
                window_hwnd,
                id,
                target.as_ref(),
            );
            let _ = reply.send(res);
        }
    }
}

unsafe fn build_cache_request(
    uia: &IUIAutomation,
) -> windows::core::Result<IUIAutomationCacheRequest> {
    let cr = uia.CreateCacheRequest()?;
    cr.AddProperty(UIA_ControlTypePropertyId)?;
    cr.AddProperty(UIA_NamePropertyId)?;
    cr.AddProperty(UIA_AutomationIdPropertyId)?;
    cr.AddProperty(UIA_BoundingRectanglePropertyId)?;
    cr.AddProperty(UIA_IsEnabledPropertyId)?;
    cr.AddProperty(UIA_IsOffscreenPropertyId)?;
    cr.AddProperty(UIA_IsPasswordPropertyId)?;
    cr.AddProperty(UIA_ValueValuePropertyId)?;
    cr.AddProperty(UIA_LegacyIAccessibleNamePropertyId)?;
    cr.AddProperty(UIA_LegacyIAccessibleValuePropertyId)?;
    cr.AddProperty(UIA_LiveSettingPropertyId)?;
    cr.SetTreeScope(TreeScope_Element)?;
    Ok(cr)
}

unsafe fn build_conditions(uia: &IUIAutomation) -> windows::core::Result<UiaConditions> {
    let mut type_conds: Vec<Option<IUIAutomationCondition>> =
        Vec::with_capacity(INTERACTIVE_TYPES.len());
    for ct in INTERACTIVE_TYPES {
        let v = VARIANT::from(ct.0);
        type_conds.push(Some(uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &v)?));
    }
    let or_types = uia.CreateOrConditionFromNativeArray(&type_conds)?;
    let not_offscreen =
        uia.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false))?;
    let is_control =
        uia.CreatePropertyCondition(UIA_IsControlElementPropertyId, &VARIANT::from(true))?;
    let visible_ctrl = uia.CreateAndCondition(&not_offscreen, &is_control)?;
    let interactive = uia.CreateAndCondition(&or_types, &visible_ctrl)?;
    let doc_type = uia.CreatePropertyCondition(
        UIA_ControlTypePropertyId,
        &VARIANT::from(UIA_DocumentControlTypeId.0),
    )?;
    let document = uia.CreateAndCondition(&doc_type, &not_offscreen)?;

    let obs = (|| -> Option<IUIAutomationCondition> {
        let mut obs_parts: Vec<Option<IUIAutomationCondition>> = Vec::with_capacity(5);
        for ct in [
            UIA_TextControlTypeId,
            UIA_StatusBarControlTypeId,
            UIA_ToolTipControlTypeId,
        ] {
            obs_parts.push(Some(
                uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(ct.0))
                    .ok()?,
            ));
        }
        if let Ok(polite) =
            uia.CreatePropertyCondition(UIA_LiveSettingPropertyId, &VARIANT::from(1i32))
        {
            obs_parts.push(Some(polite));
        }
        if let Ok(assertive) =
            uia.CreatePropertyCondition(UIA_LiveSettingPropertyId, &VARIANT::from(2i32))
        {
            obs_parts.push(Some(assertive));
        }
        let or_obs = uia.CreateOrConditionFromNativeArray(&obs_parts).ok()?;
        uia.CreateAndCondition(&or_obs, &not_offscreen).ok()
    })();

    Ok(UiaConditions {
        interactive,
        document,
        not_offscreen,
        is_control,
        obs,
    })
}

fn control_type_label(ct: i32) -> Option<&'static str> {
    match ct {
        x if x == UIA_ButtonControlTypeId.0 => Some("Button"),
        x if x == UIA_EditControlTypeId.0 => Some("Edit"),
        x if x == UIA_HyperlinkControlTypeId.0 => Some("Hyperlink"),
        x if x == UIA_MenuItemControlTypeId.0 => Some("MenuItem"),
        x if x == UIA_TabItemControlTypeId.0 => Some("TabItem"),
        x if x == UIA_CheckBoxControlTypeId.0 => Some("CheckBox"),
        x if x == UIA_RadioButtonControlTypeId.0 => Some("RadioButton"),
        x if x == UIA_ComboBoxControlTypeId.0 => Some("ComboBox"),
        x if x == UIA_ListItemControlTypeId.0 => Some("ListItem"),
        x if x == UIA_TreeItemControlTypeId.0 => Some("TreeItem"),
        x if x == UIA_SliderControlTypeId.0 => Some("Slider"),
        x if x == UIA_SplitButtonControlTypeId.0 => Some("SplitButton"),
        x if x == UIA_DocumentControlTypeId.0 => Some("Document"),
        x if x == UIA_DataItemControlTypeId.0 => Some("DataItem"),
        x if x == UIA_CustomControlTypeId.0 => Some("Custom"),
        _ => None,
    }
}

fn any_control_type_label(ct: i32) -> &'static str {
    if let Some(lbl) = control_type_label(ct) {
        return lbl;
    }
    match ct {
        x if x == UIA_TextControlTypeId.0 => "Text",
        x if x == UIA_StatusBarControlTypeId.0 => "StatusBar",
        x if x == UIA_ToolTipControlTypeId.0 => "ToolTip",
        x if x == UIA_MenuControlTypeId.0 => "Menu",
        x if x == UIA_GroupControlTypeId.0 => "Group",
        x if x == UIA_PaneControlTypeId.0 => "Pane",
        x if x == UIA_WindowControlTypeId.0 => "Window",
        _ => "Other",
    }
}

fn role_to_control_type(role: &str) -> Option<UIA_CONTROLTYPE_ID> {
    match role.to_lowercase().as_str() {
        "button" | "btn" => Some(UIA_ButtonControlTypeId),
        "edit" | "input" | "textbox" => Some(UIA_EditControlTypeId),
        "hyperlink" | "link" => Some(UIA_HyperlinkControlTypeId),
        "menuitem" | "menu" => Some(UIA_MenuItemControlTypeId),
        "tabitem" | "tab" => Some(UIA_TabItemControlTypeId),
        "checkbox" | "check" => Some(UIA_CheckBoxControlTypeId),
        "radiobutton" | "radio" => Some(UIA_RadioButtonControlTypeId),
        "combobox" | "combo" | "select" => Some(UIA_ComboBoxControlTypeId),
        "listitem" => Some(UIA_ListItemControlTypeId),
        "treeitem" => Some(UIA_TreeItemControlTypeId),
        "slider" => Some(UIA_SliderControlTypeId),
        "splitbutton" => Some(UIA_SplitButtonControlTypeId),
        "document" | "doc" => Some(UIA_DocumentControlTypeId),
        "dataitem" => Some(UIA_DataItemControlTypeId),
        "custom" => Some(UIA_CustomControlTypeId),
        _ => None,
    }
}

pub(crate) fn is_browser_exe(exe: &str) -> bool {
    let lower = exe.to_lowercase();
    matches!(
        lower.as_str(),
        "zen.exe"
            | "chrome.exe"
            | "msedge.exe"
            | "brave.exe"
            | "firefox.exe"
            | "vivaldi.exe"
            | "opera.exe"
            | "arc.exe"
    )
}

pub(crate) fn is_web_class(cls: &str) -> bool {
    cls.starts_with("Chrome_WidgetWin_")
        || cls == "MozillaWindowClass"
        || cls == "Chrome_RenderWidgetHostHWND"
}

unsafe fn has_child_web_renderer(top_hwnd: HWND) -> bool {
    unsafe extern "system" fn enum_child(ch: HWND, lparam: LPARAM) -> BOOL {
        let found = &mut *(lparam.0 as *mut bool);
        if window_class_name(ch) == "Chrome_RenderWidgetHostHWND" {
            *found = true;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut found = false;
    let _ = EnumChildWindows(
        top_hwnd,
        Some(enum_child),
        LPARAM(&mut found as *mut bool as isize),
    );
    found
}

pub(crate) unsafe fn is_web_host_window(hwnd: HWND, exe: &str) -> bool {
    if is_browser_exe(exe) {
        return true;
    }
    let cls = window_class_name(hwnd);
    is_web_class(&cls) || has_child_web_renderer(hwnd)
}

pub(crate) fn classify_popup_kind(
    cls: &str,
    rect: &Rect,
    virt: &Rect,
    same_pid: bool,
    owned_by_main: bool,
    is_gti_capture: bool,
    style: u32,
    ex_style: u32,
) -> Option<&'static str> {
    if rect.w < 24 || rect.h < 20 || rect.w > virt.w || rect.h > virt.h {
        return None;
    }
    let ix0 = rect.x.max(virt.x);
    let iy0 = rect.y.max(virt.y);
    let ix1 = rect.x.saturating_add(rect.w).min(virt.x.saturating_add(virt.w));
    let iy1 = rect.y.saturating_add(rect.h).min(virt.y.saturating_add(virt.h));
    if ix1 <= ix0 || iy1 <= iy0 {
        return None;
    }
    let is_popup_style = (style & WS_POPUP.0) != 0
        || (ex_style & (WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0;

    if cls == "#32768" || cls == "MenuSite" {
        Some("win32_menu")
    } else if owned_by_main || (same_pid && cls == "#32770") {
        Some("owned_dialog")
    } else if (same_pid && is_popup_style && (rect.w < 1400 || rect.h < 950))
        || is_gti_capture
        || cls == "Microsoft.UI.Content.PopupWindowSiteBridge"
        || (cls.starts_with("HwndWrapper[") && is_popup_style && same_pid)
    {
        Some("app_popup")
    } else if (cls == "Windows.UI.Core.CoreWindow" || cls == "XamlExplorerHostIslandWindow")
        && (ex_style & WS_EX_TOPMOST.0) != 0
        && rect.w <= 520
        && rect.h <= 360
    {
        Some("system_toast")
    } else {
        None
    }
}

/// Discovers top-level transient popups (`#32768` menus, owned/`#32770` dialogs, same-PID
/// `WS_POPUP`/WinUI3/WPF/Qt/Gecko/Chromium popups, and system toasts) in top-to-bottom Z-order.
pub unsafe fn discover_popup_roots(
    main_hwnd: HWND,
    main_pid: u32,
    virt: &Rect,
) -> Vec<PopupRoot> {
    let main_tid = if !main_hwnd.0.is_null() {
        GetWindowThreadProcessId(main_hwnd, None)
    } else {
        0
    };
    let mut gti = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if main_tid != 0 {
        let _ = GetGUIThreadInfo(main_tid, &mut gti);
    }

    struct EnumCtx {
        main_hwnd: HWND,
        main_pid: u32,
        gti_capture: HWND,
        virt: Rect,
        seen_main: bool,
        out: Vec<PopupRoot>,
    }

    unsafe extern "system" fn enum_popups(h: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut EnumCtx);
        if h == ctx.main_hwnd {
            ctx.seen_main = true;
            return BOOL(1);
        }
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() || is_overlay_hwnd(h) {
            return BOOL(1);
        }
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return BOOL(1);
        }

        let mut r = RECT::default();
        if GetWindowRect(h, &mut r).is_err() {
            return BOOL(1);
        }
        let rect = Rect {
            x: r.left,
            y: r.top,
            w: r.right - r.left,
            h: r.bottom - r.top,
        };
        let cls = window_class_name(h);
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let owner = GetWindow(h, GW_OWNER).unwrap_or_default();
        let style = GetWindowLongW(h, GWL_STYLE) as u32;
        let ex_style = GetWindowLongW(h, GWL_EXSTYLE) as u32;

        let owned_by_main = !ctx.main_hwnd.0.is_null() && owner == ctx.main_hwnd;
        if let Some(kind) = classify_popup_kind(
            &cls,
            &rect,
            &ctx.virt,
            ctx.main_pid != 0 && pid == ctx.main_pid,
            owned_by_main,
            !ctx.gti_capture.0.is_null() && h == ctx.gti_capture,
            style,
            ex_style,
        ) {
            if ctx.seen_main
                && kind == "app_popup"
                && !owned_by_main
                && (ex_style & WS_EX_TOPMOST.0) == 0
            {
                return BOOL(1);
            }
            ctx.out.push(PopupRoot {
                hwnd: h,
                class_name: cls,
                rect,
                kind,
            });
        }
        BOOL(1)
    }

    let mut ctx = EnumCtx {
        main_hwnd,
        main_pid,
        gti_capture: gti.hwndCapture,
        virt: virt.clone(),
        seen_main: false,
        out: Vec::new(),
    };
    let _ = EnumWindows(Some(enum_popups), LPARAM(&mut ctx as *mut EnumCtx as isize));
    ctx.out.truncate(MAX_POPUP_ROOTS);
    ctx.out
}

pub(crate) fn compute_dpi_scale(uia_root: &Rect, win_rect: &Rect) -> Option<DpiScale> {
    if uia_root.w <= 100 || win_rect.w <= 100 {
        return None;
    }
    let ratio = (win_rect.w as f32) / (uia_root.w as f32);
    if !ratio.is_finite() || (ratio - 1.0).abs() <= 0.08 || !(0.25..=4.0).contains(&ratio) {
        return None;
    }
    Some(DpiScale {
        uia_x: uia_root.x,
        uia_y: uia_root.y,
        win_x: win_rect.x,
        win_y: win_rect.y,
        ratio,
    })
}

pub(crate) fn apply_dpi_scale(raw: &Rect, scale: Option<DpiScale>) -> Rect {
    let Some(s) = scale else {
        return raw.clone();
    };
    Rect {
        x: s.win_x + ((raw.x - s.uia_x) as f32 * s.ratio).round() as i32,
        y: s.win_y + ((raw.y - s.uia_y) as f32 * s.ratio).round() as i32,
        w: ((raw.w as f32) * s.ratio).round().max(1.0) as i32,
        h: ((raw.h as f32) * s.ratio).round().max(1.0) as i32,
    }
}

unsafe fn root_dpi_scale(root: &IUIAutomationElement, win_rect: &Rect) -> Option<DpiScale> {
    let r = root.CachedBoundingRectangle().ok()?;
    let uia_rect = Rect {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    };
    compute_dpi_scale(&uia_rect, win_rect)
}

fn is_readout_automation_id(aid: &str) -> bool {
    let lower = aid.to_lowercase();
    [
        "result",
        "status",
        "error",
        "toast",
        "notification",
        "alert",
        "warning",
        "message",
        "calc",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

pub(crate) fn should_keep_observation(
    role: &str,
    aid: &str,
    live_setting: i32,
    in_dialog_or_toast: bool,
    text: &str,
) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    if live_setting == 1 || live_setting == 2 {
        return true;
    }
    if role == "StatusBar" || role == "ToolTip" {
        return true;
    }
    if in_dialog_or_toast && role == "Text" {
        return true;
    }
    role == "Text" && is_readout_automation_id(aid)
}

pub(crate) fn format_observation(
    role: &str,
    aid: &str,
    live_setting: i32,
    in_dialog: bool,
    text: &str,
) -> String {
    let clean = truncate_chars(text.trim(), 100);
    let label = if live_setting == 1 || live_setting == 2 {
        "Live"
    } else if in_dialog && role == "Text" {
        "Dialog"
    } else {
        role
    };
    if !aid.is_empty() && is_readout_automation_id(aid) {
        format!("[{label} aid=\"{}\"] \"{clean}\"", truncate_chars(aid, 32))
    } else {
        format!("[{label}] \"{clean}\"")
    }
}

pub(crate) fn push_observation(obs: &mut Vec<String>, candidate: String) {
    if obs.len() >= MAX_OBSERVATIONS || candidate.is_empty() {
        return;
    }
    if !obs.iter().any(|existing| existing == &candidate) {
        obs.push(candidate);
    }
}

/// Hard viewport intersection clip (`win_rect ± 6px` & virtual desktop) requiring `>= 35%`
/// visible overlap height (`(iy1 - iy0) * 100 >= raw.h.min(48) * 35`).
/// Eliminates scrolled-out Qt/Telegram rows that would otherwise clamp onto titlebars.
pub(crate) fn clip_rect_to_viewport(rect: &Rect, win_rect: &Rect, virt: &Rect) -> Option<Rect> {
    if rect.w < 4 || rect.h < 4 || rect.w >= 5000 || rect.h >= 3000 {
        return None;
    }
    let (mut ix0, mut iy0, mut ix1, mut iy1) = (
        rect.x.max(virt.x),
        rect.y.max(virt.y),
        rect.x.saturating_add(rect.w).min(virt.x.saturating_add(virt.w)),
        rect.y.saturating_add(rect.h).min(virt.y.saturating_add(virt.h)),
    );
    if win_rect.is_valid() {
        ix0 = ix0.max(win_rect.x - 6);
        iy0 = iy0.max(win_rect.y - 6);
        ix1 = ix1.min(win_rect.x.saturating_add(win_rect.w) + 6);
        iy1 = iy1.min(win_rect.y.saturating_add(win_rect.h) + 6);
    }
    let vis_w = ix1 - ix0;
    let vis_h = iy1 - iy0;
    if vis_w < 4 || vis_h < 4 {
        return None;
    }
    if (vis_h as i64) * 100 < (rect.h.min(48) as i64) * 35 {
        return None;
    }
    Some(Rect {
        x: ix0,
        y: iy0,
        w: vis_w,
        h: vis_h,
    })
}

#[derive(Default)]
struct CollectorState {
    elements: Vec<UiElement>,
    retained: Vec<RetainedElem>,
    seen_merge_rects: HashMap<(i32, i32, i32, i32), usize>,
    data_item_count: usize,
    has_document: bool,
    next_id: u32,
}

impl CollectorState {
    fn new(cap: usize) -> Self {
        Self {
            elements: Vec::with_capacity(cap.min(200)),
            retained: Vec::new(),
            seen_merge_rects: HashMap::new(),
            data_item_count: 0,
            has_document: false,
            next_id: 1,
        }
    }

    #[cfg(test)]
    fn push_or_merge(&mut self, el: UiElement, max_elements: usize) -> bool {
        let clip = el.rect.clone();
        self.push_or_merge_com(el, max_elements, None, None, &clip)
    }

    fn push_or_merge_com(
        &mut self,
        mut el: UiElement,
        max_elements: usize,
        com: Option<&IUIAutomationElement>,
        dpi_scale: Option<DpiScale>,
        clip_rect: &Rect,
    ) -> bool {
        if (el.role == "Document" || el.role.ends_with(":Document"))
            && el.rect.w >= 200
            && el.rect.h >= 150
        {
            self.has_document = true;
        }
        let base_role = el.role.rsplit(':').next().unwrap_or(el.role.as_str());
        let is_mergeable = base_role == "DataItem" || base_role == "Custom";
        if is_mergeable {
            let key = (
                el.rect.x >> 2,
                el.rect.y >> 2,
                el.rect.w >> 2,
                el.rect.h >> 2,
            );
            if let Some(&idx) = self.seen_merge_rects.get(&key) {
                if !el.name.is_empty() {
                    let target = &mut self.elements[idx];
                    if !target.name.contains(&el.name) {
                        let combined = if target.name.is_empty() {
                            el.name
                        } else {
                            format!("{} · {}", target.name, el.name)
                        };
                        target.name = truncate_chars(&combined, 90);
                        if let Some(re) = self.retained.iter_mut().find(|r| r.id == target.id) {
                            re.name = target.name.clone();
                        }
                    }
                }
                return true;
            }
            if base_role == "DataItem" && self.data_item_count >= MAX_DATA_ITEMS {
                return false;
            }
        }

        if self.elements.len() >= max_elements {
            return false;
        }

        let idx = self.elements.len();
        el.id = self.next_id;
        self.next_id += 1;
        if is_mergeable {
            let key = (
                el.rect.x >> 2,
                el.rect.y >> 2,
                el.rect.w >> 2,
                el.rect.h >> 2,
            );
            self.seen_merge_rects.insert(key, idx);
            if base_role == "DataItem" {
                self.data_item_count += 1;
            }
        }
        if let Some(node) = com {
            self.retained.push(RetainedElem {
                id: el.id,
                hwnd: el.hwnd,
                role: el.role.clone(),
                automation_id: el.automation_id.clone(),
                name: el.name.clone(),
                rect_hint: el.rect.clone(),
                clip_rect: clip_rect.clone(),
                dpi_scale,
                el: node.clone(),
            });
        }
        self.elements.push(el);
        true
    }
}

unsafe fn cached_bstr_prop(node: &IUIAutomationElement, prop_id: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID) -> Option<String> {
    let v = node.GetCachedPropertyValue(prop_id).ok()?;
    let b = BSTR::try_from(&v).ok()?;
    let s = b.to_string().trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

unsafe fn extract_element(
    node: &IUIAutomationElement,
    hwnd_val: isize,
    win_rect: &Rect,
    virt: &Rect,
    dpi_scale: Option<DpiScale>,
    role_prefix: &str,
) -> Option<UiElement> {
    let ct = node.CachedControlType().map(|c| c.0).unwrap_or(0);
    let base_role = control_type_label(ct)?;
    if node.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false) {
        return None;
    }
    let r = node.CachedBoundingRectangle().ok()?;
    let raw_rect = Rect {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    };
    let scaled_rect = apply_dpi_scale(&raw_rect, dpi_scale);
    let rect = clip_rect_to_viewport(&scaled_rect, win_rect, virt)?;

    let mut name = node
        .CachedName()
        .map(|b| b.to_string().trim().to_string())
        .unwrap_or_default();
    if name.is_empty() {
        if let Some(leg_name) = cached_bstr_prop(node, UIA_LegacyIAccessibleNamePropertyId) {
            name = leg_name;
        }
    }
    let auto_id = node
        .CachedAutomationId()
        .map(|b| b.to_string().trim().to_string())
        .unwrap_or_default();
    let enabled = node.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
    let is_pw = node.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(false);

    let keep = if base_role == "Custom" || base_role == "DataItem" {
        !name.is_empty()
    } else if base_role == "Edit" || base_role == "Document" || base_role == "ComboBox" {
        true
    } else {
        !name.is_empty() || !auto_id.is_empty()
    };
    if !keep {
        return None;
    }

    let value = if is_pw {
        Some("[PASSWORD]".to_string())
    } else if base_role == "Edit" || base_role == "ComboBox" {
        cached_bstr_prop(node, UIA_ValueValuePropertyId)
            .or_else(|| cached_bstr_prop(node, UIA_LegacyIAccessibleValuePropertyId))
            .map(|s| truncate_chars(&s, 80))
    } else {
        None
    };

    let role = if role_prefix.is_empty() {
        base_role.to_string()
    } else {
        format!("{role_prefix}{base_role}")
    };

    Some(UiElement {
        id: 0,
        role,
        name: truncate_chars(&name, 80),
        value,
        automation_id: truncate_chars(&auto_id, 48),
        rect,
        enabled,
        hwnd: hwnd_val,
    })
}

fn is_opaque_result(elements: &[UiElement], win_rect: &Rect) -> bool {
    if win_rect.w <= 200 || win_rect.h <= 200 {
        return false;
    }
    elements.is_empty() || (elements.len() == 1 && elements[0].role == "Document")
}

unsafe fn find_primary_document(
    root: &IUIAutomationElement,
    cr: &IUIAutomationCacheRequest,
    conds: &UiaConditions,
    win_rect: &Rect,
    virt: &Rect,
    dpi_scale: Option<DpiScale>,
) -> Option<(IUIAutomationElement, Rect)> {
    let docs = root
        .FindAllBuildCache(TreeScope_Descendants, &conds.document, cr)
        .ok()?;
    let len = docs.Length().ok()?;
    let mut best: Option<(i64, IUIAutomationElement, Rect)> = None;
    for i in 0..len.min(32) {
        let Ok(el) = docs.GetElement(i) else { continue };
        let Ok(r) = el.CachedBoundingRectangle() else { continue };
        let raw = Rect {
            x: r.left,
            y: r.top,
            w: r.right - r.left,
            h: r.bottom - r.top,
        };
        let scaled = apply_dpi_scale(&raw, dpi_scale);
        let Some(clipped) = clip_rect_to_viewport(&scaled, win_rect, virt) else {
            continue;
        };
        if clipped.w < 300 || clipped.h < 200 {
            continue;
        }
        let area = clipped.w as i64 * clipped.h as i64;
        if best.as_ref().is_none_or(|(a, _, _)| area > *a) {
            best = Some((area, el, clipped));
        }
    }
    best.map(|(_, el, r)| (el, r))
}

unsafe fn collect_observations_from_root(
    root: &IUIAutomationElement,
    cr: &IUIAutomationCacheRequest,
    obs_cond: &IUIAutomationCondition,
    in_dialog_or_toast: bool,
    is_dialog: bool,
    scan_limit: usize,
    budget: Duration,
    obs: &mut Vec<String>,
) {
    if obs.len() >= MAX_OBSERVATIONS {
        return;
    }
    let t0 = Instant::now();
    let Ok(arr) = root.FindAllBuildCache(TreeScope_Descendants, obs_cond, cr) else {
        return;
    };
    let len = arr.Length().unwrap_or(0).max(0) as usize;
    for i in 0..len.min(scan_limit) {
        if obs.len() >= MAX_OBSERVATIONS || t0.elapsed() >= budget {
            break;
        }
        let Ok(node) = arr.GetElement(i as i32) else {
            continue;
        };
        if node.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false) {
            continue;
        }
        let ct = node.CachedControlType().map(|c| c.0).unwrap_or(0);
        let role = any_control_type_label(ct);
        let live_setting = node
            .GetCachedPropertyValue(UIA_LiveSettingPropertyId)
            .ok()
            .and_then(|v| i32::try_from(&v).ok())
            .unwrap_or(0);
        let aid = node
            .CachedAutomationId()
            .map(|b| b.to_string().trim().to_string())
            .unwrap_or_default();
        let mut text = node
            .CachedName()
            .map(|b| b.to_string().trim().to_string())
            .unwrap_or_default();
        if text.is_empty() {
            if let Some(leg_name) = cached_bstr_prop(&node, UIA_LegacyIAccessibleNamePropertyId) {
                text = leg_name;
            }
        }
        if should_keep_observation(role, &aid, live_setting, in_dialog_or_toast, &text) {
            push_observation(
                obs,
                format_observation(role, &aid, live_setting, is_dialog, &text),
            );
        }
    }
}

unsafe fn collect_browser_chrome_shallow(
    uia: &IUIAutomation,
    cr: &IUIAutomationCacheRequest,
    root: &IUIAutomationElement,
    hwnd_val: isize,
    win_rect: &Rect,
    virt: &Rect,
    dpi_scale: Option<DpiScale>,
    chrome_cap: usize,
    deadline: Duration,
    col: &mut CollectorState,
) {
    let Ok(walker) = uia.ControlViewWalker() else {
        return;
    };
    let t0 = Instant::now();
    let mut queue: VecDeque<(IUIAutomationElement, u8)> = VecDeque::with_capacity(64);
    queue.push_back((root.clone(), 0));
    let mut tabs_kept = 0usize;
    let mut menus_kept = 0usize;
    let mut visited = 0usize;

    while let Some((node, depth)) = queue.pop_front() {
        if visited >= 350 || col.elements.len() >= chrome_cap || t0.elapsed() >= deadline {
            break;
        }
        visited += 1;

        let ct = if depth > 0 {
            node.CachedControlType().map(|c| c.0).unwrap_or(0)
        } else {
            0
        };
        // Never descend into web [Document] during stage-1 chrome sweep.
        if ct == UIA_DocumentControlTypeId.0 {
            col.has_document = true;
            continue;
        }

        if depth > 0 {
            if let Some(el) = extract_element(&node, hwnd_val, win_rect, virt, dpi_scale, "") {
                let skip = (el.role == "TabItem" && tabs_kept >= MAX_BROWSER_TABS)
                    || (el.role == "MenuItem" && menus_kept >= MAX_BROWSER_MENU_ITEMS);
                if !skip {
                    let is_tab = el.role == "TabItem";
                    let is_menu = el.role == "MenuItem";
                    if col.push_or_merge_com(el, chrome_cap, Some(&node), dpi_scale, win_rect) {
                        if is_tab {
                            tabs_kept += 1;
                        } else if is_menu {
                            menus_kept += 1;
                        }
                    }
                }
            }
        }

        if depth < 6 {
            if let Ok(mut child) = walker.GetFirstChildElementBuildCache(&node, cr) {
                let mut sibs = 0usize;
                loop {
                    queue.push_back((child.clone(), depth + 1));
                    sibs += 1;
                    if sibs >= 48 || t0.elapsed() >= deadline {
                        break;
                    }
                    match walker.GetNextSiblingElementBuildCache(&child, cr) {
                        Ok(next) => child = next,
                        Err(_) => break,
                    }
                }
            }
        }
    }
}

unsafe fn collect_bulk_from_element(
    target: &IUIAutomationElement,
    cond: &IUIAutomationCondition,
    cr: &IUIAutomationCacheRequest,
    hwnd_val: isize,
    win_rect: &Rect,
    virt: &Rect,
    dpi_scale: Option<DpiScale>,
    role_prefix: &str,
    max_elements: usize,
    deadline: Duration,
    t_start: Instant,
    col: &mut CollectorState,
) -> Result<bool, ()> {
    let arr = target
        .FindAllBuildCache(TreeScope_Descendants, cond, cr)
        .map_err(|_| ())?;
    let len = arr.Length().map_err(|_| ())?.max(0) as usize;
    let mut complete = true;
    for i in 0..len {
        if col.elements.len() >= max_elements || t_start.elapsed() >= deadline {
            complete = false;
            break;
        }
        let Ok(node) = arr.GetElement(i as i32) else {
            continue;
        };
        if let Some(el) = extract_element(&node, hwnd_val, win_rect, virt, dpi_scale, role_prefix) {
            let _ = col.push_or_merge_com(el, max_elements, Some(&node), dpi_scale, win_rect);
        }
    }
    Ok(complete)
}

unsafe fn collect_bfs_fallback(
    uia: &IUIAutomation,
    cr: &IUIAutomationCacheRequest,
    root: &IUIAutomationElement,
    hwnd_val: isize,
    win_rect: &Rect,
    virt: &Rect,
    dpi_scale: Option<DpiScale>,
    role_prefix: &str,
    max_elements: usize,
    deadline: Duration,
    t_start: Instant,
    col: &mut CollectorState,
) -> bool {
    let Ok(walker) = uia.ControlViewWalker() else {
        return false;
    };
    let mut queue: VecDeque<(IUIAutomationElement, u8)> = VecDeque::with_capacity(256);
    queue.push_back((root.clone(), 0));
    let mut visited = 0usize;
    let mut complete = true;

    while let Some((node, depth)) = queue.pop_front() {
        if visited >= 1400 || col.elements.len() >= max_elements || t_start.elapsed() >= deadline {
            complete = false;
            break;
        }
        visited += 1;

        if depth > 0 {
            if let Some(el) =
                extract_element(&node, hwnd_val, win_rect, virt, dpi_scale, role_prefix)
            {
                let _ = col.push_or_merge_com(el, max_elements, Some(&node), dpi_scale, win_rect);
            }
        }

        if depth < 14 {
            if let Ok(mut child) = walker.GetFirstChildElementBuildCache(&node, cr) {
                let mut sibs = 0usize;
                loop {
                    queue.push_back((child.clone(), depth + 1));
                    sibs += 1;
                    if sibs >= 120 || t_start.elapsed() >= deadline {
                        complete = false;
                        break;
                    }
                    match walker.GetNextSiblingElementBuildCache(&child, cr) {
                        Ok(next) => child = next,
                        Err(_) => break,
                    }
                }
            }
        }
    }
    complete
}

fn is_top_app_frame_host(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    if window_class_name(hwnd) == "ApplicationFrameWindow" {
        return true;
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        process_exe_name(pid)
            .is_some_and(|e| e.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
    }
}

struct SnapshotPassOut {
    snap: UiSnapshot,
    retained: Vec<RetainedElem>,
    main_elem_count: usize,
    main_has_only_document: bool,
    is_web_host: bool,
}

unsafe fn collect_snapshot(
    uia: &IUIAutomation,
    cr: &IUIAutomationCacheRequest,
    conds: Option<&UiaConditions>,
    state: &AppState,
    hwnd_val: isize,
    max_elements: usize,
    budget_ms: u64,
    generation: u64,
    allow_lazy_retry: bool,
) -> Result<(UiSnapshot, Vec<RetainedElem>), String> {
    let t_total = Instant::now();
    let hwnd = if hwnd_val != 0 {
        HWND(hwnd_val as *mut c_void)
    } else {
        GetForegroundWindow()
    };
    if hwnd.0.is_null() {
        return Err("No active foreground window".into());
    }

    let top_is_afh = is_top_app_frame_host(hwnd);
    let win_info = window_info_from_hwnd(hwnd, hwnd).unwrap_or(WindowInfo {
        hwnd: hwnd.0 as isize,
        pid: 0,
        exe: String::new(),
        title: String::new(),
        rect: Rect { x: 0, y: 0, w: 0, h: 0 },
        is_foreground: true,
        is_minimized: false,
    });
    let m = get_screen_metrics();
    let virt = Rect {
        x: m.virt_x,
        y: m.virt_y,
        w: m.virt_w,
        h: m.virt_h,
    };

    let mut pass = collect_snapshot_pass(
        uia,
        cr,
        conds,
        hwnd,
        &win_info,
        &virt,
        max_elements,
        budget_ms,
        generation,
    )?;

    let main_opaque = if win_info.rect.w > 200 && win_info.rect.h > 200 {
        pass.main_elem_count == 0 || (pass.main_elem_count == 1 && pass.main_has_only_document)
    } else {
        false
    };
    let mut is_web_like = pass.is_web_host || pass.snap.has_document;

    if main_opaque {
        let already_opaque = state.is_pid_opaque(win_info.pid, OPAQUE_TTL_SECS);
        let already_lazy_web = is_lazy_web_pid(win_info.pid, LAZY_WEB_TTL_SECS);
        let should_retry = allow_lazy_retry
            && !win_info.title.is_empty()
            && if is_web_like {
                !already_lazy_web
            } else {
                !already_opaque
            };
        if should_retry {
            // Wake child Chrome_RenderWidgetHostHWND / Gecko compositor directly before retry.
            let found_web_host = wake_renderer_accessibility_with_uia(hwnd, Some(uia));
            is_web_like |= found_web_host;
            precise_sleep_ms(if is_web_like { 110 } else { 60 });
            if let Ok(retry) = collect_snapshot_pass(
                uia,
                cr,
                conds,
                hwnd,
                &win_info,
                &virt,
                max_elements,
                300,
                generation,
            ) {
                is_web_like |= retry.is_web_host || retry.snap.has_document;
                pass = retry;
            }
        }
        let still_main_opaque = if win_info.rect.w > 200 && win_info.rect.h > 200 {
            pass.main_elem_count == 0 || (pass.main_elem_count == 1 && pass.main_has_only_document)
        } else {
            false
        };
        if still_main_opaque {
            if is_web_like {
                // Never blacklist web/Electron/CEF PIDs with a [Document] or Chrome_RenderWidgetHostHWND.
                mark_lazy_web_pid(win_info.pid);
                state.clear_pid_opaque(win_info.pid);
            } else if !top_is_afh {
                state.mark_pid_opaque(win_info.pid);
            }
            pass.snap.is_opaque_uia = is_opaque_result(&pass.snap.elements, &win_info.rect);
        } else {
            clear_lazy_web_pid(win_info.pid);
            state.clear_pid_opaque(win_info.pid);
            pass.snap.is_opaque_uia = false;
        }
    } else if pass.main_elem_count > 1 || (pass.main_elem_count == 1 && !pass.main_has_only_document)
    {
        clear_lazy_web_pid(win_info.pid);
        state.clear_pid_opaque(win_info.pid);
    }

    pass.snap.elapsed_ms = t_total.elapsed().as_millis();
    Ok((pass.snap, pass.retained))
}

unsafe fn collect_snapshot_pass(
    uia: &IUIAutomation,
    cr: &IUIAutomationCacheRequest,
    conds: Option<&UiaConditions>,
    hwnd: HWND,
    win_info: &WindowInfo,
    virt: &Rect,
    max_elements: usize,
    budget_ms: u64,
    generation: u64,
) -> Result<SnapshotPassOut, String> {
    let deadline = Duration::from_millis(budget_ms.clamp(40, 2000));
    let t_walk = Instant::now();
    let mut col = CollectorState::new(max_elements);
    let mut observations: Vec<String> = Vec::new();

    // 1. Discover and walk transient popups/menus/dialogs/toasts FIRST with popup-scoped clipping.
    let popup_roots = discover_popup_roots(hwnd, win_info.pid, virt);
    let popups: Vec<PopupSummary> = popup_roots
        .iter()
        .map(|p| PopupSummary {
            hwnd: p.hwnd.0 as isize,
            class_name: p.class_name.clone(),
            kind: p.kind.to_string(),
            rect: p.rect.clone(),
        })
        .collect();

    let popup_cap = MAX_POPUP_ELEMENTS.min(max_elements);
    for p in &popup_roots {
        if col.elements.len() >= popup_cap || t_walk.elapsed() >= deadline {
            break;
        }
        let Ok(p_root) = uia.ElementFromHandleBuildCache(p.hwnd, cr) else {
            continue;
        };
        let p_dpi = root_dpi_scale(&p_root, &p.rect);
        // Expanded by ±2px so clip_rect_to_viewport's built-in ±6px yields popup.rect ±8px.
        let p_clip = Rect {
            x: p.rect.x - 2,
            y: p.rect.y - 2,
            w: p.rect.w + 4,
            h: p.rect.h + 4,
        };
        let role_prefix = if p.kind == "owned_dialog" {
            "Modal:"
        } else {
            "Popup:"
        };
        let p_budget = Duration::from_millis(30).min(deadline.saturating_sub(t_walk.elapsed()));
        let p_start = Instant::now();
        if let Some(c) = conds {
            if collect_bulk_from_element(
                &p_root,
                &c.interactive,
                cr,
                p.hwnd.0 as isize,
                &p_clip,
                virt,
                p_dpi,
                role_prefix,
                popup_cap,
                p_budget,
                p_start,
                &mut col,
            )
            .is_err()
            {
                let _ = collect_bfs_fallback(
                    uia,
                    cr,
                    &p_root,
                    p.hwnd.0 as isize,
                    &p_clip,
                    virt,
                    p_dpi,
                    role_prefix,
                    popup_cap,
                    p_budget,
                    p_start,
                    &mut col,
                );
            }
            if let Some(ref obs_cond) = c.obs {
                let in_dlg_or_toast = p.kind == "owned_dialog" || p.kind == "system_toast";
                collect_observations_from_root(
                    &p_root,
                    cr,
                    obs_cond,
                    in_dlg_or_toast,
                    p.kind == "owned_dialog",
                    MAX_POPUP_OBS_SCAN,
                    Duration::from_millis(10),
                    &mut observations,
                );
            }
        } else {
            let _ = collect_bfs_fallback(
                uia,
                cr,
                &p_root,
                p.hwnd.0 as isize,
                &p_clip,
                virt,
                p_dpi,
                role_prefix,
                popup_cap,
                p_budget,
                p_start,
                &mut col,
            );
        }
    }

    let popup_elem_count = col.elements.len();
    let root = uia
        .ElementFromHandleBuildCache(hwnd, cr)
        .map_err(|e| format!("ElementFromHandle failed: {e}"))?;
    let main_dpi = root_dpi_scale(&root, &win_info.rect);
    let is_web_host = is_web_host_window(hwnd, &win_info.exe);
    let complete;

    if let Some(c) = conds {
        if is_web_host {
            if let Some((doc_el, doc_rect)) =
                find_primary_document(&root, cr, c, &win_info.rect, virt, main_dpi)
            {
                col.has_document = true;
                let chrome_cap = (popup_elem_count + MAX_BROWSER_CHROME.min(max_elements / 5).max(1))
                    .min(max_elements);
                collect_browser_chrome_shallow(
                    uia,
                    cr,
                    &root,
                    win_info.hwnd,
                    &win_info.rect,
                    virt,
                    main_dpi,
                    chrome_cap,
                    Duration::from_millis(35).min(deadline.saturating_sub(t_walk.elapsed())),
                    &mut col,
                );
                // Keep the Document node visible in the snapshot if room remains.
                let _ = col.push_or_merge_com(
                    UiElement {
                        id: 0,
                        role: "Document".into(),
                        name: doc_el
                            .CachedName()
                            .map(|b| truncate_chars(b.to_string().trim(), 80))
                            .unwrap_or_default(),
                        value: None,
                        automation_id: String::new(),
                        rect: doc_rect,
                        enabled: true,
                        hwnd: win_info.hwnd,
                    },
                    max_elements,
                    Some(&doc_el),
                    main_dpi,
                    &win_info.rect,
                );
                match collect_bulk_from_element(
                    &doc_el,
                    &c.interactive,
                    cr,
                    win_info.hwnd,
                    &win_info.rect,
                    virt,
                    main_dpi,
                    "",
                    max_elements,
                    deadline,
                    t_walk,
                    &mut col,
                ) {
                    Ok(ok) => complete = ok,
                    Err(()) => {
                        complete = collect_bfs_fallback(
                            uia,
                            cr,
                            &doc_el,
                            win_info.hwnd,
                            &win_info.rect,
                            virt,
                            main_dpi,
                            "",
                            max_elements,
                            deadline,
                            t_walk,
                            &mut col,
                        );
                    }
                }
            } else {
                complete = match collect_bulk_from_element(
                    &root,
                    &c.interactive,
                    cr,
                    win_info.hwnd,
                    &win_info.rect,
                    virt,
                    main_dpi,
                    "",
                    max_elements,
                    deadline,
                    t_walk,
                    &mut col,
                ) {
                    Ok(ok) => ok,
                    Err(()) => collect_bfs_fallback(
                        uia,
                        cr,
                        &root,
                        win_info.hwnd,
                        &win_info.rect,
                        virt,
                        main_dpi,
                        "",
                        max_elements,
                        deadline,
                        t_walk,
                        &mut col,
                    ),
                };
            }
        } else {
            complete = match collect_bulk_from_element(
                &root,
                &c.interactive,
                cr,
                win_info.hwnd,
                &win_info.rect,
                virt,
                main_dpi,
                "",
                max_elements,
                deadline,
                t_walk,
                &mut col,
            ) {
                Ok(ok) => ok,
                Err(()) => collect_bfs_fallback(
                    uia,
                    cr,
                    &root,
                    win_info.hwnd,
                    &win_info.rect,
                    virt,
                    main_dpi,
                    "",
                    max_elements,
                    deadline,
                    t_walk,
                    &mut col,
                ),
            };
        }

        if observations.len() < MAX_OBSERVATIONS && t_walk.elapsed() < deadline {
            if let Some(ref obs_cond) = c.obs {
                let obs_budget =
                    Duration::from_millis(15).min(deadline.saturating_sub(t_walk.elapsed()));
                collect_observations_from_root(
                    &root,
                    cr,
                    obs_cond,
                    false,
                    false,
                    MAX_OBS_SCAN,
                    obs_budget,
                    &mut observations,
                );
            }
        }
    } else {
        complete = collect_bfs_fallback(
            uia,
            cr,
            &root,
            win_info.hwnd,
            &win_info.rect,
            virt,
            main_dpi,
            "",
            max_elements,
            deadline,
            t_walk,
            &mut col,
        );
    }

    let main_slice = &col.elements[popup_elem_count..];
    let main_elem_count = main_slice.len();
    let main_has_only_document = main_elem_count == 1 && main_slice[0].role == "Document";

    Ok(SnapshotPassOut {
        snap: UiSnapshot {
            generation,
            captured_at: Instant::now(),
            window_title: win_info.title.clone(),
            window_exe: win_info.exe.clone(),
            window_hwnd: win_info.hwnd,
            window_rect: win_info.rect.clone(),
            elements: col.elements,
            popups,
            observations,
            elapsed_ms: t_walk.elapsed().as_millis(),
            complete,
            has_document: col.has_document,
            is_opaque_uia: false,
        },
        retained: col.retained,
        main_elem_count,
        main_has_only_document,
        is_web_host,
    })
}

fn match_rank(el: &UiElement, query_lower: &str, in_document: bool) -> Option<u8> {
    if query_lower.is_empty() {
        return Some(if in_document { 4 } else { 5 });
    }
    let name_l = el.name.to_lowercase();
    let aid_l = el.automation_id.to_lowercase();
    let val_l = el.value.as_deref().unwrap_or("").to_lowercase();
    let base = if name_l == query_lower {
        0u8
    } else if name_l.starts_with(query_lower) {
        2u8
    } else if name_l.contains(query_lower) || aid_l.contains(query_lower) || val_l.contains(query_lower) {
        4u8
    } else {
        return None;
    };
    Some(if in_document { base } else { base + 1 })
}

unsafe fn collect_find(
    uia: &IUIAutomation,
    cr: &IUIAutomationCacheRequest,
    conds: Option<&UiaConditions>,
    state: &AppState,
    hwnd_val: isize,
    query: &str,
    role_filter: Option<&str>,
    budget_ms: u64,
    generation: u64,
) -> Result<(UiSnapshot, Vec<RetainedElem>), String> {
    let t_total = Instant::now();
    let hwnd = if hwnd_val != 0 {
        HWND(hwnd_val as *mut c_void)
    } else {
        GetForegroundWindow()
    };
    if hwnd.0.is_null() {
        return Err("No active foreground window".into());
    }
    let win_info = window_info_from_hwnd(hwnd, hwnd).unwrap_or(WindowInfo {
        hwnd: hwnd.0 as isize,
        pid: 0,
        exe: String::new(),
        title: String::new(),
        rect: Rect { x: 0, y: 0, w: 0, h: 0 },
        is_foreground: true,
        is_minimized: false,
    });
    let m = get_screen_metrics();
    let virt = Rect {
        x: m.virt_x,
        y: m.virt_y,
        w: m.virt_w,
        h: m.virt_h,
    };
    let deadline = Duration::from_millis(budget_ms.clamp(60, 2000));
    let top_is_afh = is_top_app_frame_host(hwnd);
    let q_lower = query.to_lowercase();
    let role_lower = role_filter.map(|r| r.to_lowercase());
    let mut ranked: Vec<(u8, UiElement, IUIAutomationElement, Rect, Option<DpiScale>)> = Vec::new();
    let mut has_document = false;
    let mut complete = true;
    let mut observations: Vec<String> = Vec::new();

    let popup_roots = discover_popup_roots(hwnd, win_info.pid, &virt);
    let popups: Vec<PopupSummary> = popup_roots
        .iter()
        .map(|p| PopupSummary {
            hwnd: p.hwnd.0 as isize,
            class_name: p.class_name.clone(),
            kind: p.kind.to_string(),
            rect: p.rect.clone(),
        })
        .collect();

    let search_cond = if let Some(c) = conds {
        if let Some(rl) = role_lower.as_deref() {
            if let Some(ct) = role_to_control_type(rl) {
                let ct_cond = uia
                    .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(ct.0))
                    .ok();
                if let Some(cc) = ct_cond {
                    let vis = uia.CreateAndCondition(&c.not_offscreen, &c.is_control).ok();
                    vis.and_then(|v| uia.CreateAndCondition(&cc, &v).ok())
                        .unwrap_or_else(|| c.interactive.clone())
                } else {
                    c.interactive.clone()
                }
            } else {
                c.interactive.clone()
            }
        } else {
            c.interactive.clone()
        }
    } else {
        let (snap, ret_elems) = collect_snapshot(
            uia,
            cr,
            None,
            state,
            win_info.hwnd,
            180,
            budget_ms,
            generation,
            false,
        )?;
        let filtered: Vec<UiElement> = snap
            .elements
            .into_iter()
            .filter(|e| {
                role_lower
                    .as_deref()
                    .is_none_or(|rl| e.role.to_lowercase().contains(rl))
                    && match_rank(e, &q_lower, false).is_some()
            })
            .take(MAX_FIND_RESULTS)
            .collect();
        return Ok((
            UiSnapshot {
                elements: filtered,
                elapsed_ms: t_total.elapsed().as_millis(),
                ..snap
            },
            ret_elems,
        ));
    };

    let t_scan = Instant::now();
    // 1. Search transient popups/menus/dialogs FIRST with popup-scoped clip.
    for p in &popup_roots {
        if t_scan.elapsed() >= deadline {
            complete = false;
            break;
        }
        let Ok(p_root) = uia.ElementFromHandleBuildCache(p.hwnd, cr) else {
            continue;
        };
        let p_dpi = root_dpi_scale(&p_root, &p.rect);
        let p_clip = Rect {
            x: p.rect.x - 2,
            y: p.rect.y - 2,
            w: p.rect.w + 4,
            h: p.rect.h + 4,
        };
        let role_prefix = if p.kind == "owned_dialog" {
            "Modal:"
        } else {
            "Popup:"
        };
        if let Ok(arr) = p_root.FindAllBuildCache(TreeScope_Descendants, &search_cond, cr) {
            let len = arr.Length().unwrap_or(0).max(0) as usize;
            for i in 0..len.min(MAX_FIND_SCAN) {
                if t_scan.elapsed() >= deadline {
                    complete = false;
                    break;
                }
                let Ok(node) = arr.GetElement(i as i32) else { continue };
                let Some(el) =
                    extract_element(&node, p.hwnd.0 as isize, &p_clip, &virt, p_dpi, role_prefix)
                else {
                    continue;
                };
                if let Some(rl) = role_lower.as_deref() {
                    if !el.role.to_lowercase().contains(rl) {
                        continue;
                    }
                }
                if let Some(rank) = match_rank(&el, &q_lower, true) {
                    ranked.push((rank, el, node.clone(), p_clip.clone(), p_dpi));
                }
            }
        }
        if let Some(obs_cond) = conds.and_then(|c| c.obs.as_ref()) {
            collect_observations_from_root(
                &p_root,
                cr,
                obs_cond,
                p.kind == "owned_dialog" || p.kind == "system_toast",
                p.kind == "owned_dialog",
                MAX_POPUP_OBS_SCAN,
                Duration::from_millis(10),
                &mut observations,
            );
        }
    }

    let root = uia
        .ElementFromHandleBuildCache(hwnd, cr)
        .map_err(|e| format!("ElementFromHandle failed: {e}"))?;
    let main_dpi = root_dpi_scale(&root, &win_info.rect);
    let is_web_host = is_web_host_window(hwnd, &win_info.exe);

    // 2. Search Document subtree ahead of browser/Electron/Gecko chrome.
    if let Some(c) = conds {
        if is_web_host {
            if let Some((doc_el, _)) =
                find_primary_document(&root, cr, c, &win_info.rect, &virt, main_dpi)
            {
                has_document = true;
                if let Ok(arr) = doc_el.FindAllBuildCache(TreeScope_Descendants, &search_cond, cr) {
                    let len = arr.Length().unwrap_or(0).max(0) as usize;
                    for i in 0..len {
                        if i >= MAX_FIND_SCAN || t_scan.elapsed() >= deadline {
                            complete = false;
                            break;
                        }
                        let Ok(node) = arr.GetElement(i as i32) else { continue };
                        let Some(el) = extract_element(
                            &node,
                            win_info.hwnd,
                            &win_info.rect,
                            &virt,
                            main_dpi,
                            "",
                        ) else {
                            continue;
                        };
                        if let Some(rl) = role_lower.as_deref() {
                            if !el.role.to_lowercase().contains(rl) {
                                continue;
                            }
                        }
                        if let Some(rank) = match_rank(&el, &q_lower, true) {
                            ranked.push((rank, el, node.clone(), win_info.rect.clone(), main_dpi));
                        }
                    }
                }
            }
        }
    }

    // 3. Scan full root tree (skipping exact duplicates already captured from popups/Document).
    let mut seen_pos: Vec<(String, String, i32, i32)> = ranked
        .iter()
        .map(|(_, e, _, _, _)| (e.role.clone(), e.name.clone(), e.rect.x >> 2, e.rect.y >> 2))
        .collect();
    if let Ok(arr) = root.FindAllBuildCache(TreeScope_Descendants, &search_cond, cr) {
        let len = arr.Length().unwrap_or(0).max(0) as usize;
        if role_lower.is_none()
            && !has_document
            && !is_web_host
            && !top_is_afh
            && len <= 1
            && win_info.rect.w > 200
            && win_info.rect.h > 200
        {
            state.mark_pid_opaque(win_info.pid);
        } else if role_lower.is_none()
            && (has_document || is_web_host)
            && len <= 1
            && win_info.rect.w > 200
            && win_info.rect.h > 200
        {
            mark_lazy_web_pid(win_info.pid);
            state.clear_pid_opaque(win_info.pid);
        }
        for i in 0..len {
            if i >= MAX_FIND_SCAN || t_scan.elapsed() >= deadline {
                complete = false;
                break;
            }
            let Ok(node) = arr.GetElement(i as i32) else { continue };
            let Some(el) =
                extract_element(&node, win_info.hwnd, &win_info.rect, &virt, main_dpi, "")
            else {
                continue;
            };
            if el.role == "Document" && el.rect.w >= 200 && el.rect.h >= 150 {
                has_document = true;
            }
            if let Some(rl) = role_lower.as_deref() {
                if !el.role.to_lowercase().contains(rl) {
                    continue;
                }
            }
            if let Some(rank) = match_rank(&el, &q_lower, false) {
                let k = (el.role.clone(), el.name.clone(), el.rect.x >> 2, el.rect.y >> 2);
                if !seen_pos.contains(&k) {
                    seen_pos.push(k);
                    ranked.push((rank, el, node.clone(), win_info.rect.clone(), main_dpi));
                }
            }
        }
    }

    if observations.len() < MAX_OBSERVATIONS && t_scan.elapsed() < deadline {
        if let Some(obs_cond) = conds.and_then(|c| c.obs.as_ref()) {
            collect_observations_from_root(
                &root,
                cr,
                obs_cond,
                false,
                false,
                MAX_OBS_SCAN,
                Duration::from_millis(15).min(deadline.saturating_sub(t_scan.elapsed())),
                &mut observations,
            );
        }
    }

    ranked.sort_by_key(|(rank, _, _, _, _)| *rank);
    let mut elements: Vec<UiElement> = Vec::with_capacity(ranked.len().min(MAX_FIND_RESULTS));
    let mut ret_elems: Vec<RetainedElem> = Vec::with_capacity(ranked.len().min(MAX_FIND_RESULTS));
    for (idx, (_, mut el, node, clip_rect, dpi_scale)) in
        ranked.into_iter().take(MAX_FIND_RESULTS).enumerate()
    {
        el.id = idx as u32 + 1;
        ret_elems.push(RetainedElem {
            id: el.id,
            hwnd: el.hwnd,
            role: el.role.clone(),
            automation_id: el.automation_id.clone(),
            name: el.name.clone(),
            rect_hint: el.rect.clone(),
            clip_rect,
            dpi_scale,
            el: node,
        });
        elements.push(el);
    }
    let is_opaque_uia = elements.is_empty()
        && (state.is_pid_opaque(win_info.pid, OPAQUE_TTL_SECS)
            || is_lazy_web_pid(win_info.pid, LAZY_WEB_TTL_SECS));

    Ok((
        UiSnapshot {
            generation,
            captured_at: Instant::now(),
            window_title: win_info.title,
            window_exe: win_info.exe,
            window_hwnd: win_info.hwnd,
            window_rect: win_info.rect,
            elements,
            popups,
            observations,
            elapsed_ms: t_total.elapsed().as_millis(),
            complete,
            has_document,
            is_opaque_uia,
        },
        ret_elems,
    ))
}

unsafe fn read_control_state_at(uia: &IUIAutomation, x: i32, y: i32) -> Option<ControlReadback> {
    let el = uia.ElementFromPoint(POINT { x, y }).ok()?;
    let ct = el.CurrentControlType().map(|c| c.0).unwrap_or(0);
    let role = any_control_type_label(ct).to_string();
    let mut name = el
        .CurrentName()
        .map(|b| b.to_string().trim().to_string())
        .unwrap_or_default();
    if name.is_empty() {
        if let Ok(v) = el.GetCurrentPropertyValue(UIA_LegacyIAccessibleNamePropertyId) {
            if let Ok(b) = BSTR::try_from(&v) {
                name = b.to_string().trim().to_string();
            }
        }
    }
    let is_pw = el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false);
    let value = if is_pw {
        Some("[PASSWORD]".to_string())
    } else {
        let mut found: Option<String> = None;
        if let Ok(pat) = el.GetCurrentPattern(UIA_ValuePatternId) {
            if let Ok(vp) = pat.cast::<IUIAutomationValuePattern>() {
                if let Ok(b) = vp.CurrentValue() {
                    let s = b.to_string();
                    if !s.is_empty() {
                        found = Some(truncate_chars(&s, 120));
                    }
                }
            }
        }
        if found.is_none() {
            if let Ok(pat) = el.GetCurrentPattern(UIA_TextPatternId) {
                if let Ok(tp) = pat.cast::<IUIAutomationTextPattern>() {
                    if let Ok(range) = tp.DocumentRange() {
                        if let Ok(b) = range.GetText(120) {
                            let s = b.to_string().trim().to_string();
                            if !s.is_empty() {
                                found = Some(truncate_chars(&s, 120));
                            }
                        }
                    }
                }
            }
        }
        if found.is_none() {
            if let Ok(v) = el.GetCurrentPropertyValue(UIA_LegacyIAccessibleValuePropertyId) {
                if let Ok(b) = BSTR::try_from(&v) {
                    let s = b.to_string();
                    if !s.is_empty() {
                        found = Some(truncate_chars(&s, 120));
                    }
                }
            }
        }
        found
    };

    let toggle = el
        .GetCurrentPattern(UIA_TogglePatternId)
        .ok()
        .and_then(|pat| pat.cast::<IUIAutomationTogglePattern>().ok())
        .and_then(|tp| tp.CurrentToggleState().ok())
        .map(|ts| {
            if ts == ToggleState_On {
                "On".to_string()
            } else if ts == ToggleState_Off {
                "Off".to_string()
            } else if ts == ToggleState_Indeterminate {
                "Indeterminate".to_string()
            } else {
                format!("{:?}", ts.0)
            }
        });

    let selected = el
        .GetCurrentPattern(UIA_SelectionItemPatternId)
        .ok()
        .and_then(|pat| pat.cast::<IUIAutomationSelectionItemPattern>().ok())
        .and_then(|sp| sp.CurrentIsSelected().ok())
        .map(|b| b.as_bool());

    let expanded = el
        .GetCurrentPattern(UIA_ExpandCollapsePatternId)
        .ok()
        .and_then(|pat| pat.cast::<IUIAutomationExpandCollapsePattern>().ok())
        .and_then(|ep| ep.CurrentExpandCollapseState().ok())
        .and_then(|st| {
            if st == ExpandCollapseState_Collapsed {
                Some(false)
            } else if st == ExpandCollapseState_Expanded
                || st == ExpandCollapseState_PartiallyExpanded
            {
                Some(true)
            } else if st == ExpandCollapseState_LeafNode {
                None
            } else {
                None
            }
        });

    Some(ControlReadback {
        role,
        name: truncate_chars(&name, 80),
        value,
        toggle,
        selected,
        expanded,
    })
}

unsafe fn try_bg_click(uia: &IUIAutomation, x: i32, y: i32) -> Result<String, String> {
    let pt = POINT { x, y };
    let el = uia
        .ElementFromPoint(pt)
        .map_err(|e| format!("ElementFromPoint failed: {e}"))?;

    if let Ok(pat) = el.GetCurrentPattern(UIA_InvokePatternId) {
        if let Ok(inv) = pat.cast::<IUIAutomationInvokePattern>() {
            inv.Invoke().map_err(|e| format!("Invoke failed: {e}"))?;
            return Ok("UIA InvokePattern".into());
        }
    }
    if let Ok(pat) = el.GetCurrentPattern(UIA_TogglePatternId) {
        if let Ok(tog) = pat.cast::<IUIAutomationTogglePattern>() {
            tog.Toggle().map_err(|e| format!("Toggle failed: {e}"))?;
            return Ok("UIA TogglePattern".into());
        }
    }
    if let Ok(pat) = el.GetCurrentPattern(UIA_SelectionItemPatternId) {
        if let Ok(sel) = pat.cast::<IUIAutomationSelectionItemPattern>() {
            sel.Select().map_err(|e| format!("Select failed: {e}"))?;
            return Ok("UIA SelectionItemPattern".into());
        }
    }
    if let Ok(pat) = el.GetCurrentPattern(UIA_ExpandCollapsePatternId) {
        if let Ok(ec) = pat.cast::<IUIAutomationExpandCollapsePattern>() {
            if let Ok(st) = ec.CurrentExpandCollapseState() {
                if st == ExpandCollapseState_Collapsed {
                    ec.Expand().map_err(|e| format!("Expand failed: {e}"))?;
                    return Ok("UIA ExpandCollapsePattern.Expand".into());
                } else if st != ExpandCollapseState_LeafNode {
                    ec.Collapse()
                        .map_err(|e| format!("Collapse failed: {e}"))?;
                    return Ok("UIA ExpandCollapsePattern.Collapse".into());
                }
            }
        }
    }
    if let Ok(pat) = el.GetCurrentPattern(UIA_LegacyIAccessiblePatternId) {
        if let Ok(leg) = pat.cast::<IUIAutomationLegacyIAccessiblePattern>() {
            leg.DoDefaultAction()
                .map_err(|e| format!("Legacy DoDefaultAction failed: {e}"))?;
            return Ok("UIA LegacyIAccessible.DoDefaultAction".into());
        }
    }
    Err("No background UIA click pattern on element".into())
}

unsafe fn try_bg_set_value(
    uia: &IUIAutomation,
    x: i32,
    y: i32,
    text: &str,
) -> Result<String, String> {
    let pt = POINT { x, y };
    let el = uia
        .ElementFromPoint(pt)
        .map_err(|e| format!("ElementFromPoint failed: {e}"))?;
    if el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false) {
        return Err("Refused background SetValue on password field".into());
    }
    let pat = el
        .GetCurrentPattern(UIA_ValuePatternId)
        .map_err(|_| "No ValuePattern on element".to_string())?;
    let val: IUIAutomationValuePattern = pat
        .cast()
        .map_err(|_| "Cast to ValuePattern failed".to_string())?;
    val.SetValue(&BSTR::from(text))
        .map_err(|e| format!("SetValue failed: {e}"))?;
    Ok("UIA ValuePattern.SetValue".into())
}

unsafe fn try_bg_scroll(
    uia: &IUIAutomation,
    x: i32,
    y: i32,
    dx: i32,
    dy: i32,
) -> Result<String, String> {
    if dx == 0 && dy == 0 {
        return Err("No background UIA ScrollPattern delta (dx=0, dy=0)".into());
    }
    let pt = POINT { x, y };
    let mut cur = uia
        .ElementFromPoint(pt)
        .map_err(|e| format!("ElementFromPoint failed: {e}"))?;
    let walker = uia.ControlViewWalker().ok();

    let dx_steps = dx.saturating_abs().min(10);
    let dy_steps = dy.saturating_abs().min(10);

    for depth in 0..=6 {
        if let Ok(pat) = cur.GetCurrentPattern(UIA_ScrollPatternId) {
            if let Ok(sp) = pat.cast::<IUIAutomationScrollPattern>() {
                let h_ok = sp
                    .CurrentHorizontallyScrollable()
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                let v_ok = sp
                    .CurrentVerticallyScrollable()
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                let can_h = dx != 0 && h_ok;
                let can_v = dy != 0 && v_ok;
                if can_h || can_v {
                    let h_amt = if can_h {
                        if dx > 0 {
                            ScrollAmount_SmallIncrement
                        } else {
                            ScrollAmount_SmallDecrement
                        }
                    } else {
                        ScrollAmount_NoAmount
                    };
                    // Match Win32 WHEEL_DELTA sign convention: dy > 0 scrolls up (SmallDecrement),
                    // dy < 0 scrolls down (SmallIncrement).
                    let v_amt = if can_v {
                        if dy < 0 {
                            ScrollAmount_SmallIncrement
                        } else {
                            ScrollAmount_SmallDecrement
                        }
                    } else {
                        ScrollAmount_NoAmount
                    };
                    let run_steps = (if can_h { dx_steps } else { 0 })
                        .max(if can_v { dy_steps } else { 0 })
                        .clamp(1, 10);
                    for i in 0..run_steps {
                        let hs = if can_h && i < dx_steps {
                            h_amt
                        } else {
                            ScrollAmount_NoAmount
                        };
                        let vs = if can_v && i < dy_steps {
                            v_amt
                        } else {
                            ScrollAmount_NoAmount
                        };
                        sp.Scroll(hs, vs)
                            .map_err(|e| format!("Scroll failed: {e}"))?;
                    }
                    return Ok(format!(
                        "UIA ScrollPattern.Scroll depth={depth} steps={run_steps}"
                    ));
                }
            }
        }
        if depth == 6 {
            break;
        }
        let Some(ref w) = walker else {
            break;
        };
        match w.GetParentElement(&cur) {
            Ok(parent) => cur = parent,
            Err(_) => break,
        }
    }

    Err("No background UIA ScrollPattern on element".into())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let clean: String = s
        .chars()
        .map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c })
        .collect();
    if clean.chars().count() <= max_chars {
        clean
    } else {
        let mut out: String = clean.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

pub fn list_windows() -> Vec<WindowInfo> {
    struct Ctx {
        fg: HWND,
        out: Vec<WindowInfo>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        if is_overlay_hwnd(hwnd) {
            return BOOL(1);
        }
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return BOOL(1);
        }
        if let Some(info) = window_info_from_hwnd(hwnd, ctx.fg) {
            if !info.title.is_empty() && (info.is_minimized || info.rect.is_valid()) {
                ctx.out.push(info);
            }
        }
        BOOL(1)
    }

    unsafe {
        let mut ctx = Ctx {
            fg: GetForegroundWindow(),
            out: Vec::new(),
        };
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx as isize));
        ctx.out
    }
}

pub fn find_window_by_query(query: &str) -> Option<WindowInfo> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    let wins = list_windows();
    wins.iter()
        .find(|w| w.exe.to_lowercase() == q || w.exe.to_lowercase().trim_end_matches(".exe") == q)
        .or_else(|| {
            wins.iter()
                .find(|w| w.title.to_lowercase().contains(&q) || w.exe.to_lowercase().contains(&q))
        })
        .cloned()
}

pub unsafe fn window_info_from_hwnd(hwnd: HWND, fg: HWND) -> Option<WindowInfo> {
    let len = GetWindowTextLengthW(hwnd);
    let title = if len > 0 {
        let mut buf = vec![0u16; (len + 1) as usize];
        let n = GetWindowTextW(hwnd, &mut buf);
        if n > 0 {
            let count = (n as usize).min(buf.len());
            String::from_utf16_lossy(&buf[..count]).trim().to_string()
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let mut exe = process_exe_name(pid).unwrap_or_default();

    // Resolve real child UWP CoreWindow PID/exe so ApplicationFrameHost.exe never poisons opaque_pids.
    if exe.eq_ignore_ascii_case("ApplicationFrameHost.exe")
        || window_class_name(hwnd) == "ApplicationFrameWindow"
    {
        struct UwpChildCtx {
            host_pid: u32,
            found_pid: u32,
        }
        unsafe extern "system" fn enum_uwp_child(ch: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam.0 as *mut UwpChildCtx);
            let cls = window_class_name(ch);
            if cls == "Windows.UI.Core.CoreWindow"
                || cls == "Microsoft.UI.Content.DesktopChildSiteBridge"
            {
                let mut cpid: u32 = 0;
                GetWindowThreadProcessId(ch, Some(&mut cpid));
                if cpid != 0 && cpid != ctx.host_pid {
                    ctx.found_pid = cpid;
                    return BOOL(0);
                }
            }
            BOOL(1)
        }
        let mut ctx = UwpChildCtx {
            host_pid: pid,
            found_pid: 0,
        };
        let _ = EnumChildWindows(
            hwnd,
            Some(enum_uwp_child),
            LPARAM(&mut ctx as *mut UwpChildCtx as isize),
        );
        if ctx.found_pid != 0 {
            pid = ctx.found_pid;
            if let Some(child_exe) = process_exe_name(pid) {
                exe = child_exe;
            }
        }
    }

    let mut r = RECT::default();
    let got_dwm = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut r as *mut RECT as *mut c_void,
        std::mem::size_of::<RECT>() as u32,
    )
    .is_ok();
    if !got_dwm {
        let _ = GetWindowRect(hwnd, &mut r);
    }

    let is_minimized = IsIconic(hwnd).as_bool();
    Some(WindowInfo {
        hwnd: hwnd.0 as isize,
        pid,
        exe,
        title,
        rect: Rect {
            x: r.left,
            y: r.top,
            w: r.right - r.left,
            h: r.bottom - r.top,
        },
        is_foreground: hwnd == fg,
        is_minimized,
    })
}

unsafe fn process_exe_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let cache = PID_EXE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut guard) = cache.lock() {
        if let Some((ts, name)) = guard.get(&pid) {
            if ts.elapsed() <= Duration::from_secs(PID_EXE_TTL_SECS) {
                return Some(name.clone());
            }
            guard.remove(&pid);
        }
    }

    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 512];
    let mut size = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_FORMAT(0),
        PWSTR(buf.as_mut_ptr()),
        &mut size,
    );
    let _ = CloseHandle(handle);
    if ok.is_ok() && size > 0 {
        let full = OsString::from_wide(&buf[..size as usize])
            .to_string_lossy()
            .to_string();
        let name = std::path::Path::new(&full)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())?;
        if let Ok(mut guard) = cache.lock() {
            if guard.len() >= PID_EXE_MAX_ENTRIES {
                guard.retain(|_, (ts, _)| ts.elapsed() <= Duration::from_secs(PID_EXE_TTL_SECS));
                if guard.len() >= PID_EXE_MAX_ENTRIES {
                    let oldest = guard
                        .iter()
                        .min_by_key(|(_, (ts, _))| *ts)
                        .map(|(&k, _)| k);
                    if let Some(oldest) = oldest {
                        guard.remove(&oldest);
                    }
                }
            }
            guard.insert(pid, (Instant::now(), name.clone()));
        }
        Some(name)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_el(role: &str, name: &str, x: i32, y: i32, w: i32, h: i32) -> UiElement {
        UiElement {
            id: 0,
            role: role.into(),
            name: name.into(),
            value: None,
            automation_id: String::new(),
            rect: Rect { x, y, w, h },
            enabled: true,
            hwnd: 1,
        }
    }

    #[test]
    fn clip_rect_drops_telegram_offscreen_and_clamps_browser_top() {
        let win = Rect { x: 0, y: 0, w: 1200, h: 800 };
        let virt = Rect { x: 0, y: 0, w: 1920, h: 1080 };
        // Off-screen scrolled-out Telegram chat row
        assert!(clip_rect_to_viewport(&Rect { x: 100, y: -500, w: 553, h: 68 }, &win, &virt).is_none());
        // 90%-scrolled Telegram row (only 8px visible of min(68,48)=48 => 16.6% < 35%) must drop
        assert!(clip_rect_to_viewport(&Rect { x: 100, y: -60, w: 553, h: 68 }, &win, &virt).is_none());
        // Partially visible Telegram row (20px visible of 48 => 41.6% >= 35%) is kept
        assert_eq!(
            clip_rect_to_viewport(&Rect { x: 100, y: -48, w: 553, h: 68 }, &win, &virt),
            Some(Rect { x: 100, y: 0, w: 553, h: 20 })
        );
        // Fullscreen Zen button slightly above y=0 (5px of 10px => 50% >= 35%)
        let clipped = clip_rect_to_viewport(&Rect { x: 50, y: -5, w: 30, h: 10 }, &win, &virt)
            .expect("visible slice kept");
        assert_eq!(clipped, Rect { x: 50, y: 0, w: 30, h: 5 });
    }

    #[test]
    fn popup_classification_and_web_classes() {
        let virt = Rect { x: 0, y: 0, w: 1920, h: 1080 };
        let small = Rect { x: 100, y: 100, w: 240, h: 180 };
        let big = Rect { x: 0, y: 0, w: 1920, h: 1080 };
        assert_eq!(
            classify_popup_kind("#32768", &small, &virt, false, false, false, 0, 0),
            Some("win32_menu")
        );
        assert_eq!(
            classify_popup_kind("#32770", &small, &virt, true, false, false, 0, 0),
            Some("owned_dialog")
        );
        assert_eq!(
            classify_popup_kind(
                "MozillaWindowClass",
                &small,
                &virt,
                true,
                false,
                false,
                WS_POPUP.0,
                0
            ),
            Some("app_popup")
        );
        assert_eq!(
            classify_popup_kind(
                "Microsoft.UI.Content.PopupWindowSiteBridge",
                &small,
                &virt,
                false,
                false,
                false,
                0,
                0
            ),
            Some("app_popup")
        );
        assert_eq!(
            classify_popup_kind(
                "Windows.UI.Core.CoreWindow",
                &Rect { x: 1500, y: 20, w: 360, h: 120 },
                &virt,
                false,
                false,
                false,
                0,
                WS_EX_TOPMOST.0
            ),
            Some("system_toast")
        );
        assert!(classify_popup_kind("Chrome_WidgetWin_1", &big, &virt, true, false, false, WS_POPUP.0, 0).is_none());
        assert!(classify_popup_kind(
            "Chrome_WidgetWin_1",
            &Rect { x: -32000, y: -32000, w: 200, h: 100 },
            &virt,
            true,
            false,
            false,
            WS_POPUP.0,
            0
        )
        .is_none());
        assert!(is_web_class("Chrome_WidgetWin_1"));
        assert!(is_web_class("Chrome_WidgetWin_2"));
        assert!(is_web_class("MozillaWindowClass"));
        assert!(!is_web_class("Qt652QWindowIcon"));
    }

    #[test]
    fn mixed_dpi_scale_and_observations() {
        let uia_root = Rect { x: 1920, y: 0, w: 1000, h: 600 };
        let phys_win = Rect { x: 1920, y: 0, w: 1500, h: 900 };
        let sc = compute_dpi_scale(&uia_root, &phys_win).expect("1.5x scale");
        let mapped = apply_dpi_scale(&Rect { x: 2020, y: 100, w: 100, h: 40 }, Some(sc));
        assert_eq!(mapped, Rect { x: 2070, y: 150, w: 150, h: 60 });
        assert!(compute_dpi_scale(&phys_win, &phys_win).is_none());

        assert!(should_keep_observation("Text", "CalculatorResults", 0, false, "512"));
        assert!(should_keep_observation("Text", "", 0, true, "Save changes?"));
        assert!(should_keep_observation("Group", "", 2, false, "Invalid password"));
        assert!(should_keep_observation("StatusBar", "", 0, false, "Ready"));
        assert!(!should_keep_observation("Text", "label_foo", 0, false, "Hello"));

        let mut obs = Vec::new();
        push_observation(&mut obs, format_observation("Text", "CalculatorResults", 0, false, "512"));
        push_observation(&mut obs, format_observation("Text", "CalculatorResults", 0, false, "512"));
        push_observation(&mut obs, format_observation("Group", "", 2, false, "Error"));
        push_observation(&mut obs, format_observation("Text", "", 0, true, "Confirm"));
        push_observation(&mut obs, format_observation("StatusBar", "", 0, false, "Ln 1"));
        push_observation(&mut obs, format_observation("StatusBar", "", 0, false, "Ln 2"));
        assert_eq!(obs.len(), 4);
        assert!(obs[0].contains("aid=\"CalculatorResults\""));
        assert!(obs[1].starts_with("[Live]"));
        assert!(obs[2].starts_with("[Dialog]"));
    }

    #[test]
    fn collector_merges_duplicate_data_item_bboxes_and_caps_at_24() {
        let mut col = CollectorState::new(140);
        assert!(col.push_or_merge(mk_el("DataItem", "Отправитель", 10, 20, 553, 68), 140));
        assert!(col.push_or_merge(mk_el("DataItem", "Сообщение", 11, 21, 552, 68), 140));
        assert!(col.push_or_merge(mk_el("DataItem", "Время", 10, 20, 553, 68), 140));
        assert_eq!(col.elements.len(), 1);
        assert!(col.elements[0].name.contains("Отправитель · Сообщение · Время"));

        for i in 1..=30 {
            let _ = col.push_or_merge(
                mk_el("DataItem", &format!("Row {i}"), 10, i * 80, 300, 40),
                140,
            );
        }
        assert_eq!(col.data_item_count, MAX_DATA_ITEMS);
        assert_eq!(col.elements.len(), MAX_DATA_ITEMS);
    }

    #[test]
    fn browser_detection_and_find_ranking() {
        assert!(is_browser_exe("zen.exe"));
        assert!(is_browser_exe("Chrome.exe"));
        assert!(!is_browser_exe("Telegram.exe"));

        let doc_btn = mk_el("Button", "Создать", 260, 110, 100, 36);
        let chrome_btn = mk_el("Button", "Создать новый...", 150, 1060, 120, 32);
        let r_doc = match_rank(&doc_btn, "создать", true).unwrap();
        let r_chrome = match_rank(&chrome_btn, "создать", false).unwrap();
        assert!(r_doc < r_chrome);
    }
}
