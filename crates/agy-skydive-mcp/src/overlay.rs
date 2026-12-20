use crate::capture::get_screen_metrics;
use crate::uia::OVERLAY_CLASS_NAME;
use crate::voice_meter::{VoiceMeterHandle, VOICE_WAKE_THRESHOLD, WM_VOICE_WAKE};
use std::f32::consts::{PI, TAU};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
    GdiFlush, GetDC, GetMonitorInfoW, GetTextFaceW, MonitorFromPoint, ReleaseDC, SelectObject,
    SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DT_CALCRECT, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, FF_SWISS, FW_MEDIUM,
    FW_SEMIBOLD, HBITMAP, HDC, HFONT, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowLongPtrW, KillTimer,
    PostMessageW, RegisterClassW, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow, GWLP_USERDATA, HWND_TOPMOST,
    MSG, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA, WDA_EXCLUDEFROMCAPTURE,
    WINDOW_EX_STYLE, WM_APP, WM_DISPLAYCHANGE, WM_NCDESTROY, WM_TIMER, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const WM_OVERLAY_UPDATE: u32 = WM_APP + 7;
const TIMER_ANIM_ID: usize = 201;
const TIMER_MS_60FPS: u32 = 16;
const TIMER_MS_30FPS: u32 = 33;

const ENTER_DURATION_S: f32 = 0.190;
const EXIT_DURATION_S: f32 = 0.180;
const PILL_REVEAL_IN_S: f32 = 0.220;
const PILL_REVEAL_OUT_S: f32 = 0.150;
const ABORT_SHAKE_S: f32 = 0.260;
const ABORT_BLEND_IN_S: f32 = 0.140;
const ABORT_DEFAULT_TTL_MS: u32 = 1400;
const VOICE_SILENCE_HOLD: Duration = Duration::from_millis(1500);
pub const CLOUD_PRESENCE_TTL_MS: u32 = 15_000;
pub const PILL_CAPTION_TTL_MS: u32 = 1_800;
const PULSE_DURATION_S: f32 = 0.550;
const PULSE_RING2_DELAY_S: f32 = 0.090;
const ARROW_DRAW_IN_S: f32 = 0.240;
const ANNOT_FAST_WINDOW_S: f32 = 0.650;
const MAX_TEXT_CACHE: usize = 32;

// Skydive × Antigravity AI cursor choreography constants.
const CURSOR_SPAWN_FLIGHT_S: f32 = 0.150;
const CURSOR_MOVE_MIN_S: f32 = 0.110;
const CURSOR_MOVE_MAX_S: f32 = 0.150;
const CURSOR_DRAG_MIN_S: f32 = 0.180;
const CURSOR_DRAG_MAX_S: f32 = 0.240;
const CURSOR_ARC_FRAC: f32 = 0.12;
const CURSOR_ARC_MAX_LOGICAL: f32 = 42.0;
const CURSOR_SQUISH_S: f32 = 0.110;
const CURSOR_TRAIL_MAX_AGE_S: f32 = 0.135;
const CURSOR_TRAIL_MAX_PTS: usize = 12;
const CURSOR_IDLE_HOLD_S: f32 = 1.100;
const CURSOR_FADE_OUT_S: f32 = 0.200;
const CURSOR_RIPPLE_LIFE_S: f32 = PULSE_DURATION_S + 0.080;
const CURSOR_HOVER_AMP_LOGICAL: f32 = 1.5;

// Layout constants (logical px @ 96 DPI).
const CLOUD_CORE_R_LOGICAL: f32 = 25.0;
const CLOUD_FEATHER_IN_LOGICAL: f32 = 2.6;
const CLOUD_FEATHER_OUT_LOGICAL: f32 = 8.4;
const CLOUD_CENTER_Y_LOGICAL: f32 = 48.0;
const PILL_H_LOGICAL: f32 = 30.0;
const PILL_OVERLAP_LOGICAL: f32 = 1.5;
const WIN_H_LOGICAL: f32 = 120.0;
const MIN_WIN_W_LOGICAL: f32 = 116.0;
const PILL_SHADOW_PAD_X_LOGICAL: f32 = 14.0;
const PILL_PAD_X_LOGICAL: f32 = 16.0;
const ARCH_HEIGHT_LOGICAL: f32 = 23.0;
const ANGLE_BINS: usize = 512;

// Official Antigravity SVG mesh palette (uploaded_media_1797674141118.svg).
const AG_YELLOW: [u8; 3] = [255, 228, 50]; // #FFE432
const AG_AMBER: [u8; 3] = [251, 188, 4]; // #FBBC04
const AG_CORAL: [u8; 3] = [252, 65, 61]; // #FC413D
const AG_GREEN: [u8; 3] = [0, 185, 92]; // #00B95C
const AG_BLUE: [u8; 3] = [49, 134, 255]; // #3186FF
const AG_PERIWINKLE: [u8; 3] = [116, 155, 255]; // #749BFF
const AG_CYAN_RIPPLE: [u8; 3] = [56, 189, 248]; // #38BDF8

// Tucked light frosted pill & dark badge tokens.
const PILL_BG: [u8; 3] = [243, 246, 250]; // rgba(243, 246, 250, 0.94)
const PILL_BG_ALPHA: f32 = 0.94;
const PILL_INK: [u8; 3] = [17, 24, 39]; // #111827
const SHADOW_INK: [u8; 3] = [15, 23, 42]; // #0F172A
const BADGE_BG_DARK: [u8; 3] = [10, 14, 23]; // #0A0E17
const BADGE_BG_INNER: [u8; 3] = [18, 24, 38]; // #121826
const BADGE_TEXT: [u8; 3] = [241, 245, 249]; // #F1F5F9
const DEFAULT_AURORA_CYAN: [u8; 3] = [34, 211, 238];

#[derive(Clone, Debug)]
pub enum OverlayItem {
    Arrow {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        label: Option<String>,
        color: [u8; 3],
    },
    Circle {
        x: i32,
        y: i32,
        r: i32,
        label: Option<String>,
        color: [u8; 3],
    },
    Box {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        label: Option<String>,
        color: [u8; 3],
    },
    Badge {
        x: i32,
        y: i32,
        text: String,
        color: [u8; 3],
    },
    Pulse {
        x: i32,
        y: i32,
        #[allow(dead_code)]
        label: Option<String>,
        color: [u8; 3],
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudState {
    Idle,
    #[allow(dead_code)]
    Listening,
    Observing,
    Speaking,
    Acting,
    Guiding,
    Aborted,
}

impl HudState {
    #[inline]
    fn allows_pill(self) -> bool {
        matches!(self, HudState::Acting | HudState::Guiding)
    }
}

enum OverlayCmd {
    SetHud {
        state: HudState,
        label: Option<String>,
        ttl_ms: u32,
    },
    SetAnnotations {
        items: Vec<OverlayItem>,
        ttl_ms: u32,
    },
    ShowWithState {
        state: HudState,
        items: Vec<OverlayItem>,
        label: Option<String>,
        hud_ttl_ms: u32,
        annot_ttl_ms: u32,
    },
    ShowAborted {
        ttl_ms: u32,
    },
    CursorMove {
        x: i32,
        y: i32,
        click: bool,
    },
    CursorDrag {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
    },
    ReleasePill {
        pill_ttl_ms: u32,
        cloud_ttl_ms: u32,
    },
    TouchPresence {
        ttl_ms: u32,
    },
    ClearAll,
}

#[derive(Clone)]
pub struct OverlayHandle {
    hwnd_pill: Arc<AtomicIsize>,
    pending: Arc<Mutex<Vec<OverlayCmd>>>,
}

impl OverlayHandle {
    pub fn spawn() -> Self {
        let hwnd_pill = Arc::new(AtomicIsize::new(0));
        let pending = Arc::new(Mutex::new(Vec::new()));
        let hwnd_bg = Arc::clone(&hwnd_pill);
        let pending_bg = Arc::clone(&pending);
        let hwnd_meter = Arc::clone(&hwnd_pill);

        thread::Builder::new()
            .name("skydive-overlay".into())
            .spawn(move || overlay_thread_main(hwnd_bg, pending_bg, hwnd_meter))
            .ok();

        Self { hwnd_pill, pending }
    }

    #[allow(dead_code)]
    pub fn show(&self, items: Vec<OverlayItem>, status_pill: Option<String>, ttl_ms: u32) {
        let (state, hud_ttl_ms) = if status_pill.is_some() {
            (HudState::Acting, ttl_ms)
        } else {
            (HudState::Idle, 0)
        };
        self.push_cmd(OverlayCmd::ShowWithState {
            state,
            items,
            label: status_pill,
            hud_ttl_ms,
            annot_ttl_ms: ttl_ms,
        });
    }

    #[allow(dead_code)]
    pub fn pulse(&self, x: i32, y: i32, label: Option<String>, status: Option<String>) {
        let item = OverlayItem::Pulse {
            x,
            y,
            label,
            color: [0, 230, 255],
        };
        if let Some(s) = status {
            self.push_cmd(OverlayCmd::ShowWithState {
                state: HudState::Acting,
                items: vec![item],
                label: Some(s),
                hud_ttl_ms: 0,
                annot_ttl_ms: 900,
            });
        } else {
            self.push_cmd(OverlayCmd::SetAnnotations {
                items: vec![item],
                ttl_ms: 900,
            });
        }
    }

    pub fn cursor_move(&self, x: i32, y: i32, click: bool, _label: Option<String>) {
        self.push_cmd(OverlayCmd::CursorMove { x, y, click });
    }

    pub fn cursor_drag(&self, x1: i32, y1: i32, x2: i32, y2: i32) {
        self.push_cmd(OverlayCmd::CursorDrag { x1, y1, x2, y2 });
    }

    pub fn release_pill(&self) {
        self.push_cmd(OverlayCmd::ReleasePill {
            pill_ttl_ms: PILL_CAPTION_TTL_MS,
            cloud_ttl_ms: CLOUD_PRESENCE_TTL_MS,
        });
    }

    pub fn touch_presence(&self) {
        self.push_cmd(OverlayCmd::TouchPresence {
            ttl_ms: CLOUD_PRESENCE_TTL_MS,
        });
    }

    pub fn clear(&self) {
        self.push_cmd(OverlayCmd::ClearAll);
    }

    pub fn set_hud(&self, state: HudState, label: Option<String>, ttl_ms: u32) {
        self.push_cmd(OverlayCmd::SetHud {
            state,
            label,
            ttl_ms,
        });
    }

    pub fn show_aborted(&self) {
        self.push_cmd(OverlayCmd::ShowAborted {
            ttl_ms: ABORT_DEFAULT_TTL_MS,
        });
    }

    pub fn show_with_state(
        &self,
        state: HudState,
        items: Vec<OverlayItem>,
        label: Option<String>,
        ttl_ms: u32,
    ) {
        self.push_cmd(OverlayCmd::ShowWithState {
            state,
            items,
            label,
            hud_ttl_ms: ttl_ms,
            annot_ttl_ms: ttl_ms,
        });
    }

    fn push_cmd(&self, cmd: OverlayCmd) {
        if let Ok(mut q) = self.pending.lock() {
            q.push(cmd);
        }
        let raw = self.hwnd_pill.load(Ordering::Acquire);
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(raw as *mut std::ffi::c_void),
                    WM_OVERLAY_UPDATE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

pub fn parse_hex_color(hex: Option<&str>, default: [u8; 3]) -> [u8; 3] {
    let s = match hex {
        Some(v) => v.trim().trim_start_matches('#'),
        None => return default,
    };
    if s.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&s[0..2], 16),
            u8::from_str_radix(&s[2..4], 16),
            u8::from_str_radix(&s[4..6], 16),
        ) {
            return [r, g, b];
        }
    }
    default
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------------------
// Pure Geometry, Easing, Blending & Cloud Morph Math
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PixelRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl PixelRect {
    fn from_ltrb(l: i32, t: i32, r: i32, b: i32) -> Option<Self> {
        let w = r.saturating_sub(l);
        let h = b.saturating_sub(t);
        if w > 0 && h > 0 {
            Some(Self { x: l, y: t, w, h })
        } else {
            None
        }
    }

    fn right(self) -> i32 {
        self.x.saturating_add(self.w)
    }

    fn bottom(self) -> i32 {
        self.y.saturating_add(self.h)
    }
}

fn union_rect(a: Option<PixelRect>, b: PixelRect) -> PixelRect {
    match a {
        None => b,
        Some(cur) => {
            let l = cur.x.min(b.x);
            let t = cur.y.min(b.y);
            let r = cur.right().max(b.right());
            let bt = cur.bottom().max(b.bottom());
            PixelRect {
                x: l,
                y: t,
                w: (r - l).max(1),
                h: (bt - t).max(1),
            }
        }
    }
}

fn clamp_rect(r: PixelRect, bounds: PixelRect) -> Option<PixelRect> {
    let l = r.x.max(bounds.x);
    let t = r.y.max(bounds.y);
    let ri = r.right().min(bounds.right());
    let bt = r.bottom().min(bounds.bottom());
    PixelRect::from_ltrb(l, t, ri, bt)
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

#[inline]
fn ease_out_back_soft(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    let c1 = 1.15;
    let c3 = c1 + 1.0;
    let u = x - 1.0;
    1.0 + c3 * u * u * u + c1 * u * u
}

#[inline]
fn smoothstep01(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

#[inline]
fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn lerp_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let tc = t.clamp(0.0, 1.0);
    [
        (a[0] as f32 + (b[0] as f32 - a[0] as f32) * tc)
            .round()
            .clamp(0.0, 255.0) as u8,
        (a[1] as f32 + (b[1] as f32 - a[1] as f32) * tc)
            .round()
            .clamp(0.0, 255.0) as u8,
        (a[2] as f32 + (b[2] as f32 - a[2] as f32) * tc)
            .round()
            .clamp(0.0, 255.0) as u8,
    ]
}

#[inline]
fn div255(v: u32) -> u32 {
    (v + 128 + ((v + 128) >> 8)) >> 8
}

#[inline]
fn abort_shake_dx(t_sec: f32, scale: f32) -> f32 {
    if t_sec <= 0.0 || t_sec >= ABORT_SHAKE_S {
        return 0.0;
    }
    let decay = 1.0 - t_sec / ABORT_SHAKE_S;
    (t_sec * TAU * 15.0).sin() * 5.0 * scale * decay * decay
}

#[inline]
fn rounded_rect_sdf(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - hx;
    let qy = (py - cy).abs() - hy;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline]
fn dist_to_seg(px: f32, py: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    let vx = x2 - x1;
    let vy = y2 - y1;
    let l2 = vx * vx + vy * vy;
    if l2 < 1e-4 {
        return (px - x1).hypot(py - y1);
    }
    let t = (((px - x1) * vx + (py - y1) * vy) / l2).clamp(0.0, 1.0);
    (px - (x1 + t * vx)).hypot(py - (y1 + t * vy))
}

#[inline]
fn triangle_sdf(
    px: f32,
    py: f32,
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    cx: f32,
    cy: f32,
) -> f32 {
    let d0 = dist_to_seg(px, py, ax, ay, bx, by);
    let d1 = dist_to_seg(px, py, bx, by, cx, cy);
    let d2 = dist_to_seg(px, py, cx, cy, ax, ay);
    let min_d = d0.min(d1).min(d2);

    let s1 = (px - bx) * (ay - by) - (ax - bx) * (py - by);
    let s2 = (px - cx) * (by - cy) - (bx - cx) * (py - cy);
    let s3 = (px - ax) * (cy - ay) - (cx - ax) * (py - ay);
    let has_neg = s1 < 0.0 || s2 < 0.0 || s3 < 0.0;
    let has_pos = s1 > 0.0 || s2 > 0.0 || s3 > 0.0;
    if !(has_neg && has_pos) {
        -min_d
    } else {
        min_d
    }
}

#[inline]
fn blend_premul_idx(buf: &mut [u8], idx: usize, rgb: [u8; 3], a: u8) {
    if a == 0 {
        return;
    }
    let sa = a as u32;
    if sa == 255 {
        buf[idx] = rgb[2];
        buf[idx + 1] = rgb[1];
        buf[idx + 2] = rgb[0];
        buf[idx + 3] = 255;
        return;
    }
    let inv = 255 - sa;
    buf[idx] = div255(rgb[2] as u32 * sa + buf[idx] as u32 * inv).min(255) as u8;
    buf[idx + 1] = div255(rgb[1] as u32 * sa + buf[idx + 1] as u32 * inv).min(255) as u8;
    buf[idx + 2] = div255(rgb[0] as u32 * sa + buf[idx + 2] as u32 * inv).min(255) as u8;
    buf[idx + 3] = (sa + div255(buf[idx + 3] as u32 * inv)).min(255) as u8;
}

#[inline]
fn blend_premul_u8(buf: &mut [u8], stride: i32, h: i32, x: i32, y: i32, rgb: [u8; 3], a: u8) {
    if x < 0 || y < 0 || x >= stride || y >= h || a == 0 {
        return;
    }
    let idx = ((y as usize) * (stride as usize) + (x as usize)) * 4;
    if idx + 3 < buf.len() {
        blend_premul_idx(buf, idx, rgb, a);
    }
}

#[inline]
fn blend_premul_f32(
    buf: &mut [u8],
    stride: i32,
    w: i32,
    h: i32,
    x: i32,
    y: i32,
    rgb: [u8; 3],
    a: f32,
) {
    if x < 0 || y < 0 || x >= w || y >= h || a <= 0.002 {
        return;
    }
    let au = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
    blend_premul_u8(buf, stride, h, x, y, rgb, au);
}

#[inline]
fn build_gamma_lut(gamma: f32) -> [u8; 256] {
    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let n = i as f32 / 255.0;
        *slot = (n.powf(gamma) * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    lut
}

// ---------------------------------------------------------------------------
// Exact Antigravity A-Arch Supersampled Vector Glyph Mask
// SVG path (viewBox 0 0 24 24):
// M21.751 22.607c1.34 1.005 3.35.335 1.508-1.508C17.73 15.74 18.904 1 12.037 1
// 5.17 1 6.342 15.74.815 21.1c-2.01 2.009.167 2.511 1.507 1.506
// 5.192-3.517 4.857-9.714 9.715-9.714 4.857 0 4.522 6.197 9.714 9.715z
// ---------------------------------------------------------------------------

struct ArchMask {
    scale_milli: i32,
    w: i32,
    h: i32,
    alpha: Vec<u8>,
    shadow: Vec<u8>,
}

fn eval_cubic(p0: [f32; 2], c1: [f32; 2], c2: [f32; 2], p3: [f32; 2], t: f32) -> [f32; 2] {
    let u = 1.0 - t;
    let u2 = u * u;
    let u3 = u2 * u;
    let t2 = t * t;
    let t3 = t2 * t;
    [
        u3 * p0[0] + 3.0 * u2 * t * c1[0] + 3.0 * u * t2 * c2[0] + t3 * p3[0],
        u3 * p0[1] + 3.0 * u2 * t * c1[1] + 3.0 * u * t2 * c2[1] + t3 * p3[1],
    ]
}

fn build_antigravity_arch_polygon() -> Vec<[f32; 2]> {
    let segs: [([f32; 2], [f32; 2], [f32; 2], [f32; 2]); 6] = [
        (
            [21.751, 22.607],
            [23.091, 23.612],
            [25.101, 22.942],
            [23.259, 21.099],
        ),
        (
            [23.259, 21.099],
            [17.730, 15.740],
            [18.904, 1.000],
            [12.037, 1.000],
        ),
        (
            [12.037, 1.000],
            [5.170, 1.000],
            [6.342, 15.740],
            [0.815, 21.100],
        ),
        (
            [0.815, 21.100],
            [-1.195, 23.109],
            [0.982, 23.611],
            [2.322, 22.606],
        ),
        (
            [2.322, 22.606],
            [7.514, 19.089],
            [7.179, 12.892],
            [12.037, 12.892],
        ),
        (
            [12.037, 12.892],
            [16.894, 12.892],
            [16.559, 19.089],
            [21.751, 22.607],
        ),
    ];

    const STEPS: usize = 28;
    let mut pts = Vec::with_capacity(segs.len() * STEPS);
    for (p0, c1, c2, p3) in segs {
        for i in 0..STEPS {
            pts.push(eval_cubic(p0, c1, c2, p3, i as f32 / STEPS as f32));
        }
    }
    pts
}

#[inline]
fn point_in_polygon(px: f32, py: f32, poly: &[[f32; 2]]) -> bool {
    let mut inside = false;
    let n = poly.len();
    let mut j = n - 1;
    for i in 0..n {
        let xi = poly[i][0];
        let yi = poly[i][1];
        let xj = poly[j][0];
        let yj = poly[j][1];
        if ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

impl ArchMask {
    fn build(scale: f32) -> Self {
        let poly = build_antigravity_arch_polygon();
        let target_h = ARCH_HEIGHT_LOGICAL * scale;
        let svg_h = 22.15f32; // y roughly 1.0..23.15
        let svg_cx = 12.037f32;
        let svg_cy = 12.02f32;
        let px_per_unit = target_h / svg_h;

        let w = ((26.0 * px_per_unit).ceil() as i32 + 6).max(16);
        let h = ((25.0 * px_per_unit).ceil() as i32 + 6).max(16);
        let half_w = w as f32 * 0.5;
        let half_h = h as f32 * 0.5;

        const SS: usize = 6; // 6x6 = 36x supersampled anti-aliasing
        let inv_ss = 1.0 / SS as f32;
        let mut alpha = vec![0u8; (w * h) as usize];

        for py in 0..h {
            for px in 0..w {
                let mut hits = 0u32;
                for sy in 0..SS {
                    let oy = (sy as f32 + 0.5) * inv_ss;
                    let svg_y = svg_cy + (py as f32 + oy - half_h) / px_per_unit;
                    if !(0.6..=23.6).contains(&svg_y) {
                        continue;
                    }
                    for sx in 0..SS {
                        let ox = (sx as f32 + 0.5) * inv_ss;
                        let svg_x = svg_cx + (px as f32 + ox - half_w) / px_per_unit;
                        if point_in_polygon(svg_x, svg_y, &poly) {
                            hits += 1;
                        }
                    }
                }
                if hits > 0 {
                    alpha[(py * w + px) as usize] =
                        ((hits as f32 / (SS * SS) as f32) * 255.0).round() as u8;
                }
            }
        }

        // Soft 3x3 blurred shadow mask behind the arch for legibility over yellow apex.
        let mut shadow = vec![0u8; (w * h) as usize];
        let mut tmp = vec![0u32; (w * h) as usize];
        for py in 0..h {
            for px in 0..w {
                let mut sum = 0u32;
                let mut cnt = 0u32;
                for dx in -1..=1 {
                    let x = px + dx;
                    if x >= 0 && x < w {
                        sum += alpha[(py * w + x) as usize] as u32;
                        cnt += 1;
                    }
                }
                tmp[(py * w + px) as usize] = sum / cnt.max(1);
            }
        }
        for py in 0..h {
            for px in 0..w {
                let mut sum = 0u32;
                let mut cnt = 0u32;
                for dy in -1..=1 {
                    let y = py + dy;
                    if y >= 0 && y < h {
                        sum += tmp[(y * w + px) as usize];
                        cnt += 1;
                    }
                }
                shadow[(py * w + px) as usize] = (sum / cnt.max(1)) as u8;
            }
        }

        Self {
            scale_milli: (scale * 1000.0).round() as i32,
            w,
            h,
            alpha,
            shadow,
        }
    }
}

// ---------------------------------------------------------------------------
// Feathered 7-Lobe Living Cloud + Antigravity Swirling Mesh Renderer
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct MeshBlob {
    base_x: f32,
    base_y: f32,
    orbit_rx: f32,
    orbit_ry: f32,
    orbit_spd: f32,
    phase: f32,
    inv_2sigma2: f32,
    weight: f32,
    color: [f32; 3],
}

fn official_mesh_blobs() -> [MeshBlob; 5] {
    let mk_col = |c: [u8; 3]| [c[0] as f32, c[1] as f32, c[2] as f32];
    let yellow_warm = lerp_rgb(AG_YELLOW, AG_AMBER, 0.16);
    [
        // Top-left / top warm yellow-gold
        MeshBlob {
            base_x: -0.22,
            base_y: -0.58,
            orbit_rx: 0.14,
            orbit_ry: 0.08,
            orbit_spd: 0.72,
            phase: 0.3,
            inv_2sigma2: 1.0 / (2.0 * 0.52 * 0.52),
            weight: 1.50,
            color: mk_col(yellow_warm),
        },
        // Upper-right / right coral red
        MeshBlob {
            base_x: 0.60,
            base_y: -0.10,
            orbit_rx: 0.10,
            orbit_ry: 0.15,
            orbit_spd: -0.63,
            phase: 1.4,
            inv_2sigma2: 1.0 / (2.0 * 0.52 * 0.52),
            weight: 1.52,
            color: mk_col(AG_CORAL),
        },
        // Left / mid-left emerald green
        MeshBlob {
            base_x: -0.60,
            base_y: 0.14,
            orbit_rx: 0.10,
            orbit_ry: 0.14,
            orbit_spd: 0.58,
            phase: 2.8,
            inv_2sigma2: 1.0 / (2.0 * 0.54 * 0.54),
            weight: 1.34,
            color: mk_col(AG_GREEN),
        },
        // Bottom deep Google blue
        MeshBlob {
            base_x: -0.02,
            base_y: 0.62,
            orbit_rx: 0.16,
            orbit_ry: 0.09,
            orbit_spd: -0.52,
            phase: 4.1,
            inv_2sigma2: 1.0 / (2.0 * 0.58 * 0.58),
            weight: 1.58,
            color: mk_col(AG_BLUE),
        },
        // Lower-right / center soft periwinkle highlight
        MeshBlob {
            base_x: 0.30,
            base_y: 0.30,
            orbit_rx: 0.16,
            orbit_ry: 0.12,
            orbit_spd: 0.85,
            phase: 5.2,
            inv_2sigma2: 1.0 / (2.0 * 0.56 * 0.56),
            weight: 0.86,
            color: mk_col(AG_PERIWINKLE),
        },
    ]
}

fn cloud_contour_table(
    r_base: f32,
    time_s: f32,
    voice: f32,
    abort_blend: f32,
) -> ([f32; ANGLE_BINS], f32, f32) {
    let v = voice.clamp(0.0, 1.0);
    // Slight breathing expansion during speech + calm idle pulse + brief abort puff.
    let breath = 1.0 + 0.022 * (time_s * 1.45).sin() + v * 0.15 + abort_blend * 0.06;
    // Primary 7-lobe scalloped undulation swells organically with voice energy.
    let amp7 = 0.075 + v * 0.13;
    let phi7 = time_s * (0.48 + v * 0.95);
    let phi2 = -time_s * (1.10 + v * 3.80);
    let phi3 = time_s * (1.65 + v * 5.10);
    let phi5 = -time_s * (0.85 + v * 2.40);
    // Voice modulates per-lobe phase subtly so syllables ripple asymmetrically.
    let phase_mod_amp = 0.08 + v * 0.34;
    let h2_amp = 0.014 + v * 0.062;
    let h3_amp = 0.010 + v * 0.052;
    let h5_amp = 0.014 + v * 0.030;

    let r_norm = r_base * breath;
    let mut table = [0.0f32; ANGLE_BINS];
    let mut max_r = 0.0f32;
    for (i, slot) in table.iter_mut().enumerate() {
        let ang = (i as f32 / ANGLE_BINS as f32) * TAU - PI;
        let lobe_phase = 7.0 * ang + phi7 + phase_mod_amp * (2.0 * ang + phi2).sin();
        let lobe7 = lobe_phase.cos() * amp7;
        let h2 = (2.0 * ang + phi2).sin() * h2_amp;
        let h3 = (3.0 * ang + phi3).cos() * h3_amp;
        let h5 = (5.0 * ang + phi5).sin() * h5_amp;
        let r = r_norm * (1.0 + lobe7 + h2 + h3 + h5);
        *slot = r;
        if r > max_r {
            max_r = r;
        }
    }
    (table, r_norm, max_r)
}

#[allow(clippy::too_many_arguments)]
fn draw_feathered_cloud(
    buf: &mut [u8],
    stride: i32,
    buf_w: i32,
    buf_h: i32,
    cx: f32,
    cy: f32,
    scale: f32,
    time_s: f32,
    mesh_phase: f32,
    voice: f32,
    abort_blend: f32,
    master_alpha: f32,
    arch: &ArchMask,
) {
    if master_alpha <= 0.002 {
        return;
    }
    let v = voice.clamp(0.0, 1.0);
    let r_base = CLOUD_CORE_R_LOGICAL * scale;
    let feather_in = CLOUD_FEATHER_IN_LOGICAL * scale;
    let feather_out = CLOUD_FEATHER_OUT_LOGICAL * scale;
    let feather_span = feather_in + feather_out;

    let (radii, r_norm, max_r) = cloud_contour_table(r_base, time_s, v, abort_blend);
    let inv_r_norm = 1.0 / r_norm.max(1.0);
    let bound_r = max_r + feather_out;

    let x0 = ((cx - bound_r).floor() as i32).max(0);
    let x1 = ((cx + bound_r).ceil() as i32).min(buf_w - 1);
    let y0 = ((cy - bound_r).floor() as i32).max(0);
    let y1 = ((cy + bound_r).ceil() as i32).min(buf_h - 1);

    // Precompute moving mesh blob centers (swirl accelerated by voice).
    let base_blobs = official_mesh_blobs();
    let mut bpos = [(0.0f32, 0.0f32); 5];
    for (i, b) in base_blobs.iter().enumerate() {
        let ang = mesh_phase * b.orbit_spd + b.phase;
        // Slight overall gentle rotation of the mesh palette around the cloud core.
        let swirl = mesh_phase * 0.24;
        let cs = swirl.cos();
        let sn = swirl.sin();
        let px = b.base_x + b.orbit_rx * ang.cos();
        let py = b.base_y + b.orbit_ry * ang.sin();
        bpos[i] = (px * cs - py * sn, px * sn + py * cs);
    }

    let inv_tau = 1.0 / TAU;
    let bins_f = ANGLE_BINS as f32;
    let bound_r2 = bound_r * bound_r;
    let coral_core = [252.0f32, 65.0, 61.0]; // #FC413D
    let coral_hi = [255.0f32, 118.0, 102.0];
    let coral_deep = [218.0f32, 38.0, 44.0];

    for py in y0..=y1 {
        let dy = py as f32 + 0.5 - cy;
        let dy2 = dy * dy;
        let ny = dy * inv_r_norm;
        let row = (py as usize) * (stride as usize) * 4;

        for px in x0..=x1 {
            let dx = px as f32 + 0.5 - cx;
            let dist2 = dx * dx + dy2;
            if dist2 >= bound_r2 {
                continue;
            }
            let dist = dist2.sqrt();
            let ang_u = (dy.atan2(dx) + PI) * inv_tau; // [0, 1]
            let fidx = ang_u * bins_f;
            let i0 = (fidx as usize) & (ANGLE_BINS - 1);
            let i1 = (i0 + 1) & (ANGLE_BINS - 1);
            let frac = fidx - fidx.floor();
            let r_lobe = radii[i0] + (radii[i1] - radii[i0]) * frac;

            let sd = dist - r_lobe;
            if sd >= feather_out {
                continue;
            }

            // Smooth C2 volumetric mist dissipation — ZERO hard edge, ZERO white rim!
            let shape_a = if sd <= -feather_in {
                0.98
            } else {
                let t = ((sd + feather_in) / feather_span).clamp(0.0, 1.0);
                let s = 1.0 - smoothstep01(t);
                0.98 * s.powf(1.30)
            };
            let a = shape_a * master_alpha;
            if a <= 0.003 {
                continue;
            }

            let nx = dx * inv_r_norm;
            let mut rgb = if abort_blend < 0.999 {
                let mut sr = 0.0f32;
                let mut sg = 0.0f32;
                let mut sb = 0.0f32;
                let mut sw = 0.0f32;
                for (i, b) in base_blobs.iter().enumerate() {
                    let ddx = nx - bpos[i].0;
                    let ddy = ny - bpos[i].1;
                    let w = b.weight * (-(ddx * ddx + ddy * ddy) * b.inv_2sigma2).exp();
                    sr += b.color[0] * w;
                    sg += b.color[1] * w;
                    sb += b.color[2] * w;
                    sw += w;
                }
                if sw > 1e-4 {
                    [sr / sw, sg / sw, sb / sw]
                } else {
                    [49.0, 134.0, 255.0]
                }
            } else {
                coral_core
            };

            // Gentle internal vibrancy in core (NEVER applied to feather edge -> zero white halo!).
            if abort_blend < 0.999 {
                let norm_d = (dist * inv_r_norm).clamp(0.0, 1.5);
                if norm_d < 0.72 {
                    let glow = (1.0 - norm_d / 0.72) * 0.08;
                    rgb[0] = lerp_f32(rgb[0], 242.0, glow);
                    rgb[1] = lerp_f32(rgb[1], 248.0, glow);
                    rgb[2] = lerp_f32(rgb[2], 255.0, glow);
                }
            }

            if abort_blend > 0.001 {
                let rad_t = (dist * inv_r_norm).clamp(0.0, 1.2);
                let shimmer = ((nx * 1.4 - ny * 1.1) * 0.5 + 0.5).clamp(0.0, 1.0);
                let cr = lerp_f32(coral_hi[0], coral_deep[0], (rad_t * 0.65 + (1.0 - shimmer) * 0.35).clamp(0.0, 1.0));
                let cg = lerp_f32(coral_hi[1], coral_deep[1], (rad_t * 0.75 + (1.0 - shimmer) * 0.25).clamp(0.0, 1.0));
                let cb = lerp_f32(coral_hi[2], coral_deep[2], (rad_t * 0.70 + (1.0 - shimmer) * 0.30).clamp(0.0, 1.0));
                rgb[0] = lerp_f32(rgb[0], cr, abort_blend);
                rgb[1] = lerp_f32(rgb[1], cg, abort_blend);
                rgb[2] = lerp_f32(rgb[2], cb, abort_blend);
            }

            let out_rgb = [
                rgb[0].round().clamp(0.0, 255.0) as u8,
                rgb[1].round().clamp(0.0, 255.0) as u8,
                rgb[2].round().clamp(0.0, 255.0) as u8,
            ];
            let au = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
            if au > 0 {
                blend_premul_idx(buf, row + (px as usize) * 4, out_rgb, au);
            }
        }
    }

    // Subtle frosted-white Antigravity A-arch glyph anchored inside cloud center.
    let arch_scale = 1.0 + v * 0.045 + abort_blend * 0.04;
    let arch_cx = cx;
    let arch_cy = cy - 0.5 * scale;
    let inv_as = 1.0 / arch_scale;
    let draw_hw = (arch.w as f32 * 0.5 * arch_scale).ceil() as i32 + 2;
    let draw_hh = (arch.h as f32 * 0.5 * arch_scale).ceil() as i32 + 2;
    let ax0 = (arch_cx as i32 - draw_hw).max(0);
    let ax1 = (arch_cx as i32 + draw_hw).min(buf_w - 1);
    let ay0 = (arch_cy as i32 - draw_hh).max(0);
    let ay1 = (arch_cy as i32 + draw_hh).min(buf_h - 1);
    let sh_off_y = 1.0 * scale;

    for py in ay0..=ay1 {
        let fy = py as f32 + 0.5;
        let row = (py as usize) * (stride as usize) * 4;
        let v_frac = ((fy - (arch_cy - arch.h as f32 * 0.5 * arch_scale))
            / (arch.h as f32 * arch_scale).max(1.0))
        .clamp(0.0, 1.0);
        // Glassy top-to-bottom frost: crisper white at apex, slightly translucent at feet.
        let glyph_opacity =
            lerp_f32(0.93, 0.74, v_frac) * (1.0 - abort_blend * 0.04) + abort_blend * 0.08;
        let glyph_rgb = lerp_rgb([255, 255, 255], [240, 246, 255], v_frac * (1.0 - abort_blend));

        for px in ax0..=ax1 {
            let fx = px as f32 + 0.5;
            let idx = row + (px as usize) * 4;

            // Tiny soft shadow behind the A-arch for crisp separation on bright yellow lobe.
            let sh_u = (fx - arch_cx) * inv_as + arch.w as f32 * 0.5 - 0.5;
            let sh_v = (fy - sh_off_y - arch_cy) * inv_as + arch.h as f32 * 0.5 - 0.5;
            let sa = sample_bilinear_u8(&arch.shadow, arch.w, arch.h, sh_u, sh_v);
            if sa > 0.004 {
                let sha = (sa * 0.16 * master_alpha * (1.0 - abort_blend * 0.25) * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                blend_premul_idx(buf, idx, SHADOW_INK, sha);
            }

            let u = (fx - arch_cx) * inv_as + arch.w as f32 * 0.5 - 0.5;
            let vv = (fy - arch_cy) * inv_as + arch.h as f32 * 0.5 - 0.5;
            let cov = sample_bilinear_u8(&arch.alpha, arch.w, arch.h, u, vv);
            if cov > 0.004 {
                let ga = (cov * glyph_opacity.clamp(0.0, 1.0) * master_alpha * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                blend_premul_idx(buf, idx, glyph_rgb, ga);
            }
        }
    }
}

#[inline]
fn sample_bilinear_u8(src: &[u8], w: i32, h: i32, u: f32, v: f32) -> f32 {
    if u < -0.5 || v < -0.5 || u > (w - 1) as f32 + 0.5 || v > (h - 1) as f32 + 0.5 {
        return 0.0;
    }
    let uc = u.clamp(0.0, (w - 1).max(0) as f32);
    let vc = v.clamp(0.0, (h - 1).max(0) as f32);
    let x0 = uc.floor() as i32;
    let y0 = vc.floor() as i32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = uc - x0 as f32;
    let fy = vc - y0 as f32;
    let wu = w as usize;
    let p00 = src[y0 as usize * wu + x0 as usize] as f32;
    let p10 = src[y0 as usize * wu + x1 as usize] as f32;
    let p01 = src[y1 as usize * wu + x0 as usize] as f32;
    let p11 = src[y1 as usize * wu + x1 as usize] as f32;
    let top = p00 + (p10 - p00) * fx;
    let bot = p01 + (p11 - p01) * fx;
    (top + (bot - top) * fy) / 255.0
}

// ---------------------------------------------------------------------------
// Tucked Frosted Light Pill Renderer (rgba(243,246,250,0.94), H=30px, no border)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn draw_tucked_light_pill(
    buf: &mut [u8],
    stride: i32,
    buf_w: i32,
    buf_h: i32,
    cx: f32,
    pill_top: f32,
    pill_w: f32,
    pill_h: f32,
    scale: f32,
    alpha: f32,
) {
    if alpha <= 0.002 || pill_w < 8.0 || pill_h < 8.0 {
        return;
    }
    let r = pill_h * 0.5;
    let cy = pill_top + r;
    let hx = (pill_w * 0.5 - r).max(0.0);

    let sh_off_y = 3.2 * scale;
    let sh_spread = 9.0 * scale;
    let pad_x = (sh_spread + 2.0).ceil() as i32;
    let pad_top = (6.0 * scale).ceil() as i32;
    let pad_bot = (sh_off_y + sh_spread + 2.0).ceil() as i32;

    let x0 = ((cx - pill_w * 0.5).floor() as i32 - pad_x).max(0);
    let x1 = ((cx + pill_w * 0.5).ceil() as i32 + pad_x).min(buf_w - 1);
    let y0 = (pill_top.floor() as i32 - pad_top).max(0);
    let y1 = ((pill_top + pill_h).ceil() as i32 + pad_bot).min(buf_h - 1);

    for py in y0..=y1 {
        let fy = py as f32 + 0.5;
        let row = (py as usize) * (stride as usize) * 4;
        for px in x0..=x1 {
            let fx = px as f32 + 0.5;
            let idx = row + (px as usize) * 4;

            // Soft natural ambient drop shadow beneath the frosted pill.
            let ds = rounded_rect_sdf(fx, fy - sh_off_y, cx, cy, hx, 0.0, r);
            if ds < sh_spread {
                let st = (1.0 - (ds.max(-1.0) + 1.0) / (sh_spread + 1.0)).clamp(0.0, 1.0);
                let sha = st * st * 0.145 * alpha;
                if sha > 0.002 {
                    blend_premul_idx(buf, idx, SHADOW_INK, (sha * 255.0).round() as u8);
                }
            }

            let d = rounded_rect_sdf(fx, fy, cx, cy, hx, 0.0, r);
            if d <= 0.5 {
                let cov = (0.5 - d).clamp(0.0, 1.0);
                let fa = cov * PILL_BG_ALPHA * alpha;
                blend_premul_idx(buf, idx, PILL_BG, (fa * 255.0).round() as u8);
            }
            // Whisper-thin hairline purely to separate white frosted pill on pure white desktops (NO neon!).
            let edge_cov = (0.5 - (d.abs() - 0.35 * scale)).clamp(0.0, 1.0);
            if edge_cov > 0.0 {
                let ea = edge_cov * 0.075 * alpha;
                blend_premul_idx(buf, idx, SHADOW_INK, (ea * 255.0).round() as u8);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unified Cloud + Optional Tucked Pill Frame Renderer (shared with #[test]!)
// ---------------------------------------------------------------------------

struct CloudPillFrameParams<'a> {
    scale: f32,
    time_s: f32,
    mesh_phase: f32,
    voice: f32,
    abort_blend: f32,
    master_alpha: f32,
    pill_reveal: f32, // 0.0 = hidden (cloud-only), 1.0 = fully tucked out
    pill_text: Option<&'a str>,
    shake_dx: f32,
}

fn measure_pill_width(text_w: i32, scale: f32) -> f32 {
    let pad_x = PILL_PAD_X_LOGICAL * scale;
    let raw = text_w as f32 + pad_x * 2.0;
    raw.max(64.0 * scale)
}

#[allow(clippy::too_many_arguments)]
unsafe fn render_cloud_pill_into_surface(
    hdc_screen: HDC,
    buf: &mut [u8],
    stride: i32,
    win_w: i32,
    win_h: i32,
    arch: &ArchMask,
    text_cache: &mut TextCache,
    params: &CloudPillFrameParams<'_>,
) {
    let scale = params.scale;
    let max_text_w = (280.0 * scale).round() as i32;
    let cx = win_w as f32 * 0.5 + params.shake_dx;
    let cloud_cy = CLOUD_CENTER_Y_LOGICAL * scale;

    // 1. Draw tucked light frosted pill FIRST (so the feathered cloud sits naturally on top!).
    if params.pill_reveal > 0.005 {
        if let Some(label) = params.pill_text.filter(|s| !s.trim().is_empty()) {
            if let Some((tw, th)) =
                text_cache.measure(hdc_screen, label, FontKind::PillLabel, max_text_w, scale)
            {
                let eased = ease_out_back_soft(params.pill_reveal).clamp(0.0, 1.08);
                let pill_alpha = (params.master_alpha * ease_out_cubic(params.pill_reveal))
                    .clamp(0.0, 1.0);
                let target_w = measure_pill_width(tw, scale);
                let pill_w = lerp_f32(target_w * 0.86, target_w, eased.min(1.0));
                let pill_h = PILL_H_LOGICAL * scale;
                let slide_y = lerp_f32(-9.0 * scale, 0.0, eased);
                let voice_push = params.voice.clamp(0.0, 1.0) * 5.0 * scale;
                let pill_top =
                    (CLOUD_CENTER_Y_LOGICAL + CLOUD_CORE_R_LOGICAL - PILL_OVERLAP_LOGICAL) * scale
                        + slide_y
                        + voice_push;

                draw_tucked_light_pill(
                    buf,
                    stride,
                    win_w,
                    win_h,
                    cx,
                    pill_top,
                    pill_w,
                    pill_h,
                    scale,
                    pill_alpha,
                );

                // Crisp dark #111827 Segoe UI Russian label centered symmetrically.
                if pill_alpha > 0.08 {
                    let tx = (cx - tw as f32 * 0.5).round() as i32;
                    let ty = (pill_top + (pill_h - th as f32) * 0.5 + 0.5 * scale).round() as i32;
                    let text_a = ((pill_alpha * 255.0).round().clamp(0.0, 255.0)) as u8;
                    text_cache.blit(
                        hdc_screen,
                        buf,
                        stride,
                        win_h,
                        tx,
                        ty,
                        label,
                        FontKind::PillLabel,
                        max_text_w,
                        scale,
                        PILL_INK,
                        text_a,
                    );
                }
            }
        }
    }

    // 2. Draw feathered living Antigravity cloud + frosted A-arch ON TOP!
    draw_feathered_cloud(
        buf,
        stride,
        win_w,
        win_h,
        cx,
        cloud_cy,
        scale,
        params.time_s,
        params.mesh_phase,
        params.voice,
        params.abort_blend,
        params.master_alpha,
        arch,
    );
}

// ---------------------------------------------------------------------------
// Annotation Geometry Helpers
// ---------------------------------------------------------------------------

#[inline]
fn badge_anchor_clamped(
    pref_x: i32,
    pref_y: i32,
    bw: i32,
    bh: i32,
    bounds: PixelRect,
    pad: i32,
) -> (i32, i32) {
    let min_x = bounds.x + pad;
    let max_x = (bounds.right() - bw - pad).max(min_x);
    let min_y = bounds.y + pad;
    let max_y = (bounds.bottom() - bh - pad).max(min_y);
    (pref_x.clamp(min_x, max_x), pref_y.clamp(min_y, max_y))
}

#[inline]
fn badge_dimensions(text_w: i32, scale: f32) -> (i32, i32) {
    let h = (26.0 * scale).round().max(18.0) as i32;
    let pad_x = (11.0 * scale).round().max(6.0) as i32;
    let w = (text_w + pad_x * 2).max(h);
    (w, h)
}

fn compute_annot_bbox_with_sizes(
    items: &[OverlayItem],
    badge_sizes: &[Option<(i32, i32)>],
    scale: f32,
    virt: PixelRect,
) -> Option<PixelRect> {
    if items.is_empty() {
        return None;
    }
    let glow_pad = (16.0 * scale).ceil() as i32;
    let edge_margin = (8.0 * scale).round() as i32;
    let mut acc: Option<PixelRect> = None;

    for (idx, item) in items.iter().enumerate() {
        let bsz = badge_sizes.get(idx).copied().flatten();
        match item {
            OverlayItem::Pulse { x, y, .. } => {
                let r = (38.0 * scale).ceil() as i32 + glow_pad;
                acc = Some(union_rect(
                    acc,
                    PixelRect {
                        x: x - r,
                        y: y - r,
                        w: r * 2 + 1,
                        h: r * 2 + 1,
                    },
                ));
                if let Some((bw, bh)) = bsz {
                    let (bx, by) = badge_anchor_clamped(
                        x + (24.0 * scale).round() as i32,
                        y - bh / 2,
                        bw,
                        bh,
                        virt,
                        edge_margin,
                    );
                    acc = Some(union_rect(
                        acc,
                        PixelRect {
                            x: bx - 6,
                            y: by - 6,
                            w: bw + 12,
                            h: bh + 12,
                        },
                    ));
                }
            }
            OverlayItem::Circle { x, y, r, .. } => {
                let rad = (*r).clamp(10, 400);
                let pad = rad + (4.0 * scale).ceil() as i32 + glow_pad;
                acc = Some(union_rect(
                    acc,
                    PixelRect {
                        x: x - pad,
                        y: y - pad,
                        w: pad * 2 + 1,
                        h: pad * 2 + 1,
                    },
                ));
                if let Some((bw, bh)) = bsz {
                    let (bx, by) = badge_anchor_clamped(
                        x - bw / 2,
                        y - rad - bh - (10.0 * scale).round() as i32,
                        bw,
                        bh,
                        virt,
                        edge_margin,
                    );
                    acc = Some(union_rect(
                        acc,
                        PixelRect {
                            x: bx - 6,
                            y: by - 6,
                            w: bw + 12,
                            h: bh + 12,
                        },
                    ));
                }
            }
            OverlayItem::Box { x, y, w, h, .. } => {
                let bw_box = (*w).max(4);
                let bh_box = (*h).max(4);
                acc = Some(union_rect(
                    acc,
                    PixelRect {
                        x: x - glow_pad,
                        y: y - glow_pad,
                        w: bw_box + glow_pad * 2,
                        h: bh_box + glow_pad * 2,
                    },
                ));
                if let Some((bw, bh)) = bsz {
                    let (bx, by) = badge_anchor_clamped(
                        *x,
                        y - bh - (8.0 * scale).round() as i32,
                        bw,
                        bh,
                        virt,
                        edge_margin,
                    );
                    acc = Some(union_rect(
                        acc,
                        PixelRect {
                            x: bx - 6,
                            y: by - 6,
                            w: bw + 12,
                            h: bh + 12,
                        },
                    ));
                }
            }
            OverlayItem::Arrow { x1, y1, x2, y2, .. } => {
                let pad = (26.0 * scale).ceil() as i32;
                let l = (*x1).min(*x2) - pad;
                let t = (*y1).min(*y2) - pad;
                let r = (*x1).max(*x2) + pad;
                let b = (*y1).max(*y2) + pad;
                acc = Some(union_rect(
                    acc,
                    PixelRect {
                        x: l,
                        y: t,
                        w: (r - l).max(1),
                        h: (b - t).max(1),
                    },
                ));
                if let Some((bw, bh)) = bsz {
                    let (bx, by) = badge_anchor_clamped(
                        *x1 - bw / 2,
                        y1 - bh - (10.0 * scale).round() as i32,
                        bw,
                        bh,
                        virt,
                        edge_margin,
                    );
                    acc = Some(union_rect(
                        acc,
                        PixelRect {
                            x: bx - 6,
                            y: by - 6,
                            w: bw + 12,
                            h: bh + 12,
                        },
                    ));
                }
            }
            OverlayItem::Badge { x, y, .. } => {
                if let Some((bw, bh)) = bsz {
                    let (bx, by) = badge_anchor_clamped(*x, *y, bw, bh, virt, edge_margin);
                    acc = Some(union_rect(
                        acc,
                        PixelRect {
                            x: bx - 6,
                            y: by - 6,
                            w: bw + 12,
                            h: bh + 12,
                        },
                    ));
                }
            }
        }
    }

    acc.and_then(|r| clamp_rect(r, virt))
}

// ---------------------------------------------------------------------------
// Persistent GDI DIB Surface & Cached Grayscale Text Mask Engine
// ---------------------------------------------------------------------------

struct Surface {
    hdc_mem: HDC,
    hbm: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u8,
    cap_w: i32,
    cap_h: i32,
}

impl Default for Surface {
    fn default() -> Self {
        Self {
            hdc_mem: HDC::default(),
            hbm: HBITMAP::default(),
            old_obj: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            cap_w: 0,
            cap_h: 0,
        }
    }
}

impl Surface {
    unsafe fn ensure(&mut self, hdc_screen: HDC, req_w: i32, req_h: i32) -> bool {
        if req_w <= 0 || req_h <= 0 {
            return false;
        }
        if self.hdc_mem.is_invalid() {
            self.hdc_mem = CreateCompatibleDC(hdc_screen);
            if self.hdc_mem.is_invalid() {
                return false;
            }
        }
        if req_w <= self.cap_w
            && req_h <= self.cap_h
            && !self.hbm.is_invalid()
            && !self.bits.is_null()
        {
            return true;
        }

        let new_w = ((req_w.max(self.cap_w) + 31) & !31).max(32);
        let new_h = ((req_h.max(self.cap_h) + 31) & !31).max(32);

        if !self.hbm.is_invalid() {
            let _ = SelectObject(self.hdc_mem, self.old_obj);
            let _ = DeleteObject(self.hbm);
            self.hbm = HBITMAP::default();
            self.old_obj = HGDIOBJ::default();
            self.bits = std::ptr::null_mut();
            self.cap_w = 0;
            self.cap_h = 0;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: new_w,
                biHeight: -new_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        match CreateDIBSection(self.hdc_mem, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) {
            Ok(hbm) if !hbm.is_invalid() && !bits_ptr.is_null() => {
                self.old_obj = SelectObject(self.hdc_mem, hbm);
                self.hbm = hbm;
                self.bits = bits_ptr as *mut u8;
                self.cap_w = new_w;
                self.cap_h = new_h;
                true
            }
            _ => false,
        }
    }

    #[inline]
    unsafe fn as_slice_mut(&mut self) -> &mut [u8] {
        std::slice::from_raw_parts_mut(
            self.bits,
            (self.cap_w as usize) * (self.cap_h as usize) * 4,
        )
    }

    unsafe fn clear_rect(&mut self, w: i32, h: i32) {
        let cw = w.min(self.cap_w).max(0) as usize;
        let ch = h.min(self.cap_h).max(0) as usize;
        let stride = self.cap_w as usize;
        let row_bytes = cw * 4;
        let buf = self.as_slice_mut();
        if cw == stride {
            buf[..ch * stride * 4].fill(0);
        } else {
            for y in 0..ch {
                let start = y * stride * 4;
                buf[start..start + row_bytes].fill(0);
            }
        }
    }

    unsafe fn present(&self, hwnd: HWND, dst_x: i32, dst_y: i32, w: i32, h: i32, const_alpha: u8) {
        if self.hdc_mem.is_invalid() || self.hbm.is_invalid() || w <= 0 || h <= 0 {
            return;
        }
        let pt_dst = POINT { x: dst_x, y: dst_y };
        let pt_src = POINT { x: 0, y: 0 };
        let sz = SIZE { cx: w, cy: h };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: const_alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&pt_dst),
            Some(&sz),
            self.hdc_mem,
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if !self.hdc_mem.is_invalid() {
                if !self.hbm.is_invalid() {
                    let _ = SelectObject(self.hdc_mem, self.old_obj);
                    let _ = DeleteObject(self.hbm);
                }
                let _ = DeleteDC(self.hdc_mem);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FontKind {
    PillLabel,
    Badge,
}

struct CachedText {
    text: String,
    kind: FontKind,
    max_w: i32,
    w: i32,
    h: i32,
    alpha: Vec<u8>,
    last_used: u64,
}

struct TextCache {
    scratch: Surface,
    font_scale_milli: i32,
    font_label: HFONT,
    font_badge: HFONT,
    gamma_light_on_dark: [u8; 256],
    entries: Vec<CachedText>,
    clock: u64,
}

impl TextCache {
    fn new() -> Self {
        Self {
            scratch: Surface::default(),
            font_scale_milli: 0,
            font_label: HFONT::default(),
            font_badge: HFONT::default(),
            gamma_light_on_dark: build_gamma_lut(0.88),
            entries: Vec::with_capacity(MAX_TEXT_CACHE),
            clock: 0,
        }
    }

    unsafe fn free_fonts(&mut self) {
        if !self.font_label.is_invalid() {
            let _ = DeleteObject(self.font_label);
            self.font_label = HFONT::default();
        }
        if !self.font_badge.is_invalid() {
            let _ = DeleteObject(self.font_badge);
            self.font_badge = HFONT::default();
        }
        self.font_scale_milli = 0;
    }

    unsafe fn ensure_fonts(&mut self, hdc_screen: HDC, scale: f32) -> bool {
        let sm = (scale * 1000.0).round() as i32;
        if self.font_scale_milli == sm && !self.font_label.is_invalid() {
            return true;
        }
        if !self.scratch.ensure(hdc_screen, 512, 64) {
            return false;
        }
        self.free_fonts();
        self.entries.clear();

        let label_px = -((13.0 * scale).round().max(11.0) as i32);
        let badge_px = -((13.0 * scale).round().max(10.0) as i32);

        self.font_label = create_ui_font(label_px, FW_MEDIUM.0 as i32, self.scratch.hdc_mem);
        self.font_badge = create_ui_font(badge_px, FW_SEMIBOLD.0 as i32, self.scratch.hdc_mem);
        self.font_scale_milli = sm;
        !self.font_label.is_invalid() && !self.font_badge.is_invalid()
    }

    fn font_for(&self, kind: FontKind) -> HFONT {
        match kind {
            FontKind::PillLabel => self.font_label,
            FontKind::Badge => self.font_badge,
        }
    }

    unsafe fn ensure_entry(
        &mut self,
        hdc_screen: HDC,
        text: &str,
        kind: FontKind,
        max_w: i32,
        scale: f32,
    ) -> Option<usize> {
        let trimmed = text.trim();
        if trimmed.is_empty() || !self.ensure_fonts(hdc_screen, scale) {
            return None;
        }
        self.clock = self.clock.wrapping_add(1);
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.kind == kind && e.max_w == max_w && e.text == trimmed)
        {
            self.entries[pos].last_used = self.clock;
            return Some(pos);
        }

        let font = self.font_for(kind);
        let hdc = self.scratch.hdc_mem;
        let old_font = SelectObject(hdc, font);

        let fitted = fit_text_ellipsis(hdc, trimmed, max_w.max(24));
        let mut wide: Vec<u16> = fitted.encode_utf16().collect();
        if wide.is_empty() {
            let _ = SelectObject(hdc, old_font);
            return None;
        }

        let mut calc = RECT {
            left: 0,
            top: 0,
            right: (max_w + 16).max(64),
            bottom: 64,
        };
        let _ = DrawTextW(
            hdc,
            &mut wide,
            &mut calc,
            DT_CALCRECT | DT_SINGLELINE | DT_LEFT | DT_NOPREFIX,
        );
        let tw = (calc.right - calc.left + 2).clamp(2, max_w.max(24) + 8);
        let th = (calc.bottom - calc.top).clamp(10, 56);

        let ok = self.scratch.ensure(hdc_screen, tw, th);
        let mut alpha = Vec::new();
        if ok {
            self.scratch.clear_rect(tw, th);
            let _ = SetBkMode(hdc, TRANSPARENT);
            let _ = SetTextColor(hdc, COLORREF(0x00FFFFFF));
            let mut tr = RECT {
                left: 0,
                top: 0,
                right: tw,
                bottom: th,
            };
            let _ = DrawTextW(hdc, &mut wide, &mut tr, DT_SINGLELINE | DT_LEFT | DT_NOPREFIX);
            let _ = GdiFlush();

            let stride = self.scratch.cap_w as usize;
            let src = self.scratch.as_slice_mut();
            alpha.reserve((tw as usize) * (th as usize));
            for ty in 0..th as usize {
                let row = ty * stride * 4;
                for tx in 0..tw as usize {
                    let raw = src[row + tx * 4 + 2];
                    // Linear grayscale coverage stays crisp for dark text on the light frosted pill.
                    let mapped = match kind {
                        FontKind::PillLabel => raw,
                        FontKind::Badge => self.gamma_light_on_dark[raw as usize],
                    };
                    alpha.push(mapped);
                }
            }
        }
        let _ = SelectObject(hdc, old_font);

        if alpha.is_empty() {
            return None;
        }

        let new_entry = CachedText {
            text: trimmed.to_string(),
            kind,
            max_w,
            w: tw,
            h: th,
            alpha,
            last_used: self.clock,
        };
        if self.entries.len() < MAX_TEXT_CACHE {
            self.entries.push(new_entry);
            Some(self.entries.len() - 1)
        } else {
            let lru_idx = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.entries[lru_idx] = new_entry;
            Some(lru_idx)
        }
    }

    unsafe fn measure(
        &mut self,
        hdc_screen: HDC,
        text: &str,
        kind: FontKind,
        max_w: i32,
        scale: f32,
    ) -> Option<(i32, i32)> {
        self.ensure_entry(hdc_screen, text, kind, max_w, scale)
            .map(|i| (self.entries[i].w, self.entries[i].h))
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn blit(
        &mut self,
        hdc_screen: HDC,
        buf: &mut [u8],
        stride: i32,
        buf_h: i32,
        dst_x: i32,
        dst_y: i32,
        text: &str,
        kind: FontKind,
        max_w: i32,
        scale: f32,
        rgb: [u8; 3],
        opacity_u8: u8,
    ) {
        if opacity_u8 == 0 {
            return;
        }
        let Some(idx) = self.ensure_entry(hdc_screen, text, kind, max_w, scale) else {
            return;
        };
        let entry = &self.entries[idx];
        let ew = entry.w as usize;
        for ty in 0..entry.h {
            let py = dst_y + ty;
            if py < 0 || py >= buf_h {
                continue;
            }
            let row_a = (ty as usize) * ew;
            for tx in 0..entry.w {
                let px = dst_x + tx;
                if px < 0 || px >= stride {
                    continue;
                }
                let raw_a = entry.alpha[row_a + tx as usize];
                if raw_a <= 2 {
                    continue;
                }
                let a = if opacity_u8 == 255 {
                    raw_a
                } else {
                    div255(raw_a as u32 * opacity_u8 as u32) as u8
                };
                if a > 0 {
                    let out_idx = ((py as usize) * (stride as usize) + (px as usize)) * 4;
                    blend_premul_idx(buf, out_idx, rgb, a);
                }
            }
        }
    }
}

impl Drop for TextCache {
    fn drop(&mut self) {
        unsafe {
            self.free_fonts();
        }
    }
}

unsafe fn create_ui_font(height_px: i32, weight: i32, hdc: HDC) -> HFONT {
    let try_create = |face: &str| -> HFONT {
        let wide = to_wide_null(face);
        CreateFontW(
            height_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            ANTIALIASED_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(wide.as_ptr()),
        )
    };

    let primary = try_create("Segoe UI Variable Display");
    if !primary.is_invalid() {
        let old = SelectObject(hdc, primary);
        let mut face_buf = [0u16; 64];
        let n = GetTextFaceW(hdc, Some(&mut face_buf));
        let _ = SelectObject(hdc, old);
        if n > 0 {
            let actual = String::from_utf16_lossy(&face_buf[..n as usize]).to_ascii_lowercase();
            if actual.contains("segoe ui") {
                return primary;
            }
        }
        let _ = DeleteObject(primary);
    }
    try_create("Segoe UI")
}

unsafe fn fit_text_ellipsis(hdc: HDC, text: &str, max_w: i32) -> String {
    let measure = |s: &str| -> i32 {
        let mut wbuf: Vec<u16> = s.encode_utf16().collect();
        if wbuf.is_empty() {
            return 0;
        }
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: 4096,
            bottom: 64,
        };
        let _ = DrawTextW(
            hdc,
            &mut wbuf,
            &mut rc,
            DT_CALCRECT | DT_SINGLELINE | DT_LEFT | DT_NOPREFIX,
        );
        rc.right - rc.left
    };

    if measure(text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    let mut best = "…".to_string();
    while lo <= hi {
        let mid = (lo + hi) / 2;
        let mut cand: String = chars[..mid].iter().collect();
        while cand.ends_with(' ') {
            cand.pop();
        }
        cand.push('…');
        if measure(&cand) <= max_w {
            best = cand;
            lo = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    best
}

// ---------------------------------------------------------------------------
// Layered Window Engine (hwnd_pill for Cloud+Pill, hwnd_annot for tight bboxes)
// ---------------------------------------------------------------------------

struct LayerWnd {
    hwnd: HWND,
    surface: Surface,
    visible: bool,
}

impl LayerWnd {
    fn new(hwnd: HWND) -> Self {
        Self {
            hwnd,
            surface: Surface::default(),
            visible: false,
        }
    }

    unsafe fn hide(&mut self) {
        if self.visible && !self.hwnd.0.is_null() {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            self.visible = false;
        }
    }

    unsafe fn show_and_present(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        w: i32,
        h: i32,
        const_alpha: u8,
    ) {
        if self.hwnd.0.is_null() || w <= 0 || h <= 0 {
            return;
        }
        self.surface.present(self.hwnd, dst_x, dst_y, w, h, const_alpha);
        if !self.visible {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                dst_x,
                dst_y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            self.visible = true;
        }
    }
}

struct DisplayBounds {
    work: PixelRect,
    virt: PixelRect,
    scale: f32,
}

unsafe fn query_display_bounds(hwnd_ref: HWND) -> DisplayBounds {
    let m = get_screen_metrics();
    let virt = PixelRect {
        x: m.virt_x,
        y: m.virt_y,
        w: m.virt_w.max(1),
        h: m.virt_h.max(1),
    };
    let mut work = PixelRect {
        x: 0,
        y: 0,
        w: m.primary_w.max(1),
        h: m.primary_h.max(1),
    };

    let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
    if !hmon.0.is_null() {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            if let Some(wr) = PixelRect::from_ltrb(
                info.rcWork.left,
                info.rcWork.top,
                info.rcWork.right,
                info.rcWork.bottom,
            ) {
                work = wr;
            }
        }
    }

    let dpi = if !hwnd_ref.0.is_null() {
        let d = GetDpiForWindow(hwnd_ref);
        if d > 0 { d } else { GetDpiForSystem() }
    } else {
        GetDpiForSystem()
    };
    let scale = if dpi > 0 {
        (dpi as f32 / 96.0).clamp(1.0, 3.0)
    } else {
        1.0
    };

    DisplayBounds { work, virt, scale }
}

struct OverlayEngine {
    pending: Arc<Mutex<Vec<OverlayCmd>>>,
    voice_meter: VoiceMeterHandle,
    pill: LayerWnd,
    annot: LayerWnd,
    text_cache: TextCache,
    arch_mask: ArchMask,
    display: DisplayBounds,
    badge_sizes: Vec<Option<(i32, i32)>>,
    cursor: SkydiveCursor,

    // HUD state machine & transition clocks.
    target_state: HudState,
    hud_label: String, // Active label ONLY when target_state.allows_pill()
    last_pill_label: String, // Retained briefly while retracting pill out of view
    hud_ttl_ms: u32, // Cloud presence TTL (0 = persistent until cleared)
    hud_state_since: Instant,
    pill_ttl_ms: u32, // Tucked caption pill TTL (separate from cloud presence!)
    pill_since: Instant,
    hud_enter_t: f32,
    hud_exiting: bool,
    hud_exit_t: f32,
    hud_showing: bool,
    pill_reveal_t: f32,
    abort_since: Option<Instant>,
    abort_blend: f32,

    // Real-time voice-reactive state.
    voice_level: f32,
    voice_last_active: Option<Instant>,
    voice_auto_active: bool,

    // Clocks.
    time_s: f32,
    mesh_phase: f32,

    // Annotations.
    annot_items: Vec<OverlayItem>,
    annot_ttl_ms: u32,
    annot_since: Instant,

    // Timer.
    last_tick: Instant,
    tick_count: u64,
    timer_interval_ms: u32,
}

impl OverlayEngine {
    unsafe fn new(
        pending: Arc<Mutex<Vec<OverlayCmd>>>,
        voice_meter: VoiceMeterHandle,
        hwnd_pill: HWND,
        hwnd_annot: HWND,
    ) -> Self {
        let display = query_display_bounds(hwnd_pill);
        let arch_mask = ArchMask::build(display.scale);
        let now = Instant::now();
        Self {
            pending,
            voice_meter,
            pill: LayerWnd::new(hwnd_pill),
            annot: LayerWnd::new(hwnd_annot),
            text_cache: TextCache::new(),
            arch_mask,
            display,
            badge_sizes: Vec::with_capacity(16),
            cursor: SkydiveCursor::new(now),
            target_state: HudState::Idle,
            hud_label: String::new(),
            last_pill_label: String::new(),
            hud_ttl_ms: 0,
            hud_state_since: now,
            pill_ttl_ms: 0,
            pill_since: now,
            hud_enter_t: 1.0,
            hud_exiting: false,
            hud_exit_t: 0.0,
            hud_showing: false,
            pill_reveal_t: 0.0,
            abort_since: None,
            abort_blend: 0.0,
            voice_level: 0.0,
            voice_last_active: None,
            voice_auto_active: false,
            time_s: 0.0,
            mesh_phase: 0.0,
            annot_items: Vec::new(),
            annot_ttl_ms: 0,
            annot_since: now,
            last_tick: now,
            tick_count: 0,
            timer_interval_ms: 0,
        }
    }

    unsafe fn hide_all(&mut self) {
        self.pill.hide();
        self.annot.hide();
    }

    unsafe fn on_display_change(&mut self) {
        self.display = query_display_bounds(self.pill.hwnd);
        let sm = (self.display.scale * 1000.0).round() as i32;
        if self.arch_mask.scale_milli != sm {
            self.arch_mask = ArchMask::build(self.display.scale);
        }
        if self.timer_interval_ms > 0 {
            self.render_frame(Instant::now(), true);
        }
    }

    unsafe fn on_voice_wake(&mut self) {
        let now = Instant::now();
        let v = self.voice_meter.level();
        self.voice_level = v;
        if v > VOICE_WAKE_THRESHOLD {
            let was_asleep = self.timer_interval_ms == 0;
            let hud_was_hidden = !self.hud_showing;
            self.voice_last_active = Some(now);
            if self.target_state == HudState::Idle || self.target_state == HudState::Observing {
                self.apply_hud(HudState::Speaking, None, CLOUD_PRESENCE_TTL_MS, now, false);
                self.voice_auto_active = true;
            } else if self.target_state != HudState::Aborted {
                self.hud_state_since = now;
                if self.hud_ttl_ms > 0 {
                    self.hud_ttl_ms = CLOUD_PRESENCE_TTL_MS;
                }
            }
            if was_asleep {
                self.last_tick = now;
            }
            if was_asleep || hud_was_hidden {
                self.sync_timer_and_idle(now);
                if self.timer_interval_ms > 0 {
                    self.render_frame(now, true);
                }
            }
        }
    }

    unsafe fn on_update(&mut self) {
        let cmds: Vec<OverlayCmd> = if let Ok(mut q) = self.pending.lock() {
            std::mem::take(&mut *q)
        } else {
            return;
        };
        if cmds.is_empty() {
            return;
        }
        let now = Instant::now();
        for cmd in cmds {
            match cmd {
                OverlayCmd::SetHud {
                    state,
                    label,
                    ttl_ms,
                } => {
                    self.voice_auto_active = false;
                    self.apply_hud(state, label, ttl_ms, now, false);
                }
                OverlayCmd::SetAnnotations { items, ttl_ms } => {
                    self.apply_annotations(items, ttl_ms, now);
                }
                OverlayCmd::ShowWithState {
                    state,
                    items,
                    label,
                    hud_ttl_ms,
                    annot_ttl_ms,
                } => {
                    self.voice_auto_active = false;
                    self.apply_hud(state, label, hud_ttl_ms, now, false);
                    self.apply_annotations(items, annot_ttl_ms, now);
                }
                OverlayCmd::ShowAborted { ttl_ms } => {
                    self.voice_auto_active = false;
                    self.annot_items.clear();
                    self.annot_ttl_ms = 0;
                    self.cursor.clear();
                    self.annot.hide();
                    self.apply_hud(HudState::Aborted, None, ttl_ms, now, true);
                }
                OverlayCmd::CursorMove { x, y, click } => {
                    let spawn = self.cursor_spawn_point();
                    self.cursor.command_move(
                        x as f32,
                        y as f32,
                        click,
                        spawn,
                        self.display.scale,
                        self.time_s,
                        now,
                    );
                }
                OverlayCmd::CursorDrag { x1, y1, x2, y2 } => {
                    let spawn = self.cursor_spawn_point();
                    self.cursor.command_drag(
                        x1 as f32,
                        y1 as f32,
                        x2 as f32,
                        y2 as f32,
                        spawn,
                        self.display.scale,
                        self.time_s,
                        now,
                    );
                }
                OverlayCmd::ReleasePill {
                    pill_ttl_ms,
                    cloud_ttl_ms,
                } => {
                    if self.target_state.allows_pill() && !self.hud_label.is_empty() {
                        self.pill_ttl_ms = pill_ttl_ms;
                        self.pill_since = now;
                        self.hud_ttl_ms = cloud_ttl_ms;
                        self.hud_state_since = now;
                    } else if self.target_state != HudState::Aborted {
                        self.apply_hud(HudState::Observing, None, cloud_ttl_ms, now, false);
                    }
                }
                OverlayCmd::TouchPresence { ttl_ms } => {
                    if self.target_state == HudState::Idle || self.hud_exiting {
                        self.apply_hud(HudState::Observing, None, ttl_ms, now, false);
                    } else if self.target_state != HudState::Aborted {
                        self.hud_state_since = now;
                        self.hud_ttl_ms = ttl_ms;
                    }
                }
                OverlayCmd::ClearAll => {
                    self.voice_auto_active = false;
                    self.annot_items.clear();
                    self.annot_ttl_ms = 0;
                    self.cursor.clear();
                    self.annot.hide();
                    self.apply_hud(HudState::Idle, None, 0, now, false);
                }
            }
        }
        self.last_tick = now;
        self.sync_timer_and_idle(now);
        if self.timer_interval_ms > 0 {
            self.render_frame(now, true);
        }
    }

    fn apply_hud(
        &mut self,
        state: HudState,
        label: Option<String>,
        ttl_ms: u32,
        now: Instant,
        force_abort_fx: bool,
    ) {
        if state == HudState::Idle {
            self.target_state = HudState::Idle;
            self.hud_label.clear();
            self.hud_ttl_ms = 0;
            self.pill_ttl_ms = 0;
            self.abort_since = None;
            if self.hud_showing && !self.hud_exiting {
                self.hud_exiting = true;
                self.hud_exit_t = 0.0;
            }
            return;
        }

        let was_exiting = self.hud_exiting;
        let was_hidden = !self.hud_showing || was_exiting;
        let state_changed = state != self.target_state;

        // Enforce strict Skydive minimalism: pill ONLY shows for Acting / Guiding with label.
        let clean_label = if state.allows_pill() {
            label
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_default()
        } else {
            String::new()
        };

        if was_hidden {
            self.hud_enter_t = if was_exiting {
                (1.0 - self.hud_exit_t).clamp(0.0, 1.0)
            } else {
                0.0
            };
            self.hud_showing = true;
            self.hud_exiting = false;
            self.hud_exit_t = 0.0;
            if state == HudState::Aborted {
                self.abort_blend = 1.0;
            } else if !was_exiting {
                self.abort_blend = 0.0;
            }
        } else if state_changed {
            self.hud_exiting = false;
            self.hud_exit_t = 0.0;
        }

        if state == HudState::Aborted && (state_changed || force_abort_fx || was_hidden) {
            self.abort_since = Some(now);
        } else if state != HudState::Aborted {
            self.abort_since = None;
        }

        if !clean_label.is_empty() {
            self.last_pill_label = clean_label.clone();
        }
        let (cloud_ttl_ms, pill_ttl_ms) = match state {
            HudState::Aborted => (
                if ttl_ms > 0 { ttl_ms } else { ABORT_DEFAULT_TTL_MS },
                0,
            ),
            HudState::Observing | HudState::Speaking => (
                if ttl_ms > 0 { ttl_ms } else { CLOUD_PRESENCE_TTL_MS },
                0,
            ),
            HudState::Acting => {
                if ttl_ms > 0 {
                    (ttl_ms.max(CLOUD_PRESENCE_TTL_MS), ttl_ms.min(PILL_CAPTION_TTL_MS))
                } else {
                    (0, 0)
                }
            }
            HudState::Guiding => {
                let pttl = if clean_label.is_empty() {
                    0
                } else if ttl_ms > 0 {
                    ttl_ms.min(PILL_CAPTION_TTL_MS)
                } else {
                    PILL_CAPTION_TTL_MS
                };
                let cttl = if ttl_ms > 0 {
                    ttl_ms.max(CLOUD_PRESENCE_TTL_MS)
                } else {
                    0
                };
                (cttl, pttl)
            }
            HudState::Idle | HudState::Listening => (ttl_ms, 0),
        };
        self.target_state = state;
        self.hud_label = clean_label;
        self.hud_ttl_ms = cloud_ttl_ms;
        self.hud_state_since = now;
        self.pill_ttl_ms = pill_ttl_ms;
        self.pill_since = now;
    }

    fn cursor_spawn_point(&self) -> (f32, f32) {
        let scale = self.display.scale;
        let work = self.display.work;
        let pill_cx = work.x as f32 + work.w as f32 * 0.5;
        let pill_cy = work.y as f32 + CLOUD_CENTER_Y_LOGICAL * scale;
        (pill_cx, pill_cy + 30.0 * scale)
    }

    unsafe fn apply_annotations(&mut self, items: Vec<OverlayItem>, ttl_ms: u32, now: Instant) {
        self.annot_items = items;
        self.annot_ttl_ms = ttl_ms;
        self.annot_since = now;
        if self.annot_items.is_empty() && !self.cursor.is_active() {
            self.annot.hide();
        }
    }

    fn desired_timer_ms(&self, now: Instant) -> u32 {
        let hud_active = self.hud_showing || self.hud_exiting;
        let has_annot = !self.annot_items.is_empty();
        let has_cursor = self.cursor.is_active();
        if !hud_active && !has_annot && !has_cursor {
            return 0;
        }
        if has_cursor {
            return TIMER_MS_60FPS;
        }
        let annot_needs_60 = if has_annot {
            let elapsed = now.duration_since(self.annot_since).as_secs_f32();
            let fading = self.annot_ttl_ms > 0
                && elapsed >= (self.annot_ttl_ms as f32 / 1000.0 - EXIT_DURATION_S).max(0.0);
            elapsed < ANNOT_FAST_WINDOW_S || fading
        } else {
            false
        };
        let want_pill = self.target_state.allows_pill() && !self.hud_label.is_empty();
        let pill_animating =
            (want_pill && self.pill_reveal_t < 1.0) || (!want_pill && self.pill_reveal_t > 0.0);
        let hud_needs_60 = self.hud_exiting
            || self.hud_enter_t < 1.0
            || pill_animating
            || self.voice_level > VOICE_WAKE_THRESHOLD
            || matches!(
                self.target_state,
                HudState::Speaking | HudState::Acting | HudState::Guiding | HudState::Aborted
            );
        if annot_needs_60 || hud_needs_60 {
            TIMER_MS_60FPS
        } else {
            TIMER_MS_30FPS
        }
    }

    unsafe fn sync_timer_and_idle(&mut self, now: Instant) {
        let want = self.desired_timer_ms(now);
        if want == 0 {
            if self.timer_interval_ms != 0 {
                let _ = KillTimer(self.pill.hwnd, TIMER_ANIM_ID);
                self.timer_interval_ms = 0;
            }
            self.hide_all();
        } else if want != self.timer_interval_ms {
            let _ = SetTimer(self.pill.hwnd, TIMER_ANIM_ID, want, None);
            self.timer_interval_ms = want;
        }
    }

    unsafe fn on_timer(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().clamp(0.0, 0.05);
        self.last_tick = now;
        self.tick_count = self.tick_count.wrapping_add(1);
        self.time_s += dt;

        // Read live WASAPI voice level for /voice live auto-wake & organic morphing.
        let v = self.voice_meter.level();
        self.voice_level = v;
        if v > VOICE_WAKE_THRESHOLD {
            self.voice_last_active = Some(now);
            if self.target_state == HudState::Idle || self.target_state == HudState::Observing {
                self.apply_hud(HudState::Speaking, None, CLOUD_PRESENCE_TTL_MS, now, false);
                self.voice_auto_active = true;
            } else if self.target_state != HudState::Aborted {
                self.hud_state_since = now;
                if self.hud_ttl_ms > 0 {
                    self.hud_ttl_ms = CLOUD_PRESENCE_TTL_MS;
                }
            }
        } else if self.voice_auto_active && self.target_state == HudState::Speaking && !self.hud_exiting
        {
            let silent_long_enough = self
                .voice_last_active
                .map(|t| now.duration_since(t) >= VOICE_SILENCE_HOLD)
                .unwrap_or(true);
            if silent_long_enough {
                // Step down from speaking morph to calm breathing cloud-only Observing for 15s.
                self.target_state = HudState::Observing;
                self.hud_label.clear();
                self.pill_ttl_ms = 0;
                self.voice_auto_active = false;
                self.hud_state_since = now;
                self.hud_ttl_ms = CLOUD_PRESENCE_TTL_MS;
            }
        }

        // Advance swirling internal mesh phase (speeds up gracefully with speech energy).
        let swirl_speed = 1.0 + v * 3.4 + if self.target_state == HudState::Acting { 0.35 } else { 0.0 };
        self.mesh_phase += dt * swirl_speed;

        // Check independent tucked caption pill TTL (retract caption -> calm Observing cloud!).
        if self.target_state.allows_pill() && self.pill_ttl_ms > 0 && !self.hud_exiting {
            if now.duration_since(self.pill_since).as_millis() as u64 >= self.pill_ttl_ms as u64 {
                self.target_state = HudState::Observing;
                self.hud_label.clear();
                self.pill_ttl_ms = 0;
            }
        }

        // Check cloud presence / abort TTL expiration.
        if self.target_state != HudState::Idle && self.hud_ttl_ms > 0 && !self.hud_exiting {
            let elapsed_ms = now.duration_since(self.hud_state_since).as_millis() as u64;
            let fade_start =
                (self.hud_ttl_ms as u64).saturating_sub((EXIT_DURATION_S * 1000.0) as u64);
            if elapsed_ms >= fade_start {
                self.target_state = HudState::Idle;
                self.hud_label.clear();
                self.pill_ttl_ms = 0;
                self.hud_exiting = true;
                self.hud_exit_t = 0.0;
            }
        }

        // Enter / exit / pill reveal / abort coral crossfade clocks.
        if self.hud_showing && !self.hud_exiting && self.hud_enter_t < 1.0 {
            self.hud_enter_t = (self.hud_enter_t + dt / ENTER_DURATION_S).min(1.0);
        }
        if self.hud_exiting {
            self.hud_exit_t = (self.hud_exit_t + dt / EXIT_DURATION_S).min(1.0);
            if self.hud_exit_t >= 1.0 {
                self.hud_exiting = false;
                self.hud_showing = false;
                self.pill_reveal_t = 0.0;
                self.abort_since = None;
                self.abort_blend = 0.0;
                self.pill.hide();
            }
        }

        let want_pill =
            !self.hud_exiting && self.target_state.allows_pill() && !self.hud_label.is_empty();
        if want_pill {
            self.pill_reveal_t = (self.pill_reveal_t + dt / PILL_REVEAL_IN_S).min(1.0);
        } else {
            self.pill_reveal_t = (self.pill_reveal_t - dt / PILL_REVEAL_OUT_S).max(0.0);
        }

        let target_abort = if self.target_state == HudState::Aborted {
            1.0
        } else {
            0.0
        };
        if self.abort_blend < target_abort {
            self.abort_blend = (self.abort_blend + dt / ABORT_BLEND_IN_S).min(target_abort);
        } else if self.abort_blend > target_abort {
            self.abort_blend = (self.abort_blend - dt / ABORT_BLEND_IN_S).max(target_abort);
        }

        // Check annotation TTL expiration.
        if !self.annot_items.is_empty() && self.annot_ttl_ms > 0 {
            if now.duration_since(self.annot_since).as_millis() as u64 >= self.annot_ttl_ms as u64 {
                self.annot_items.clear();
                self.annot_ttl_ms = 0;
                if !self.cursor.is_active() {
                    self.annot.hide();
                }
            }
        }

        // Advance Skydive AI cursor flight, squish, mist trail, ripples, and fade-out.
        self.cursor.tick(dt, now, self.time_s, self.display.scale);

        self.sync_timer_and_idle(now);
        if self.timer_interval_ms > 0 {
            self.render_frame(now, false);
        }
    }

    unsafe fn render_frame(&mut self, now: Instant, force_all: bool) {
        let hdc_screen = GetDC(None);
        if hdc_screen.is_invalid() {
            return;
        }

        if self.hud_showing {
            self.render_cloud_hud(hdc_screen, now);
        } else {
            self.pill.hide();
        }

        let has_cursor = self.cursor.is_active();
        if !self.annot_items.is_empty() || has_cursor {
            let annot_elapsed = now.duration_since(self.annot_since).as_secs_f32();
            let fading = !self.annot_items.is_empty()
                && self.annot_ttl_ms > 0
                && annot_elapsed >= (self.annot_ttl_ms as f32 / 1000.0 - EXIT_DURATION_S).max(0.0);
            let update_annot = force_all
                || has_cursor
                || annot_elapsed < ANNOT_FAST_WINDOW_S
                || fading
                || self.timer_interval_ms >= TIMER_MS_30FPS
                || (self.tick_count & 1) == 0;
            if update_annot {
                self.render_annotations(hdc_screen, now);
            }
        } else {
            self.annot.hide();
        }

        let _ = ReleaseDC(None, hdc_screen);
    }

    unsafe fn render_cloud_hud(&mut self, hdc_screen: HDC, now: Instant) {
        let scale = self.display.scale;
        let max_text_w = (280.0 * scale).round() as i32;
        let pill_text = if !self.hud_label.is_empty() {
            Some(self.hud_label.as_str())
        } else if self.pill_reveal_t > 0.005 && !self.last_pill_label.is_empty() {
            Some(self.last_pill_label.as_str())
        } else {
            None
        };

        let mut win_w = (MIN_WIN_W_LOGICAL * scale).round() as i32;
        if self.pill_reveal_t > 0.005 {
            if let Some(txt) = pill_text {
                if let Some((tw, _)) =
                    self.text_cache
                        .measure(hdc_screen, txt, FontKind::PillLabel, max_text_w, scale)
                {
                    let pw = measure_pill_width(tw, scale);
                    let needed = (pw + PILL_SHADOW_PAD_X_LOGICAL * 2.0 * scale).ceil() as i32;
                    win_w = win_w.max(needed);
                }
            }
        }
        // Keep even width for symmetric centering; add 16px pad for abort shake excursion.
        win_w = ((win_w + 15) & !1).max((MIN_WIN_W_LOGICAL * scale).round() as i32);
        let win_h = (WIN_H_LOGICAL * scale).round() as i32;

        if !self.pill.surface.ensure(hdc_screen, win_w, win_h) {
            return;
        }
        self.pill.surface.clear_rect(win_w, win_h);

        let enter_a = ease_out_cubic(self.hud_enter_t);
        let exit_a = if self.hud_exiting {
            1.0 - ease_out_cubic(self.hud_exit_t)
        } else {
            1.0
        };
        let master_alpha = (enter_a * exit_a).clamp(0.0, 1.0);
        let shake_dx = self
            .abort_since
            .map(|t| abort_shake_dx(now.duration_since(t).as_secs_f32(), scale))
            .unwrap_or(0.0);

        let stride = self.pill.surface.cap_w;
        let buf = self.pill.surface.as_slice_mut();
        let params = CloudPillFrameParams {
            scale,
            time_s: self.time_s,
            mesh_phase: self.mesh_phase,
            voice: self.voice_level,
            abort_blend: self.abort_blend,
            master_alpha,
            pill_reveal: self.pill_reveal_t,
            pill_text,
            shake_dx,
        };
        render_cloud_pill_into_surface(
            hdc_screen,
            buf,
            stride,
            win_w,
            win_h,
            &self.arch_mask,
            &mut self.text_cache,
            &params,
        );

        let work = self.display.work;
        let dst_x = work.x + (work.w - win_w) / 2;
        let dst_y = work.y;
        self.pill.show_and_present(dst_x, dst_y, win_w, win_h, 255);
    }

    unsafe fn render_annotations(&mut self, hdc_screen: HDC, now: Instant) {
        let scale = self.display.scale;
        let max_badge_w = (360.0 * scale).round() as i32;
        let virt = self.display.virt;
        let edge_margin = (8.0 * scale).round() as i32;

        self.badge_sizes.clear();
        for item in &self.annot_items {
            let txt = match item {
                OverlayItem::Pulse { .. } => None,
                OverlayItem::Circle { label, .. }
                | OverlayItem::Box { label, .. }
                | OverlayItem::Arrow { label, .. } => label.as_deref(),
                OverlayItem::Badge { text, .. } => Some(text.as_str()),
            };
            let bsz = txt.and_then(|t| {
                self.text_cache
                    .measure(hdc_screen, t, FontKind::Badge, max_badge_w, scale)
                    .map(|(tw, _)| badge_dimensions(tw, scale))
            });
            self.badge_sizes.push(bsz);
        }

        let annot_bbox =
            compute_annot_bbox_with_sizes(&self.annot_items, &self.badge_sizes, scale, virt);
        let cursor_bbox = self.cursor.bbox(scale, virt);
        let bbox_opt = match (annot_bbox, cursor_bbox) {
            (Some(a), Some(c)) => clamp_rect(union_rect(Some(a), c), virt),
            (Some(a), None) => Some(a),
            (None, Some(c)) => Some(c),
            (None, None) => None,
        };
        let Some(bbox) = bbox_opt else {
            self.annot.hide();
            return;
        };

        if !self.annot.surface.ensure(hdc_screen, bbox.w, bbox.h) {
            return;
        }
        self.annot.surface.clear_rect(bbox.w, bbox.h);
        let stride = self.annot.surface.cap_w;
        let elapsed = now.duration_since(self.annot_since).as_secs_f32();
        let annot_alpha = if !self.annot_items.is_empty() && self.annot_ttl_ms > 0 {
            let ttl_s = self.annot_ttl_ms as f32 / 1000.0;
            let remain = ttl_s - elapsed;
            if remain < EXIT_DURATION_S {
                ease_out_cubic((remain / EXIT_DURATION_S).clamp(0.0, 1.0))
            } else {
                1.0
            }
        } else {
            1.0
        };
        let has_cursor = self.cursor.is_active();
        let const_alpha = if has_cursor {
            255u8
        } else {
            (annot_alpha.clamp(0.0, 1.0) * 255.0).round() as u8
        };

        let buf = self.annot.surface.as_slice_mut();
        let bw = bbox.w;
        let bh = bbox.h;
        let mut deferred_badges: Vec<(i32, i32, &str, [u8; 3])> = Vec::new();

        for (idx, item) in self.annot_items.iter().enumerate() {
            let bsz = self.badge_sizes.get(idx).copied().flatten();
            match item {
                OverlayItem::Pulse { x, y, color, .. } => {
                    let lx = (x - bbox.x) as f32;
                    let ly = (y - bbox.y) as f32;
                    // Soft Antigravity blue-cyan dual click ripple (pure — zero text label!).
                    let (col_outer, col_inner) = if *color == [0, 230, 255] {
                        (AG_CYAN_RIPPLE, AG_BLUE)
                    } else {
                        (*color, AG_BLUE)
                    };
                    draw_dual_ripple(buf, stride, bw, bh, lx, ly, elapsed, scale, col_outer, col_inner, 1.0);
                }
                OverlayItem::Circle {
                    x,
                    y,
                    r,
                    label,
                    color,
                } => {
                    let lx = (x - bbox.x) as f32;
                    let ly = (y - bbox.y) as f32;
                    let base_r = (*r).clamp(10, 400) as f32;
                    let pop = lerp_f32(0.86, 1.0, ease_out_cubic((elapsed / 0.22).min(1.0)));
                    let breathe = (elapsed * TAU * 0.8).sin() * 2.0 * scale;
                    let rad = (base_r * pop + breathe).max(6.0);
                    let col_b = if *color == DEFAULT_AURORA_CYAN {
                        AG_BLUE
                    } else {
                        AG_CYAN_RIPPLE
                    };
                    draw_spotlight_circle(
                        buf,
                        stride,
                        bw,
                        bh,
                        lx,
                        ly,
                        rad,
                        scale,
                        *color,
                        col_b,
                        elapsed * 0.55,
                    );
                    if let (Some(txt), Some((pw, ph))) = (label.as_deref(), bsz) {
                        let (sx, sy) = badge_anchor_clamped(
                            x - pw / 2,
                            y - (*r).clamp(10, 400) - ph - (10.0 * scale).round() as i32,
                            pw,
                            ph,
                            virt,
                            edge_margin,
                        );
                        deferred_badges.push((sx - bbox.x, sy - bbox.y, txt, *color));
                    }
                }
                OverlayItem::Box {
                    x,
                    y,
                    w,
                    h,
                    label,
                    color,
                } => {
                    let lx = (x - bbox.x) as f32;
                    let ly = (y - bbox.y) as f32;
                    let box_w = (*w).max(4) as f32;
                    let box_h = (*h).max(4) as f32;
                    draw_aurora_box(
                        buf,
                        stride,
                        bw,
                        bh,
                        lx,
                        ly,
                        box_w,
                        box_h,
                        scale,
                        *color,
                        elapsed * 0.65,
                    );
                    if let (Some(txt), Some((pw, ph))) = (label.as_deref(), bsz) {
                        let (sx, sy) = badge_anchor_clamped(
                            *x,
                            y - ph - (8.0 * scale).round() as i32,
                            pw,
                            ph,
                            virt,
                            edge_margin,
                        );
                        deferred_badges.push((sx - bbox.x, sy - bbox.y, txt, *color));
                    }
                }
                OverlayItem::Arrow {
                    x1,
                    y1,
                    x2,
                    y2,
                    label,
                    color,
                } => {
                    let lx1 = (x1 - bbox.x) as f32;
                    let ly1 = (y1 - bbox.y) as f32;
                    let lx2 = (x2 - bbox.x) as f32;
                    let ly2 = (y2 - bbox.y) as f32;
                    let draw_p = ease_out_cubic((elapsed / ARROW_DRAW_IN_S).clamp(0.0, 1.0));
                    let bob = if draw_p >= 0.99 {
                        (elapsed * TAU * 1.5).sin() * 3.0 * scale
                    } else {
                        0.0
                    };
                    draw_aurora_arrow(
                        buf, stride, bw, bh, lx1, ly1, lx2, ly2, draw_p, bob, scale, *color,
                    );
                    if let (Some(txt), Some((pw, ph))) = (label.as_deref(), bsz) {
                        let (sx, sy) = badge_anchor_clamped(
                            *x1 - pw / 2,
                            y1 - ph - (10.0 * scale).round() as i32,
                            pw,
                            ph,
                            virt,
                            edge_margin,
                        );
                        deferred_badges.push((sx - bbox.x, sy - bbox.y, txt, *color));
                    }
                }
                OverlayItem::Badge { x, y, text, color } => {
                    if let Some((pw, ph)) = bsz {
                        let (sx, sy) = badge_anchor_clamped(*x, *y, pw, ph, virt, edge_margin);
                        deferred_badges.push((sx - bbox.x, sy - bbox.y, text.as_str(), *color));
                    }
                }
            }
        }

        for (bx, by, text, accent) in deferred_badges {
            if let Some((tw, th)) =
                self.text_cache
                    .measure(hdc_screen, text, FontKind::Badge, max_badge_w, scale)
            {
                let (pw, ph) = badge_dimensions(tw, scale);
                draw_frosted_badge(buf, stride, bw, bh, bx, by, pw, ph, scale, accent);
                let pad_x = (11.0 * scale).round().max(6.0) as i32;
                let tx = bx + pad_x;
                let ty = by + (ph - th) / 2;
                self.text_cache.blit(
                    hdc_screen,
                    buf,
                    stride,
                    bh,
                    tx,
                    ty,
                    text,
                    FontKind::Badge,
                    max_badge_w,
                    scale,
                    BADGE_TEXT,
                    255,
                );
            }
        }

        // If annotations are fading while the cursor is active, dim only the annotation pixels
        // before compositing the cursor and its live ripples on top.
        if has_cursor && !self.annot_items.is_empty() && annot_alpha < 0.999 {
            scale_premul_rect(buf, stride, bw, bh, annot_alpha);
        }

        if has_cursor {
            for rip in &self.cursor.ripples {
                let re = now.duration_since(rip.started_at).as_secs_f32();
                draw_dual_ripple(
                    buf,
                    stride,
                    bw,
                    bh,
                    rip.x - bbox.x as f32,
                    rip.y - bbox.y as f32,
                    re,
                    scale,
                    AG_CYAN_RIPPLE,
                    AG_BLUE,
                    1.0,
                );
            }

            if self.cursor.visible && self.cursor.alpha > 0.004 {
                self.cursor.draw_trail(
                    buf,
                    stride,
                    bw,
                    bh,
                    bbox.x as f32,
                    bbox.y as f32,
                    scale,
                    self.time_s,
                );
                let (rx, ry) = self.cursor.render_tip(scale, self.time_s);
                draw_skydive_cursor(
                    buf,
                    stride,
                    bw,
                    bh,
                    rx - bbox.x as f32,
                    ry - bbox.y as f32,
                    scale,
                    self.cursor.squish_scale(),
                    self.time_s,
                    self.cursor.alpha,
                );
            }
        }

        self.annot
            .show_and_present(bbox.x, bbox.y, bbox.w, bbox.h, const_alpha);
    }
}

// ---------------------------------------------------------------------------
// Annotation SDF Rasterizers
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn draw_disc_sdf(
    buf: &mut [u8],
    stride: i32,
    w: i32,
    h: i32,
    cx: f32,
    cy: f32,
    r: f32,
    col: [u8; 3],
    a: f32,
) {
    if r <= 0.1 || a <= 0.002 {
        return;
    }
    let x0 = ((cx - r - 1.5).floor() as i32).max(0);
    let y0 = ((cy - r - 1.5).floor() as i32).max(0);
    let x1 = ((cx + r + 1.5).ceil() as i32).min(w - 1);
    let y1 = ((cy + r + 1.5).ceil() as i32).min(h - 1);
    for py in y0..=y1 {
        let dy = py as f32 + 0.5 - cy;
        for px in x0..=x1 {
            let d = (px as f32 + 0.5 - cx).hypot(dy) - r;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_premul_f32(buf, stride, w, h, px, py, col, cov * a);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_ring_sdf(
    buf: &mut [u8],
    stride: i32,
    w: i32,
    h: i32,
    cx: f32,
    cy: f32,
    r: f32,
    thick: f32,
    col: [u8; 3],
    a: f32,
) {
    if a <= 0.002 || thick <= 0.1 {
        return;
    }
    let half = thick * 0.5;
    let pad = r + half + 2.0;
    let x0 = ((cx - pad).floor() as i32).max(0);
    let y0 = ((cy - pad).floor() as i32).max(0);
    let x1 = ((cx + pad).ceil() as i32).min(w - 1);
    let y1 = ((cy + pad).ceil() as i32).min(h - 1);
    for py in y0..=y1 {
        let dy = py as f32 + 0.5 - cy;
        for px in x0..=x1 {
            let dist = ((px as f32 + 0.5 - cx).hypot(dy) - r).abs() - half;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_premul_f32(buf, stride, w, h, px, py, col, cov * a);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_spotlight_circle(
    buf: &mut [u8],
    stride: i32,
    w: i32,
    h: i32,
    cx: f32,
    cy: f32,
    r: f32,
    scale: f32,
    col_a: [u8; 3],
    col_b: [u8; 3],
    phase: f32,
) {
    let halo_w = 5.0 * scale;
    let ring_half = 1.25 * scale;
    let pad = r + halo_w + 2.0;
    let x0 = ((cx - pad).floor() as i32).max(0);
    let y0 = ((cy - pad).floor() as i32).max(0);
    let x1 = ((cx + pad).ceil() as i32).min(w - 1);
    let y1 = ((cy + pad).ceil() as i32).min(h - 1);
    for py in y0..=y1 {
        let dy = py as f32 + 0.5 - cy;
        for px in x0..=x1 {
            let dx = px as f32 + 0.5 - cx;
            let dist = dx.hypot(dy);
            let sd = dist - r;
            if sd > halo_w {
                continue;
            }
            if sd < 0.5 {
                let fill_cov = (0.5 - sd).clamp(0.0, 1.0);
                let norm = (dist / r).clamp(0.0, 1.0);
                let radial = 1.0 - 0.45 * norm * norm;
                blend_premul_f32(buf, stride, w, h, px, py, col_a, 0.12 * radial * fill_cov);
            }
            let ring_d = sd.abs();
            if ring_d <= halo_w {
                let mix_t = ((dy.atan2(dx) + phase * TAU).sin() * 0.5 + 0.5).clamp(0.0, 1.0);
                let col = lerp_rgb(col_a, col_b, mix_t);
                if ring_d > ring_half {
                    let g = (1.0 - (ring_d - ring_half) / (halo_w - ring_half).max(1.0))
                        .clamp(0.0, 1.0);
                    blend_premul_f32(buf, stride, w, h, px, py, col, 0.24 * g * g);
                }
                let cov = (0.5 - (ring_d - ring_half)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend_premul_f32(buf, stride, w, h, px, py, col, cov * 0.96);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_aurora_box(
    buf: &mut [u8],
    stride: i32,
    w: i32,
    h: i32,
    x: f32,
    y: f32,
    bw: f32,
    bh: f32,
    scale: f32,
    col: [u8; 3],
    gleam_phase: f32,
) {
    let r = (8.0 * scale).min(bw.min(bh) * 0.45);
    let cx = x + bw * 0.5;
    let cy = y + bh * 0.5;
    let hx = (bw * 0.5 - r).max(0.0);
    let hy = (bh * 0.5 - r).max(0.0);
    let glow_w = 6.0 * scale;
    let stroke_half = 1.0 * scale;
    let pad = (glow_w + 2.0).ceil() as i32;

    let x0 = (x.floor() as i32 - pad).max(0);
    let y0 = (y.floor() as i32 - pad).max(0);
    let x1 = ((x + bw).ceil() as i32 + pad).min(w - 1);
    let y1 = ((y + bh).ceil() as i32 + pad).min(h - 1);
    let g_u = gleam_phase.rem_euclid(1.0);

    for py in y0..=y1 {
        let fy = py as f32 + 0.5;
        for px in x0..=x1 {
            let fx = px as f32 + 0.5;
            let d = rounded_rect_sdf(fx, fy, cx, cy, hx, hy, r);
            if d > glow_w {
                continue;
            }
            if d < 0.5 {
                let fcov = (0.5 - d).clamp(0.0, 1.0);
                blend_premul_f32(buf, stride, w, h, px, py, col, fcov * 0.08);
            }
            let ad = d.abs();
            if d > 0.0 && d <= glow_w {
                let t = 1.0 - d / glow_w;
                blend_premul_f32(buf, stride, w, h, px, py, col, 0.28 * t * t);
            }
            let scov = (0.5 - (ad - stroke_half)).clamp(0.0, 1.0);
            if scov > 0.0 {
                let ang_u = ((fy - cy).atan2(fx - cx) + PI) / TAU;
                let dist_u = (ang_u - g_u).rem_euclid(1.0);
                let wrap_d = dist_u.min(1.0 - dist_u);
                let gleam = (1.0 - (wrap_d / 0.14)).clamp(0.0, 1.0);
                let sc = lerp_rgb(col, [255, 255, 255], gleam * gleam * 0.72);
                blend_premul_f32(buf, stride, w, h, px, py, sc, scov * 0.96);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_aurora_arrow(
    buf: &mut [u8],
    stride: i32,
    w: i32,
    h: i32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    progress: f32,
    bob: f32,
    scale: f32,
    col: [u8; 3],
) {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len = dx.hypot(dy);
    if len < 4.0 {
        draw_ring_sdf(
            buf,
            stride,
            w,
            h,
            x2,
            y2,
            16.0 * scale,
            2.8 * scale,
            col,
            0.95,
        );
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let ox = ux * bob;
    let oy = uy * bob;
    let p_x1 = x1 + ox * 0.35;
    let p_y1 = y1 + oy * 0.35;
    let tip_x = x1 + dx * progress + ox;
    let tip_y = y1 + dy * progress + oy;
    let cur_len = len * progress;

    let head_len = (18.0 * scale).min(cur_len * 0.55);
    let head_w = 10.0 * scale;
    let sx2 = tip_x - ux * (head_len * 0.68);
    let sy2 = tip_y - uy * (head_len * 0.68);

    let pad = (22.0 * scale).ceil() as i32;
    let min_x = (p_x1.min(tip_x).floor() as i32 - pad).max(0);
    let max_x = (p_x1.max(tip_x).ceil() as i32 + pad).min(w - 1);
    let min_y = (p_y1.min(tip_y).floor() as i32 - pad).max(0);
    let max_y = (p_y1.max(tip_y).ceil() as i32 + pad).min(h - 1);

    let sh_off = 2.0 * scale;
    let half_shaft = 2.2 * scale;
    let glow_shaft = 5.2 * scale;

    for py in min_y..=max_y {
        let fy = py as f32 + 0.5;
        for px in min_x..=max_x {
            let fx = px as f32 + 0.5;
            let d_sh =
                dist_to_seg(fx, fy, p_x1, p_y1 + sh_off, sx2, sy2 + sh_off) - (half_shaft + 0.8);
            let cov_sh = (0.5 - d_sh).clamp(0.0, 1.0);
            if cov_sh > 0.0 {
                blend_premul_f32(buf, stride, w, h, px, py, [0, 0, 0], cov_sh * 0.42);
            }
            let d = dist_to_seg(fx, fy, p_x1, p_y1, sx2, sy2);
            if d <= glow_shaft {
                let g = (1.0 - d / glow_shaft).clamp(0.0, 1.0);
                blend_premul_f32(buf, stride, w, h, px, py, col, g * g * 0.25);
            }
            let cov = (0.5 - (d - half_shaft)).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_premul_f32(buf, stride, w, h, px, py, col, cov * 0.96);
            }
        }
    }

    if head_len >= 4.0 {
        let bx = tip_x - ux * head_len;
        let by = tip_y - uy * head_len;
        let px_l = bx - uy * head_w;
        let py_l = by + ux * head_w;
        let px_r = bx + uy * head_w;
        let py_r = by - ux * head_w;

        let gpad = (6.0 * scale).ceil() as i32;
        let tx0 = (tip_x.min(px_l).min(px_r).floor() as i32 - gpad).max(0);
        let tx1 = (tip_x.max(px_l).max(px_r).ceil() as i32 + gpad).min(w - 1);
        let ty0 = (tip_y.min(py_l).min(py_r).floor() as i32 - gpad).max(0);
        let ty1 = (tip_y.max(py_l).max(py_r).ceil() as i32 + gpad).min(h - 1);
        for py in ty0..=ty1 {
            let fy = py as f32 + 0.5;
            for px in tx0..=tx1 {
                let fx = px as f32 + 0.5;
                let sd = triangle_sdf(fx, fy, tip_x, tip_y, px_l, py_l, px_r, py_r);
                if sd > 0.0 && sd <= 5.0 * scale {
                    let g = (1.0 - sd / (5.0 * scale)).clamp(0.0, 1.0);
                    blend_premul_f32(buf, stride, w, h, px, py, col, g * g * 0.25);
                }
                let cov = (0.5 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend_premul_f32(buf, stride, w, h, px, py, col, cov * 0.98);
                }
            }
        }
    }

    if progress > 0.75 {
        let bp = ((progress - 0.75) / 0.25).clamp(0.0, 1.0);
        draw_ring_sdf(
            buf,
            stride,
            w,
            h,
            tip_x,
            tip_y,
            11.0 * scale,
            1.8 * scale,
            col,
            0.58 * bp,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_dual_ripple(
    buf: &mut [u8],
    stride: i32,
    w: i32,
    h: i32,
    lx: f32,
    ly: f32,
    elapsed: f32,
    scale: f32,
    col_outer: [u8; 3],
    col_inner: [u8; 3],
    alpha_mul: f32,
) {
    if alpha_mul <= 0.002 || elapsed < 0.0 {
        return;
    }
    let t0 = (elapsed / PULSE_DURATION_S).clamp(0.0, 1.0);
    if t0 < 1.0 {
        let e0 = ease_out_cubic(t0);
        let r0 = lerp_f32(8.0, 36.0, e0) * scale;
        let th0 = lerp_f32(2.8, 0.9, e0) * scale;
        let a0 = 0.90 * (1.0 - e0) * alpha_mul;
        draw_ring_sdf(
            buf,
            stride,
            w,
            h,
            lx,
            ly,
            r0,
            th0 + 3.8 * scale,
            col_outer,
            a0 * 0.22,
        );
        draw_ring_sdf(buf, stride, w, h, lx, ly, r0, th0, col_outer, a0);
    }
    if elapsed > PULSE_RING2_DELAY_S {
        let t1 = ((elapsed - PULSE_RING2_DELAY_S) / (PULSE_DURATION_S - PULSE_RING2_DELAY_S))
            .clamp(0.0, 1.0);
        if t1 < 1.0 {
            let e1 = ease_out_cubic(t1);
            let r1 = lerp_f32(4.0, 26.0, e1) * scale;
            let th1 = lerp_f32(2.4, 0.8, e1) * scale;
            let a1 = 0.78 * (1.0 - e1) * alpha_mul;
            draw_ring_sdf(buf, stride, w, h, lx, ly, r1, th1, col_inner, a1);
        }
    }
    let core_t = (elapsed / 0.28).clamp(0.0, 1.0);
    if core_t < 1.0 {
        let cr = lerp_f32(4.5, 0.0, ease_out_cubic(core_t)) * scale;
        draw_disc_sdf(
            buf,
            stride,
            w,
            h,
            lx,
            ly,
            cr,
            [255, 255, 255],
            0.94 * (1.0 - core_t) * alpha_mul,
        );
    }
}

fn scale_premul_rect(buf: &mut [u8], stride: i32, w: i32, h: i32, alpha: f32) {
    let f = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    if f >= 255 {
        return;
    }
    let cw = w.min(stride).max(0) as usize;
    let st = stride.max(0) as usize;
    for y in 0..h.max(0) as usize {
        let row = y * st * 4;
        for x in 0..cw {
            let i = row + x * 4;
            if buf[i + 3] != 0 {
                buf[i] = div255(buf[i] as u32 * f) as u8;
                buf[i + 1] = div255(buf[i + 1] as u32 * f) as u8;
                buf[i + 2] = div255(buf[i + 2] as u32 * f) as u8;
                buf[i + 3] = div255(buf[i + 3] as u32 * f) as u8;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Skydive × Antigravity AI Cursor (State, Bezier Flight, Mist Trail & SDF)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct TrailSample {
    x: f32,
    y: f32,
    t_s: f32,
}

#[derive(Clone)]
struct CursorRipple {
    x: f32,
    y: f32,
    started_at: Instant,
}

struct SkydiveCursor {
    visible: bool,
    cx: f32,
    cy: f32,
    alpha: f32,

    flying: bool,
    start_x: f32,
    start_y: f32,
    ctrl_x: f32,
    ctrl_y: f32,
    target_x: f32,
    target_y: f32,
    flight_elapsed_s: f32,
    flight_dur_s: f32,

    pending_drag: Option<(f32, f32, f32, f32)>,
    pending_click: bool,
    dragging_now: bool,

    squish_elapsed_s: Option<f32>,
    idle_since_land_s: f32,
    trail: Vec<TrailSample>,
    ripples: Vec<CursorRipple>,

    last_cmd_at: Instant,
    fading_out: bool,
    fade_t: f32,
}

#[inline]
fn eval_quad_pt(p0: [f32; 2], c: [f32; 2], p2: [f32; 2], t: f32) -> [f32; 2] {
    let u = 1.0 - t;
    [
        u * u * p0[0] + 2.0 * u * t * c[0] + t * t * p2[0],
        u * u * p0[1] + 2.0 * u * t * c[1] + t * t * p2[1],
    ]
}

fn bezier_arc_ctrl(
    sx: f32,
    sy: f32,
    tx: f32,
    ty: f32,
    arc_frac: f32,
    arc_max: f32,
) -> (f32, f32) {
    let dx = tx - sx;
    let dy = ty - sy;
    let dist = dx.hypot(dy);
    if dist < 1.0 {
        return ((sx + tx) * 0.5, (sy + ty) * 0.5);
    }
    let mut nx = -dy / dist;
    let mut ny = dx / dist;
    // Bias arc gently upward so flights stay clear of taskbar edges and feel organic.
    if ny > 0.0 || (ny.abs() < 1e-4 && nx < 0.0) {
        nx = -nx;
        ny = -ny;
    }
    let arc = (dist * arc_frac).min(arc_max);
    ((sx + tx) * 0.5 + nx * arc, (sy + ty) * 0.5 + ny * arc)
}

#[inline]
fn cursor_squish_curve(elapsed_s: f32) -> f32 {
    if elapsed_s < 0.0 || elapsed_s >= CURSOR_SQUISH_S {
        return 1.0;
    }
    let p = (elapsed_s / CURSOR_SQUISH_S).clamp(0.0, 1.0);
    if p < 0.35 {
        lerp_f32(1.0, 0.84, ease_out_cubic(p / 0.35))
    } else {
        lerp_f32(0.84, 1.0, ease_out_cubic((p - 0.35) / 0.65))
    }
}

impl SkydiveCursor {
    fn new(now: Instant) -> Self {
        Self {
            visible: false,
            cx: 0.0,
            cy: 0.0,
            alpha: 0.0,
            flying: false,
            start_x: 0.0,
            start_y: 0.0,
            ctrl_x: 0.0,
            ctrl_y: 0.0,
            target_x: 0.0,
            target_y: 0.0,
            flight_elapsed_s: 0.0,
            flight_dur_s: CURSOR_SPAWN_FLIGHT_S,
            pending_drag: None,
            pending_click: false,
            dragging_now: false,
            squish_elapsed_s: None,
            idle_since_land_s: 0.0,
            trail: Vec::with_capacity(CURSOR_TRAIL_MAX_PTS),
            ripples: Vec::with_capacity(4),
            last_cmd_at: now,
            fading_out: false,
            fade_t: 0.0,
        }
    }

    #[inline]
    fn is_active(&self) -> bool {
        self.visible || !self.ripples.is_empty()
    }

    fn clear(&mut self) {
        self.visible = false;
        self.alpha = 0.0;
        self.flying = false;
        self.pending_drag = None;
        self.pending_click = false;
        self.dragging_now = false;
        self.squish_elapsed_s = None;
        self.idle_since_land_s = 0.0;
        self.trail.clear();
        self.ripples.clear();
        self.fading_out = false;
        self.fade_t = 0.0;
    }

    fn push_trail(&mut self, x: f32, y: f32, time_s: f32) {
        self.trail.push(TrailSample { x, y, t_s: time_s });
        while self.trail.len() > CURSOR_TRAIL_MAX_PTS {
            self.trail.remove(0);
        }
    }

    fn prune_trail(&mut self, time_s: f32) {
        self.trail
            .retain(|s| (time_s - s.t_s) <= CURSOR_TRAIL_MAX_AGE_S && time_s >= s.t_s);
    }

    fn trigger_click(&mut self, x: f32, y: f32, now: Instant) {
        self.squish_elapsed_s = Some(0.0);
        self.idle_since_land_s = 0.0;
        self.ripples.push(CursorRipple {
            x,
            y,
            started_at: now,
        });
        if self.ripples.len() > 6 {
            self.ripples.remove(0);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn begin_flight(
        &mut self,
        tx: f32,
        ty: f32,
        dur_s: f32,
        arc_frac: f32,
        arc_max: f32,
    ) {
        self.start_x = self.cx;
        self.start_y = self.cy;
        self.target_x = tx;
        self.target_y = ty;
        let (kx, ky) = bezier_arc_ctrl(self.cx, self.cy, tx, ty, arc_frac, arc_max);
        self.ctrl_x = kx;
        self.ctrl_y = ky;
        self.flight_elapsed_s = 0.0;
        self.flight_dur_s = dur_s.max(0.016);
        self.flying = true;
        self.idle_since_land_s = 0.0;
    }

    #[allow(clippy::too_many_arguments)]
    fn command_move(
        &mut self,
        tx: f32,
        ty: f32,
        click: bool,
        spawn: (f32, f32),
        scale: f32,
        time_s: f32,
        now: Instant,
    ) {
        // Never swallow a queued click ripple if a rapid batch sends the next step mid-flight.
        if self.flying && self.pending_click {
            let ox = self.target_x;
            let oy = self.target_y;
            self.pending_click = false;
            self.ripples.push(CursorRipple {
                x: ox,
                y: oy,
                started_at: now,
            });
            if self.ripples.len() > 6 {
                self.ripples.remove(0);
            }
        }
        self.pending_drag = None;
        self.dragging_now = false;
        self.last_cmd_at = now;
        self.fading_out = false;
        self.fade_t = 0.0;

        let spawning = !self.visible || self.alpha < 0.02;
        if spawning {
            self.visible = true;
            self.alpha = 1.0;
            self.cx = spawn.0;
            self.cy = spawn.1;
            self.trail.clear();
            self.push_trail(self.cx, self.cy, time_s);
        } else {
            self.alpha = 1.0;
        }

        let dist = (tx - self.cx).hypot(ty - self.cy);
        if !spawning && dist < 3.0 * scale {
            self.cx = tx;
            self.cy = ty;
            self.target_x = tx;
            self.target_y = ty;
            self.flying = false;
            self.pending_click = false;
            if click {
                self.trigger_click(tx, ty, now);
            }
            return;
        }

        let dur = if spawning {
            CURSOR_SPAWN_FLIGHT_S
        } else {
            lerp_f32(
                CURSOR_MOVE_MIN_S,
                CURSOR_MOVE_MAX_S,
                (dist / (600.0 * scale)).clamp(0.0, 1.0),
            )
        };
        self.pending_click = click;
        self.begin_flight(tx, ty, dur, CURSOR_ARC_FRAC, CURSOR_ARC_MAX_LOGICAL * scale);
    }

    #[allow(clippy::too_many_arguments)]
    fn command_drag(
        &mut self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        spawn: (f32, f32),
        scale: f32,
        time_s: f32,
        now: Instant,
    ) {
        if self.flying && self.pending_click {
            let ox = self.target_x;
            let oy = self.target_y;
            self.pending_click = false;
            self.ripples.push(CursorRipple {
                x: ox,
                y: oy,
                started_at: now,
            });
        }
        self.last_cmd_at = now;
        self.fading_out = false;
        self.fade_t = 0.0;
        self.pending_click = false;

        let spawning = !self.visible || self.alpha < 0.02;
        if spawning {
            self.visible = true;
            self.alpha = 1.0;
            self.cx = spawn.0;
            self.cy = spawn.1;
            self.trail.clear();
            self.push_trail(self.cx, self.cy, time_s);
        } else {
            self.alpha = 1.0;
        }

        let dist_to_start = (x1 - self.cx).hypot(y1 - self.cy);
        if !spawning && dist_to_start < 3.0 * scale {
            self.cx = x1;
            self.cy = y1;
            self.pending_drag = None;
            self.dragging_now = true;
            self.trigger_click(x1, y1, now);
            let drag_dist = (x2 - x1).hypot(y2 - y1);
            let drag_dur = lerp_f32(
                CURSOR_DRAG_MIN_S,
                CURSOR_DRAG_MAX_S,
                (drag_dist / (500.0 * scale)).clamp(0.0, 1.0),
            );
            self.pending_click = true;
            self.begin_flight(x2, y2, drag_dur, 0.05, 18.0 * scale);
        } else {
            let dur = if spawning {
                CURSOR_SPAWN_FLIGHT_S
            } else {
                lerp_f32(
                    CURSOR_MOVE_MIN_S,
                    CURSOR_MOVE_MAX_S,
                    (dist_to_start / (600.0 * scale)).clamp(0.0, 1.0),
                )
            };
            self.dragging_now = false;
            self.pending_drag = Some((x1, y1, x2, y2));
            self.begin_flight(x1, y1, dur, CURSOR_ARC_FRAC, CURSOR_ARC_MAX_LOGICAL * scale);
        }
    }

    fn tick(&mut self, dt: f32, now: Instant, time_s: f32, scale: f32) {
        self.ripples
            .retain(|r| now.duration_since(r.started_at).as_secs_f32() < CURSOR_RIPPLE_LIFE_S);

        if !self.visible {
            return;
        }

        if self.flying {
            self.flight_elapsed_s += dt;
            let raw_t = (self.flight_elapsed_s / self.flight_dur_s).clamp(0.0, 1.0);
            let eased = ease_out_cubic(raw_t);
            let pt = eval_quad_pt(
                [self.start_x, self.start_y],
                [self.ctrl_x, self.ctrl_y],
                [self.target_x, self.target_y],
                eased,
            );
            self.cx = pt[0];
            self.cy = pt[1];
            self.push_trail(self.cx, self.cy, time_s);

            if raw_t >= 1.0 {
                self.cx = self.target_x;
                self.cy = self.target_y;
                self.flying = false;
                if let Some((x1, y1, x2, y2)) = self.pending_drag.take() {
                    self.dragging_now = true;
                    self.trigger_click(x1, y1, now);
                    let drag_dist = (x2 - x1).hypot(y2 - y1);
                    let drag_dur = lerp_f32(
                        CURSOR_DRAG_MIN_S,
                        CURSOR_DRAG_MAX_S,
                        (drag_dist / (500.0 * scale)).clamp(0.0, 1.0),
                    );
                    self.pending_click = true;
                    self.begin_flight(x2, y2, drag_dur, 0.05, 18.0 * scale);
                    self.last_cmd_at = now;
                } else if self.pending_click {
                    self.pending_click = false;
                    self.dragging_now = false;
                    self.trigger_click(self.cx, self.cy, now);
                } else {
                    self.dragging_now = false;
                }
            }
        } else if self.squish_elapsed_s.is_none() {
            self.idle_since_land_s += dt;
        }

        if let Some(se) = self.squish_elapsed_s {
            let next = se + dt;
            if next >= CURSOR_SQUISH_S {
                self.squish_elapsed_s = None;
            } else {
                self.squish_elapsed_s = Some(next);
            }
        }

        self.prune_trail(time_s);

        if !self.flying && self.pending_drag.is_none() && !self.fading_out {
            if now.duration_since(self.last_cmd_at).as_secs_f32() >= CURSOR_IDLE_HOLD_S {
                self.fading_out = true;
                self.fade_t = 0.0;
            }
        }

        if self.fading_out {
            self.fade_t = (self.fade_t + dt / CURSOR_FADE_OUT_S).min(1.0);
            self.alpha = (1.0 - ease_out_cubic(self.fade_t)).clamp(0.0, 1.0);
            if self.fade_t >= 1.0 {
                self.visible = false;
                self.alpha = 0.0;
                self.trail.clear();
                self.fading_out = false;
            }
        }
    }

    #[inline]
    fn squish_scale(&self) -> f32 {
        match self.squish_elapsed_s {
            Some(se) => cursor_squish_curve(se),
            None if self.dragging_now => 0.91,
            None => 1.0,
        }
    }

    #[inline]
    fn render_tip(&self, scale: f32, time_s: f32) -> (f32, f32) {
        let hover_blend = if self.flying || self.squish_elapsed_s.is_some() || self.dragging_now {
            0.0
        } else {
            smoothstep01(self.idle_since_land_s / 0.25)
        };
        let dy = (time_s * TAU * 0.55).sin() * CURSOR_HOVER_AMP_LOGICAL * scale * hover_blend;
        (self.cx, self.cy + dy)
    }

    fn bbox(&self, scale: f32, virt: PixelRect) -> Option<PixelRect> {
        let mut acc: Option<PixelRect> = None;

        if self.visible && self.alpha > 0.004 {
            let l = (self.cx - 32.0 * scale).floor() as i32;
            let t = (self.cy - 32.0 * scale).floor() as i32;
            let r = (self.cx + 54.0 * scale).ceil() as i32;
            let b = (self.cy + 58.0 * scale).ceil() as i32;
            if let Some(rc) = PixelRect::from_ltrb(l, t, r, b) {
                acc = Some(union_rect(acc, rc));
            }
            let tpad = (14.0 * scale).ceil() as i32;
            for s in &self.trail {
                let sx = s.x.round() as i32;
                let sy = s.y.round() as i32;
                acc = Some(union_rect(
                    acc,
                    PixelRect {
                        x: sx - tpad,
                        y: sy - tpad,
                        w: tpad * 2 + 1,
                        h: tpad * 2 + 1,
                    },
                ));
            }
        }

        let rpad = (42.0 * scale).ceil() as i32 + (16.0 * scale).ceil() as i32;
        for rip in &self.ripples {
            let rx = rip.x.round() as i32;
            let ry = rip.y.round() as i32;
            acc = Some(union_rect(
                acc,
                PixelRect {
                    x: rx - rpad,
                    y: ry - rpad,
                    w: rpad * 2 + 1,
                    h: rpad * 2 + 1,
                },
            ));
        }

        acc.and_then(|r| clamp_rect(r, virt))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_trail(
        &self,
        buf: &mut [u8],
        stride: i32,
        w: i32,
        h: i32,
        origin_x: f32,
        origin_y: f32,
        scale: f32,
        time_s: f32,
    ) {
        if self.trail.len() < 2 || self.alpha <= 0.004 {
            return;
        }
        let mut pts: [(f32, f32, f32); CURSOR_TRAIL_MAX_PTS] = [(0.0, 0.0, 0.0); CURSOR_TRAIL_MAX_PTS];
        let n = self.trail.len().min(CURSOR_TRAIL_MAX_PTS);
        for i in 0..n {
            let s = self.trail[i];
            let u = (1.0 - (time_s - s.t_s) / CURSOR_TRAIL_MAX_AGE_S).clamp(0.0, 1.0);
            pts[i] = (s.x - origin_x, s.y - origin_y, u);
        }
        draw_cursor_trail_mist(buf, stride, w, h, &pts[..n], scale, self.alpha);
    }
}

// Unified scanline-banded SDF mist ribbon (zero seams, zero overlap double-blend).
fn draw_cursor_trail_mist(
    buf: &mut [u8],
    stride: i32,
    w: i32,
    h: i32,
    pts: &[(f32, f32, f32)], // (local_x, local_y, age_u in 0=tail..1=head)
    scale: f32,
    master_alpha: f32,
) {
    let seg_count = pts.len().saturating_sub(1);
    if seg_count == 0 || master_alpha <= 0.004 {
        return;
    }
    let max_hw = 6.2 * scale;
    let pad = (max_hw + 2.0).ceil() as i32;

    #[derive(Clone, Copy)]
    struct SegInfo {
        x0: f32,
        y0: f32,
        u0: f32,
        vx: f32,
        vy: f32,
        inv_l2: f32,
        y_min: i32,
        y_max: i32,
        x_min: i32,
        x_max: i32,
    }

    let mut segs: [SegInfo; CURSOR_TRAIL_MAX_PTS] = [SegInfo {
        x0: 0.0,
        y0: 0.0,
        u0: 0.0,
        vx: 0.0,
        vy: 0.0,
        inv_l2: 0.0,
        y_min: 0,
        y_max: -1,
        x_min: 0,
        x_max: -1,
    }; CURSOR_TRAIL_MAX_PTS];
    let mut active_n = 0usize;
    let mut global_y0 = h;
    let mut global_y1 = -1;

    for i in 0..seg_count {
        let (x0, y0, u0) = pts[i];
        let (x1, y1, u1) = pts[i + 1];
        if u0 <= 0.002 && u1 <= 0.002 {
            continue;
        }
        let vx = x1 - x0;
        let vy = y1 - y0;
        let l2 = vx * vx + vy * vy;
        if l2 < 0.25 {
            continue;
        }
        let sy0 = (y0.min(y1).floor() as i32 - pad).max(0);
        let sy1 = (y0.max(y1).ceil() as i32 + pad).min(h - 1);
        let sx0 = (x0.min(x1).floor() as i32 - pad).max(0);
        let sx1 = (x0.max(x1).ceil() as i32 + pad).min(w - 1);
        if sy0 > sy1 || sx0 > sx1 {
            continue;
        }
        global_y0 = global_y0.min(sy0);
        global_y1 = global_y1.max(sy1);
        segs[active_n] = SegInfo {
            x0,
            y0,
            u0,
            vx,
            vy,
            inv_l2: 1.0 / l2,
            y_min: sy0,
            y_max: sy1,
            x_min: sx0,
            x_max: sx1,
        };
        active_n += 1;
        let _ = u1; // stored on next pt; read via pts[i+1].2? store du directly!
    }
    if active_n == 0 || global_y0 > global_y1 {
        return;
    }

    // Store per-segment du cleanly by rebuilding via matching pts pairs.
    let mut dus = [0.0f32; CURSOR_TRAIL_MAX_PTS];
    {
        let mut k = 0usize;
        for i in 0..seg_count {
            let (x0, y0, u0) = pts[i];
            let (x1, y1, u1) = pts[i + 1];
            if u0 <= 0.002 && u1 <= 0.002 {
                continue;
            }
            let vx = x1 - x0;
            let vy = y1 - y0;
            if vx * vx + vy * vy < 0.25 {
                continue;
            }
            let sy0 = (y0.min(y1).floor() as i32 - pad).max(0);
            let sy1 = (y0.max(y1).ceil() as i32 + pad).min(h - 1);
            let sx0 = (x0.min(x1).floor() as i32 - pad).max(0);
            let sx1 = (x0.max(x1).ceil() as i32 + pad).min(w - 1);
            if sy0 > sy1 || sx0 > sx1 {
                continue;
            }
            dus[k] = u1 - u0;
            k += 1;
        }
    }

    let mut intervals = [(0i32, 0i32); CURSOR_TRAIL_MAX_PTS];
    for py in global_y0..=global_y1 {
        let fy = py as f32 + 0.5;
        let mut ic = 0usize;
        for s in &segs[..active_n] {
            if py >= s.y_min && py <= s.y_max {
                intervals[ic] = (s.x_min, s.x_max);
                ic += 1;
            }
        }
        if ic == 0 {
            continue;
        }
        // Sort small stack slice by start x and merge overlapping intervals so every pixel is blended once.
        for a in 1..ic {
            let key = intervals[a];
            let mut b = a;
            while b > 0 && intervals[b - 1].0 > key.0 {
                intervals[b] = intervals[b - 1];
                b -= 1;
            }
            intervals[b] = key;
        }
        let mut cur_l = intervals[0].0;
        let mut cur_r = intervals[0].1;
        for idx in 1..=ic {
            if idx < ic && intervals[idx].0 <= cur_r + 1 {
                cur_r = cur_r.max(intervals[idx].1);
                continue;
            }
            for px in cur_l..=cur_r {
                let fx = px as f32 + 0.5;
                let mut best_score = f32::MAX;
                let mut best_falloff = 0.0f32;
                let mut best_u = 0.0f32;
                for si in 0..active_n {
                    let s = &segs[si];
                    if px < s.x_min || px > s.x_max || py < s.y_min || py > s.y_max {
                        continue;
                    }
                    let t = (((fx - s.x0) * s.vx + (fy - s.y0) * s.vy) * s.inv_l2).clamp(0.0, 1.0);
                    let d = (fx - (s.x0 + t * s.vx)).hypot(fy - (s.y0 + t * s.vy));
                    let u = (s.u0 + t * dus[si]).clamp(0.0, 1.0);
                    let hw = lerp_f32(1.0, 5.8, u.sqrt()) * scale;
                    if d >= hw {
                        continue;
                    }
                    let norm_d = d / hw;
                    if norm_d < best_score {
                        best_score = norm_d;
                        let f = 1.0 - norm_d * norm_d;
                        best_falloff = f * f;
                        best_u = u;
                    }
                }
                if best_falloff > 0.002 {
                    let tail_fade = smoothstep01(best_u) * (0.28 + 0.72 * best_u);
                    let a = 0.40 * best_falloff * tail_fade * master_alpha;
                    if a > 0.002 {
                        let col = if best_u < 0.5 {
                            lerp_rgb(
                                lerp_rgb(AG_GREEN, AG_CYAN_RIPPLE, 0.65),
                                AG_CYAN_RIPPLE,
                                best_u * 2.0,
                            )
                        } else {
                            lerp_rgb(AG_CYAN_RIPPLE, AG_BLUE, (best_u - 0.5) * 1.4)
                        };
                        blend_premul_f32(buf, stride, w, h, px, py, col, a);
                    }
                }
            }
            if idx < ic {
                cur_l = intervals[idx].0;
                cur_r = intervals[idx].1;
            }
        }
    }
}

// Corner rounding radius applied via SDF offset (d - r) in logical px (~18.0 × 20.4 outer silhouette).
const CURSOR_CORNER_R: f32 = 2.1;

// Inset base arrow polygon (16 vertices, logical px) paired with SDF offset CURSOR_CORNER_R.
// Convex vertices (tip, left/right wings) become exact r=2.1px circular arcs; the concave inner
// notch uses a tangent-continuous circular arc fillet of R_in = r + 2.4px -> outer r=2.4px.
// The front tip arc center sits at bis_tip * r so the tip edge touches (0, 0) cleanly.
fn cursor_outline_pts() -> &'static [[f32; 2]] {
    static OUTLINE: std::sync::OnceLock<Vec<[f32; 2]>> = std::sync::OnceLock::new();
    OUTLINE.get_or_init(|| {
        let r = CURSOR_CORNER_R;
        let notch_outer_r = 2.4f32;
        let w_span = 18.0f32;
        let h_span = 20.4f32;

        let dx_c = w_span - 2.0 * r;
        let dy_c = h_span - 2.0 * r;

        let norm = |v: [f32; 2]| -> [f32; 2] {
            let l = v[0].hypot(v[1]).max(1e-5);
            [v[0] / l, v[1] / l]
        };
        let sub = |a: [f32; 2], b: [f32; 2]| -> [f32; 2] { [a[0] - b[0], a[1] - b[1]] };
        let add = |a: [f32; 2], b: [f32; 2]| -> [f32; 2] { [a[0] + b[0], a[1] + b[1]] };
        let mul = |a: [f32; 2], s: f32| -> [f32; 2] { [a[0] * s, a[1] * s] };

        let c0_raw = [0.0f32, 0.0];
        let c1_raw = [0.245 * dx_c, dy_c];
        let c2_raw = [0.50 * dx_c, 0.56 * dy_c];
        let c3_raw = [dx_c, 0.485 * dy_c];

        let d01 = norm(sub(c1_raw, c0_raw));
        let d03 = norm(sub(c3_raw, c0_raw));
        let bis_tip = norm(add(d01, d03));
        let shift = mul(bis_tip, r);

        let c0 = add(c0_raw, shift);
        let c1 = add(c1_raw, shift);
        let c2 = add(c2_raw, shift);
        let c3 = add(c3_raw, shift);

        // Exact circular arc fillet on the concave inner notch (offset by r -> outer r=2.4px).
        let u1 = norm(sub(c1, c2));
        let u3 = norm(sub(c3, c2));
        let dot13 = (u1[0] * u3[0] + u1[1] * u3[1]).clamp(-1.0, 1.0);
        let ang = dot13.acos();
        let half_ang = (ang * 0.5).max(1e-3);
        let r_in = r + notch_outer_r;
        let max_t = 0.65 * sub(c1, c2)[0].hypot(sub(c1, c2)[1]).min(sub(c3, c2)[0].hypot(sub(c3, c2)[1]));
        let t_dist = (r_in / half_ang.tan()).min(max_t);
        let r_in_eff = t_dist * half_ang.tan();
        let t1 = add(c2, mul(u1, t_dist));
        let t3 = add(c2, mul(u3, t_dist));
        let bis_n = norm(add(u1, u3));
        let center_dist = r_in_eff / half_ang.sin();
        let cc = add(c2, mul(bis_n, center_dist));
        let a1 = (t1[1] - cc[1]).atan2(t1[0] - cc[0]);
        let a3 = (t3[1] - cc[1]).atan2(t3[0] - cc[0]);
        let mut da = a3 - a1;
        while da > std::f32::consts::PI {
            da -= TAU;
        }
        while da < -std::f32::consts::PI {
            da += TAU;
        }

        const NOTCH_SEGS: usize = 12;
        let mut pts = Vec::with_capacity(3 + NOTCH_SEGS + 1);
        pts.push(c0);
        pts.push(c1);
        for i in 0..=NOTCH_SEGS {
            let a = a1 + da * (i as f32 / NOTCH_SEGS as f32);
            pts.push([cc[0] + a.cos() * r_in_eff, cc[1] + a.sin() * r_in_eff]);
        }
        pts.push(c3);
        pts
    })
}

fn cursor_poly_sdf(u: f32, v: f32, poly: &[[f32; 2]]) -> f32 {
    let n = poly.len();
    let mut min_d = f32::MAX;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let d = dist_to_seg(u, v, a[0], a[1], b[0], b[1]);
        if d < min_d {
            min_d = d;
        }
    }
    if point_in_polygon(u, v, poly) {
        -min_d
    } else {
        min_d
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_skydive_cursor(
    buf: &mut [u8],
    stride: i32,
    w: i32,
    h: i32,
    tip_x: f32,
    tip_y: f32,
    scale: f32,
    squish: f32,
    time_s: f32,
    master_alpha: f32,
) {
    if master_alpha <= 0.004 {
        return;
    }
    let poly = cursor_outline_pts();
    let s = (scale * squish).max(0.25);

    // 1. Soft feathered mist halo behind the pointer body (airy, zero neon clutter).
    let halo_cx = tip_x + 7.6 * s;
    let halo_cy = tip_y + 9.6 * s;
    let halo_r = 22.5 * scale;
    let inv_2sig2 = 1.0 / (2.0 * (10.2 * scale) * (10.2 * scale));
    let hx0 = ((halo_cx - halo_r).floor() as i32).max(0);
    let hy0 = ((halo_cy - halo_r).floor() as i32).max(0);
    let hx1 = ((halo_cx + halo_r).ceil() as i32).min(w - 1);
    let hy1 = ((halo_cy + halo_r).ceil() as i32).min(h - 1);
    let halo_r2 = halo_r * halo_r;
    for py in hy0..=hy1 {
        let dy = py as f32 + 0.5 - halo_cy;
        for px in hx0..=hx1 {
            let dx = px as f32 + 0.5 - halo_cx;
            let d2 = dx * dx + dy * dy;
            if d2 >= halo_r2 {
                continue;
            }
            let fall = (-d2 * inv_2sig2).exp();
            let edge_t = 1.0 - (d2 / halo_r2).clamp(0.0, 1.0);
            let a = 0.19 * fall * edge_t * master_alpha;
            if a > 0.002 {
                let mix_t = ((dy.atan2(dx) + time_s * 0.9).sin() * 0.5 + 0.5).clamp(0.0, 1.0);
                let col = lerp_rgb(AG_BLUE, AG_CYAN_RIPPLE, mix_t);
                blend_premul_f32(buf, stride, w, h, px, py, col, a);
            }
        }
    }

    // 2. Drop-shadow (dy=+1.7px), tight ambient framing edge (for pure white apps),
    //    luminous Antigravity gradient body, top-left warm shimmer & 1.15px white inner sheen.
    let sh_dx = 0.4 * scale;
    let sh_dy = 1.7 * scale;
    let min_x = ((tip_x - 5.0 * scale).floor() as i32).max(0);
    let max_x = ((tip_x + 23.0 * scale).ceil() as i32).min(w - 1);
    let min_y = ((tip_y - 4.5 * scale).floor() as i32).max(0);
    let max_y = ((tip_y + 26.0 * scale).ceil() as i32).min(h - 1);

    let wave = (time_s * 2.1).sin() * 0.5 + 0.5;
    let sheen_band = 1.15 * scale;
    let ao_w = 1.15 * scale;
    let sh_blur = 3.0 * scale;

    for py in min_y..=max_y {
        let fy = py as f32 + 0.5;
        for px in min_x..=max_x {
            let fx = px as f32 + 0.5;

            // Soft dark drop-shadow shifted by (dx=+0.4, dy=+1.7) logical px.
            let us = (fx - tip_x - sh_dx) / s;
            let vs = (fy - tip_y - sh_dy) / s;
            if us > -4.8 && us < 21.5 && vs > -4.5 && vs < 24.5 {
                let sd_sh = (cursor_poly_sdf(us, vs, poly) - CURSOR_CORNER_R) * s;
                if sd_sh < sh_blur {
                    let sh_cov = if sd_sh <= 0.0 {
                        1.0
                    } else {
                        let t = 1.0 - sd_sh / sh_blur;
                        t * t * (3.0 - 2.0 * t)
                    };
                    blend_premul_f32(
                        buf,
                        stride,
                        w,
                        h,
                        px,
                        py,
                        SHADOW_INK,
                        0.34 * sh_cov * master_alpha,
                    );
                }
            }

            let u = (fx - tip_x) / s;
            let v = (fy - tip_y) / s;
            if u < -3.0 || u > 20.0 || v < -2.6 || v > 23.0 {
                continue;
            }
            let sd = (cursor_poly_sdf(u, v, poly) - CURSOR_CORNER_R) * s;

            // Whisper-thin dark silhouette edge outside the body so it pops cleanly on white apps.
            if sd > -0.25 && sd < ao_w {
                let t = (1.0 - (sd.max(0.0) / ao_w)).clamp(0.0, 1.0);
                blend_premul_f32(
                    buf,
                    stride,
                    w,
                    h,
                    px,
                    py,
                    SHADOW_INK,
                    0.30 * t * t * master_alpha,
                );
            }

            let body_cov = (0.5 - sd).clamp(0.0, 1.0);
            if body_cov <= 0.0 {
                continue;
            }

            // Luminous Antigravity blue -> cyan -> soft emerald gradient.
            let shimmer = ((u - v) * 0.11 + time_s * 1.9).sin() * 0.07;
            let t_diag = ((u * 0.50 + v * 0.58) / 17.4 + shimmer).clamp(0.0, 1.0);
            let mut col = if t_diag < 0.58 {
                lerp_rgb(AG_BLUE, AG_CYAN_RIPPLE, t_diag / 0.58)
            } else {
                lerp_rgb(
                    AG_CYAN_RIPPLE,
                    lerp_rgb(AG_CYAN_RIPPLE, AG_GREEN, 0.56),
                    (t_diag - 0.58) / 0.42,
                )
            };

            // Subtle top-left Antigravity warm shimmer (gold -> amber) matching Exact 1 cloud.
            let d_warm = (u - 2.6).hypot(v - 3.2);
            let warm = (1.0 - d_warm / 10.8).clamp(0.0, 1.0);
            if warm > 0.0 {
                let wcol = lerp_rgb(AG_YELLOW, AG_AMBER, (u / 8.0).clamp(0.0, 1.0));
                col = lerp_rgb(col, wcol, warm * warm * (0.36 + 0.08 * wave));
            }

            // Gentle internal glass bevel brightness toward the top-left leading edge.
            let top_glaze = (1.0 - (u * 0.35 + v * 0.85) / 14.2).clamp(0.0, 1.0);
            if top_glaze > 0.0 {
                col = lerp_rgb(col, [255, 255, 255], top_glaze * top_glaze * 0.16);
            }

            // Crisp soft white ~1.15px inner sheen rim (brightest along outer top-left edges).
            let inner_d = -sd;
            if inner_d >= -0.5 && inner_d <= sheen_band {
                let rim_t = (1.0 - (inner_d.max(0.0) / sheen_band)).clamp(0.0, 1.0);
                let dir_bias = 0.70 + 0.30 * (1.0 - (u * 0.4 + v * 0.5) / 19.0).clamp(0.0, 1.0);
                col = lerp_rgb(col, [255, 255, 255], (rim_t * rim_t * 0.82 * dir_bias).clamp(0.0, 0.88));
            }

            // Subtle pinpoint tip gleam so hotspot feels exact at (cx, cy).
            let d_tip = u.hypot(v);
            if d_tip < 2.8 {
                let tp = 1.0 - d_tip / 2.8;
                col = lerp_rgb(col, [255, 255, 255], tp * tp * 0.55);
            }

            blend_premul_f32(buf, stride, w, h, px, py, col, body_cov * 0.98 * master_alpha);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_frosted_badge(
    buf: &mut [u8],
    stride: i32,
    w: i32,
    h: i32,
    x: i32,
    y: i32,
    pw: i32,
    ph: i32,
    scale: f32,
    accent: [u8; 3],
) {
    let r = ph as f32 * 0.5;
    let cx = x as f32 + pw as f32 * 0.5;
    let cy = y as f32 + r;
    let hx = (pw as f32 * 0.5 - r).max(0.0);
    let border_half = 0.6 * scale;
    let pad = (4.0 * scale).ceil() as i32;

    for py in (y - pad).max(0)..=(y + ph + pad).min(h - 1) {
        let fy = py as f32 + 0.5;
        let y_rel = fy - y as f32;
        for px in (x - pad).max(0)..=(x + pw + pad).min(w - 1) {
            let fx = px as f32 + 0.5;
            let d = rounded_rect_sdf(fx, fy, cx, cy, hx, 0.0, r);
            if d > 3.5 * scale {
                continue;
            }
            if d <= 0.5 {
                let fcov = (0.5 - d).clamp(0.0, 1.0);
                let top_t = (1.0 - (y_rel / ph as f32).clamp(0.0, 1.0)) * 0.55;
                let bg = lerp_rgb(BADGE_BG_DARK, BADGE_BG_INNER, top_t);
                blend_premul_f32(buf, stride, w, h, px, py, bg, fcov * 0.88);
                if d >= -1.6 * scale && d <= -0.35 * scale && y_rel < ph as f32 * 0.45 {
                    blend_premul_f32(buf, stride, w, h, px, py, [255, 255, 255], fcov * 0.11);
                }
            }
            let bcov = (0.5 - (d.abs() - border_half)).clamp(0.0, 1.0);
            if bcov > 0.0 {
                blend_premul_f32(buf, stride, w, h, px, py, accent, bcov * 0.90);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Win32 Window Procedure & Thread Entry
// ---------------------------------------------------------------------------

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_OVERLAY_UPDATE | WM_VOICE_WAKE | WM_TIMER | WM_DISPLAYCHANGE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayEngine;
            if !ptr.is_null() {
                let engine = &mut *ptr;
                if msg == WM_OVERLAY_UPDATE {
                    engine.on_update();
                } else if msg == WM_VOICE_WAKE {
                    engine.on_voice_wake();
                } else if msg == WM_TIMER && wparam.0 == TIMER_ANIM_ID {
                    engine.on_timer();
                } else if msg == WM_DISPLAYCHANGE {
                    engine.on_display_change();
                }
                return LRESULT(0);
            }
        }
        WM_NCDESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayEngine;
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn create_layered_hwnd(class_name: &[u16], ex_style: WINDOW_EX_STYLE) -> Option<HWND> {
    let hwnd = match CreateWindowExW(
        ex_style,
        PCWSTR(class_name.as_ptr()),
        PCWSTR::null(),
        WS_POPUP,
        0,
        0,
        16,
        16,
        HWND(std::ptr::null_mut()),
        None,
        None,
        None,
    ) {
        Ok(h) if !h.0.is_null() => h,
        _ => return None,
    };
    if std::env::var("SKYDIVE_ALLOW_CAPTURE").ok().as_deref() != Some("1") {
        if let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
            eprintln!(
                "agy-skydive-mcp: SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) failed: {e}"
            );
        }
    }
    Some(hwnd)
}

fn overlay_thread_main(
    hwnd_slot: Arc<AtomicIsize>,
    pending: Arc<Mutex<Vec<OverlayCmd>>>,
    hwnd_meter: Arc<AtomicIsize>,
) {
    unsafe {
        let class_name = to_wide_null(OVERLAY_CLASS_NAME);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(overlay_wnd_proc),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;

        let Some(hwnd_pill) = create_layered_hwnd(&class_name, ex_style) else {
            return;
        };
        let hwnd_annot = create_layered_hwnd(&class_name, ex_style).unwrap_or_default();
        let voice_meter = VoiceMeterHandle::spawn(hwnd_meter);

        let engine = Box::new(OverlayEngine::new(
            pending,
            voice_meter,
            hwnd_pill,
            hwnd_annot,
        ));
        SetWindowLongPtrW(hwnd_pill, GWLP_USERDATA, Box::into_raw(engine) as isize);

        hwnd_slot.store(hwnd_pill.0 as isize, Ordering::Release);
        let _ = PostMessageW(hwnd_pill, WM_OVERLAY_UPDATE, WPARAM(0), LPARAM(0));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ---------------------------------------------------------------------------
// Unit Tests + Visual Self-Verification Frame Renderer
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn adler32(data: &[u8]) -> u32 {
        let mut a = 1u32;
        let mut b = 0u32;
        for &byte in data {
            a = (a + byte as u32) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }

    fn push_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(payload);
        let mut crc_buf = Vec::with_capacity(4 + payload.len());
        crc_buf.extend_from_slice(tag);
        crc_buf.extend_from_slice(payload);
        out.extend_from_slice(&crc32(&crc_buf).to_be_bytes());
    }

    fn write_rgb_png(path: &str, w: u32, h: u32, rgb: &[u8]) -> std::io::Result<()> {
        assert_eq!(rgb.len(), (w * h * 3) as usize);
        let mut raw = Vec::with_capacity(((w * 3 + 1) * h) as usize);
        for y in 0..h as usize {
            raw.push(0); // filter type 0 (None)
            let start = y * (w as usize) * 3;
            raw.extend_from_slice(&rgb[start..start + (w as usize) * 3]);
        }
        // RFC 1950 zlib stream with uncompressed DEFLATE stored blocks (zero external deps).
        let mut zlib = Vec::with_capacity(raw.len() + 64);
        zlib.extend_from_slice(&[0x78, 0x01]);
        let mut pos = 0usize;
        while pos < raw.len() {
            let chunk = (raw.len() - pos).min(65535);
            let is_final = if pos + chunk >= raw.len() { 1u8 } else { 0u8 };
            zlib.push(is_final);
            let len16 = chunk as u16;
            zlib.extend_from_slice(&len16.to_le_bytes());
            zlib.extend_from_slice(&(!len16).to_le_bytes());
            zlib.extend_from_slice(&raw[pos..pos + chunk]);
            pos += chunk;
        }
        zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

        let mut png = Vec::with_capacity(zlib.len() + 128);
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB
        push_png_chunk(&mut png, b"IHDR", &ihdr);
        push_png_chunk(&mut png, b"IDAT", &zlib);
        push_png_chunk(&mut png, b"IEND", &[]);
        if let Some(parent) = std::path::Path::new(path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(path, png)
    }

    fn composite_premul_onto_rgb(
        dst: &mut [u8],
        dst_w: usize,
        dst_h: usize,
        dst_x: i32,
        dst_y: i32,
        src_bgra: &[u8],
        src_stride: usize,
        src_w: usize,
        src_h: usize,
        zoom: usize,
    ) {
        for sy in 0..src_h {
            for sx in 0..src_w {
                let sidx = (sy * src_stride + sx) * 4;
                let sb = src_bgra[sidx] as f32;
                let sg = src_bgra[sidx + 1] as f32;
                let sr = src_bgra[sidx + 2] as f32;
                let sa = src_bgra[sidx + 3] as f32 / 255.0;
                if sa <= 0.0 {
                    continue;
                }
                let inv = 1.0 - sa;
                for zy in 0..zoom {
                    let py = dst_y + (sy * zoom + zy) as i32;
                    if py < 0 || py >= dst_h as i32 {
                        continue;
                    }
                    for zx in 0..zoom {
                        let px = dst_x + (sx * zoom + zx) as i32;
                        if px < 0 || px >= dst_w as i32 {
                            continue;
                        }
                        let didx = (py as usize * dst_w + px as usize) * 3;
                        dst[didx] = (sr + dst[didx] as f32 * inv).round().clamp(0.0, 255.0) as u8;
                        dst[didx + 1] =
                            (sg + dst[didx + 1] as f32 * inv).round().clamp(0.0, 255.0) as u8;
                        dst[didx + 2] =
                            (sb + dst[didx + 2] as f32 * inv).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
    }

    fn fill_rect_rgb(dst: &mut [u8], dst_w: usize, x0: usize, y0: usize, w: usize, h: usize, col: [u8; 3]) {
        for y in y0..y0 + h {
            for x in x0..x0 + w {
                let idx = (y * dst_w + x) * 3;
                dst[idx] = col[0];
                dst[idx + 1] = col[1];
                dst[idx + 2] = col[2];
            }
        }
    }

    #[test]
    fn parse_hex_color_works() {
        assert_eq!(parse_hex_color(Some("#3186FF"), [0, 0, 0]), [49, 134, 255]);
        assert_eq!(parse_hex_color(Some("fc413d"), [0, 0, 0]), [252, 65, 61]);
        assert_eq!(parse_hex_color(Some("bad"), [1, 2, 3]), [1, 2, 3]);
    }

    #[test]
    fn hud_state_pill_policy_matches_skydive_minimalism() {
        assert!(!HudState::Idle.allows_pill());
        assert!(!HudState::Listening.allows_pill());
        assert!(!HudState::Observing.allows_pill());
        assert!(!HudState::Speaking.allows_pill());
        assert!(!HudState::Aborted.allows_pill());
        assert!(HudState::Acting.allows_pill());
        assert!(HudState::Guiding.allows_pill());
    }

    #[test]
    fn cloud_morph_expands_with_voice() {
        let (r0, rn0, max0) = cloud_contour_table(24.0, 1.2, 0.0, 0.0);
        let (r8, rn8, max8) = cloud_contour_table(24.0, 1.2, 0.80, 0.0);
        assert!(rn8 > rn0 * 1.10);
        assert!(max8 > max0 * 1.15);
        let span0 = r0.iter().copied().fold(f32::MIN, f32::max)
            - r0.iter().copied().fold(f32::MAX, f32::min);
        let span8 = r8.iter().copied().fold(f32::MIN, f32::max)
            - r8.iter().copied().fold(f32::MAX, f32::min);
        assert!(span8 > span0 * 2.0, "voice should swell lobe undulation");
    }

    #[test]
    fn bbox_clamping_and_negative_monitors() {
        let virt = PixelRect {
            x: -1920,
            y: 0,
            w: 3840,
            h: 1080,
        };
        let items = vec![
            OverlayItem::Pulse {
                x: -1910,
                y: 20,
                label: Some("Клик".into()),
                color: AG_CYAN_RIPPLE,
            },
            OverlayItem::Arrow {
                x1: 100,
                y1: 200,
                x2: 240,
                y2: 260,
                label: None,
                color: AG_BLUE,
            },
        ];
        let sizes = vec![Some((64, 26)), None];
        let bbox = compute_annot_bbox_with_sizes(&items, &sizes, 1.0, virt).unwrap();
        assert!(bbox.x >= virt.x && bbox.y >= virt.y);
        assert!(bbox.right() <= virt.right() && bbox.bottom() <= virt.bottom());
    }

    #[test]
    fn premul_blend_invariants() {
        let mut buf = [0u8; 4];
        blend_premul_idx(&mut buf, 0, [49, 134, 255], 128);
        assert!(buf[3] == 128);
        assert!(buf[0] <= buf[3] && buf[1] <= buf[3] && buf[2] <= buf[3]);
    }

    #[test]
    fn arch_mask_is_centered_and_antialiased() {
        let arch = ArchMask::build(1.0);
        // Open arch cutout sits in the lower half between the two legs (svg y > 12.892).
        let cutout_a =
            arch.alpha[((arch.h * 3) / 4) as usize * arch.w as usize + (arch.w / 2) as usize];
        assert!(
            cutout_a < 10,
            "lower center arch cutout should be open, got {cutout_a}"
        );
        let max_a = *arch.alpha.iter().max().unwrap();
        assert!(max_a == 255);
        let aa_count = arch.alpha.iter().filter(|&&a| a > 0 && a < 255).count();
        assert!(aa_count > 30, "expected supersampled AA edge pixels, got {aa_count}");
    }

    #[test]
    fn render_verify_rust_cloud_png() {
        let scale = 1.0f32;
        let arch = ArchMask::build(scale);
        let mut text_cache = TextCache::new();
        let hdc = unsafe { GetDC(None) };
        assert!(!hdc.is_invalid(), "GetDC(None) failed");

        let frame_w = 240usize;
        let frame_h = 120usize;
        let render_one = |tc: &mut TextCache, p: &CloudPillFrameParams<'_>| -> Vec<u8> {
            let mut bgra = vec![0u8; frame_w * frame_h * 4];
            unsafe {
                render_cloud_pill_into_surface(
                    hdc,
                    &mut bgra,
                    frame_w as i32,
                    frame_w as i32,
                    frame_h as i32,
                    &arch,
                    tc,
                    p,
                );
            }
            // Verify zero clipping along outer frame boundary.
            for x in 0..frame_w {
                assert_eq!(bgra[x * 4 + 3], 0, "top edge clipped at x={x}");
                assert_eq!(
                    bgra[((frame_h - 1) * frame_w + x) * 4 + 3],
                    0,
                    "bottom edge clipped at x={x}"
                );
            }
            bgra
        };

        let f_calm = render_one(
            &mut text_cache,
            &CloudPillFrameParams {
                scale,
                time_s: 0.4,
                mesh_phase: 0.25,
                voice: 0.0,
                abort_blend: 0.0,
                master_alpha: 1.0,
                pill_reveal: 0.0,
                pill_text: None,
                shake_dx: 0.0,
            },
        );
        let f_speak = render_one(
            &mut text_cache,
            &CloudPillFrameParams {
                scale,
                time_s: 1.35,
                mesh_phase: 1.65,
                voice: 0.80,
                abort_blend: 0.0,
                master_alpha: 1.0,
                pill_reveal: 0.0,
                pill_text: None,
                shake_dx: 0.0,
            },
        );
        let f_pill = render_one(
            &mut text_cache,
            &CloudPillFrameParams {
                scale,
                time_s: 0.7,
                mesh_phase: 0.6,
                voice: 0.12,
                abort_blend: 0.0,
                master_alpha: 1.0,
                pill_reveal: 1.0,
                pill_text: Some("Нажимаю «Отправить»"),
                shake_dx: 0.0,
            },
        );
        let f_abort = render_one(
            &mut text_cache,
            &CloudPillFrameParams {
                scale,
                time_s: 0.2,
                mesh_phase: 0.2,
                voice: 0.0,
                abort_blend: 1.0,
                master_alpha: 0.96,
                pill_reveal: 0.0,
                pill_text: None,
                shake_dx: 0.0,
            },
        );

        unsafe {
            let _ = ReleaseDC(None, hdc);
        }

        // Verify ZERO white rim on calm cloud feather zone:
        // Any semi-transparent pixel (10 <= alpha <= 180) outside radius 22 must NOT be white!
        let cx = frame_w as f32 * 0.5;
        let cy = CLOUD_CENTER_Y_LOGICAL * scale;
        let mut feather_checked = 0usize;
        for y in 0..frame_h {
            for x in 0..frame_w {
                let d = (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy);
                if d > 22.0 {
                    let i = (y * frame_w + x) * 4;
                    let a = f_calm[i + 3];
                    if (10..=180).contains(&a) {
                        // Un-premultiply to verify actual color saturation (no white rim!).
                        let r = f_calm[i + 2] as f32 * 255.0 / a as f32;
                        let g = f_calm[i + 1] as f32 * 255.0 / a as f32;
                        let b = f_calm[i] as f32 * 255.0 / a as f32;
                        let max_c = r.max(g).max(b);
                        let min_c = r.min(g).min(b);
                        assert!(
                            !(min_c > 235.0 && max_c > 245.0),
                            "white rim detected at ({x},{y}) rgb=({r:.0},{g:.0},{b:.0}) a={a}"
                        );
                        feather_checked += 1;
                    }
                }
            }
        }
        assert!(feather_checked > 400, "expected rich feather mist pixels, got {feather_checked}");

        // Verify pill is completely absent in cloud-only frames and present in f_pill.
        let calm_slice = f_calm.as_slice();
        let pill_slice = f_pill.as_slice();
        let lower_alpha_calm: u32 = (96..108)
            .flat_map(|y| (40..200).map(move |x| calm_slice[(y * frame_w + x) * 4 + 3] as u32))
            .sum();
        let lower_alpha_pill: u32 = (86..98)
            .flat_map(|y| (60..180).map(move |x| pill_slice[(y * frame_w + x) * 4 + 3] as u32))
            .sum();
        assert!(lower_alpha_calm < 500, "cloud-only frame leaked into pill row: {lower_alpha_calm}");
        assert!(lower_alpha_pill > 100_000, "expected pill pixels in f_pill: {lower_alpha_pill}");

        // Verify symmetrical pill geometry and absence of the circular black stop button on the right.
        let mid_y = 87usize;
        let left_x = (0..frame_w)
            .find(|&x| pill_slice[(mid_y * frame_w + x) * 4 + 3] >= 200)
            .expect("pill left edge missing");
        let right_x = (0..frame_w)
            .rev()
            .find(|&x| pill_slice[(mid_y * frame_w + x) * 4 + 3] >= 200)
            .expect("pill right edge missing");
        let center_sum = left_x as i32 + right_x as i32;
        assert!(
            (center_sum - (frame_w as i32 - 1)).abs() <= 1,
            "pill not horizontally centered: left={left_x} right={right_x}"
        );
        for y in 85..=89 {
            for x in (right_x.saturating_sub(12))..=(right_x.saturating_sub(4)) {
                let i = (y * frame_w + x) * 4;
                let a = pill_slice[i + 3] as f32;
                assert!(a >= 200.0, "expected solid pill at ({x},{y}), got a={a}");
                let r = pill_slice[i + 2] as f32 * 255.0 / a;
                let g = pill_slice[i + 1] as f32 * 255.0 / a;
                let b = pill_slice[i] as f32 * 255.0 / a;
                assert!(
                    r > 200.0 && g > 200.0 && b > 200.0,
                    "unexpected dark stop-button pixel at ({x},{y}) rgb=({r:.0},{g:.0},{b:.0})"
                );
            }
        }
        assert!((measure_pill_width(100, 1.0) - 132.0).abs() < 0.01);
        assert!((measure_pill_width(100, 1.5) - 148.0).abs() < 0.01);
        assert!((measure_pill_width(150, 1.5) - 198.0).abs() < 0.01);
        assert!((measure_pill_width(10, 1.0) - 64.0).abs() < 0.01);

        // Composite 1:1 top strip + 2x zoomed 4-panel split dark/light verification PNG.
        let out_w = 1920usize;
        let out_h = 470usize;
        let mut out_rgb = vec![0u8; out_w * out_h * 3];

        // Top row (y=0..150): 1:1 natural scale on split dark (#111827) / light (#F3F6FA) desktop.
        fill_rect_rgb(&mut out_rgb, out_w, 0, 0, out_w / 2, 150, [17, 24, 39]);
        fill_rect_rgb(&mut out_rgb, out_w, out_w / 2, 0, out_w / 2, 150, [243, 246, 250]);
        composite_premul_onto_rgb(&mut out_rgb, out_w, out_h, 120, 18, &f_calm, frame_w, frame_w, frame_h, 1);
        composite_premul_onto_rgb(&mut out_rgb, out_w, out_h, 390, 18, &f_speak, frame_w, frame_w, frame_h, 1);
        composite_premul_onto_rgb(&mut out_rgb, out_w, out_h, 660, 18, &f_pill, frame_w, frame_w, frame_h, 1);
        composite_premul_onto_rgb(&mut out_rgb, out_w, out_h, 1020, 18, &f_pill, frame_w, frame_w, frame_h, 1);
        composite_premul_onto_rgb(&mut out_rgb, out_w, out_h, 1320, 18, &f_calm, frame_w, frame_w, frame_h, 1);
        composite_premul_onto_rgb(&mut out_rgb, out_w, out_h, 1590, 18, &f_abort, frame_w, frame_w, frame_h, 1);

        // Bottom row (y=158..470): 2x close-ups, each card split dark left / light right!
        let cards = [&f_calm, &f_speak, &f_pill, &f_abort];
        let card_w = out_w / 4; // 480
        let card_y = 158usize;
        let card_h = out_h - card_y;
        fill_rect_rgb(&mut out_rgb, out_w, 0, 150, out_w, 8, [30, 41, 59]);
        for (idx, frame) in cards.iter().enumerate() {
            let x0 = idx * card_w;
            fill_rect_rgb(&mut out_rgb, out_w, x0, card_y, card_w / 2, card_h, [17, 24, 39]);
            fill_rect_rgb(
                &mut out_rgb,
                out_w,
                x0 + card_w / 2,
                card_y,
                card_w / 2,
                card_h,
                [248, 250, 252],
            );
            // Draw thin divider between cards.
            if idx > 0 {
                fill_rect_rgb(&mut out_rgb, out_w, x0, card_y, 3, card_h, [51, 65, 85]);
            }
            let zoom = 2usize;
            let dst_x = x0 as i32;
            let dst_y = card_y as i32 + 44;
            composite_premul_onto_rgb(
                &mut out_rgb,
                out_w,
                out_h,
                dst_x,
                dst_y,
                frame,
                frame_w,
                frame_w,
                frame_h,
                zoom,
            );
        }

        let out_dir = verify_out_dir();
        let path = out_dir.join("verify_rust_cloud.png");
        write_rgb_png(
            path.to_str().expect("utf8 path"),
            out_w as u32,
            out_h as u32,
            &out_rgb,
        )
        .expect("failed to write verify_rust_cloud.png");
    }

    #[test]
    fn skydive_cursor_choreography_and_bbox() {
        let t0 = Instant::now();
        let mut cur = SkydiveCursor::new(t0);
        let virt = PixelRect {
            x: -1920,
            y: 0,
            w: 3840,
            h: 1080,
        };
        let spawn = (960.0, 78.0);
        assert!(!cur.is_active());

        // Bezier perpendicular arc offset is clamped <= 42px @ 1x DPI.
        let (kx, ky) = bezier_arc_ctrl(0.0, 0.0, 1000.0, 0.0, CURSOR_ARC_FRAC, CURSOR_ARC_MAX_LOGICAL);
        assert!((kx - 500.0).abs() < 0.01);
        assert!((ky + 42.0).abs() < 0.01);

        // First move spawns from cloud and flies over 150ms.
        cur.command_move(-400.0, 500.0, true, spawn, 1.0, 0.0, t0);
        assert!(cur.visible && cur.flying);
        assert!((cur.cx - 960.0).abs() < 0.01 && (cur.cy - 78.0).abs() < 0.01);
        assert!((cur.flight_dur_s - 0.150).abs() < 1e-4);

        // Step midway through flight: trail fills and bbox stays clamped inside multi-monitor virt.
        let mut ts = 0.0f32;
        for step in 1..=5 {
            ts += 0.016;
            cur.tick(0.016, t0 + Duration::from_millis((step * 16) as u64), ts, 1.0);
        }
        assert!(cur.trail.len() >= 4);
        let mid_bbox = cur.bbox(1.0, virt).expect("cursor bbox");
        assert!(mid_bbox.x >= virt.x && mid_bbox.y >= virt.y);
        assert!(mid_bbox.right() <= virt.right() && mid_bbox.bottom() <= virt.bottom());

        // Finish flight -> triggers click squish + dual ripple.
        for step in 6..=11 {
            ts += 0.016;
            cur.tick(0.016, t0 + Duration::from_millis((step * 16) as u64), ts, 1.0);
        }
        assert!(!cur.flying);
        assert!((cur.cx + 400.0).abs() < 0.01 && (cur.cy - 500.0).abs() < 0.01);
        assert_eq!(cur.ripples.len(), 1);
        assert!(cursor_squish_curve(0.0385) < 0.86);
        assert!((cursor_squish_curve(0.0) - 1.0).abs() < 1e-4);
        assert!((cursor_squish_curve(0.110) - 1.0).abs() < 1e-4);

        // Idle hold 1100ms stays visible; fade-out 200ms hides cursor cleanly (0% CPU).
        let t_hold = t0 + Duration::from_millis(1200);
        cur.tick(0.016, t_hold, ts + 1.1, 1.0);
        assert!(cur.visible && cur.fading_out);
        for i in 1..=14 {
            cur.tick(0.016, t_hold + Duration::from_millis(i * 16), ts + 1.1 + i as f32 * 0.016, 1.0);
        }
        assert!(!cur.is_active(), "cursor should hide cleanly after hold+fade");
    }

    #[test]
    fn cloud_presence_constants_match_spec() {
        assert_eq!(CLOUD_PRESENCE_TTL_MS, 15_000);
        assert_eq!(PILL_CAPTION_TTL_MS, 1_800);
        assert_eq!(ABORT_DEFAULT_TTL_MS, 1_400);
        assert_eq!(VOICE_SILENCE_HOLD, Duration::from_millis(1500));
    }

    #[test]
    fn render_verify_rust_cursor_png() {
        let scale = 1.0f32;
        let t0 = Instant::now();
        let panel_w = 240usize;
        let panel_h = 150usize;

        // Helper to render one 240x150 premul BGRA frame of the real SkydiveCursor state machine.
        let render_flight_panel = || -> Vec<u8> {
            let mut cur = SkydiveCursor::new(t0);
            cur.command_move(176.0, 62.0, false, (26.0, 118.0), scale, 0.0, t0);
            let mut ts = 0.0f32;
            for i in 1..=8 {
                ts += 0.015;
                cur.tick(0.015, t0 + Duration::from_millis(i * 15), ts, scale);
            }
            let mut bgra = vec![0u8; panel_w * panel_h * 4];
            cur.draw_trail(&mut bgra, panel_w as i32, panel_w as i32, panel_h as i32, 0.0, 0.0, scale, ts);
            let (rx, ry) = cur.render_tip(scale, ts);
            draw_skydive_cursor(
                &mut bgra,
                panel_w as i32,
                panel_w as i32,
                panel_h as i32,
                rx,
                ry,
                scale,
                cur.squish_scale(),
                ts,
                cur.alpha,
            );
            // Zero clipping along outer border.
            for x in 0..panel_w {
                assert_eq!(bgra[x * 4 + 3], 0, "flight top clipped at x={x}");
                assert_eq!(bgra[((panel_h - 1) * panel_w + x) * 4 + 3], 0, "flight bot clipped at x={x}");
            }
            for y in 0..panel_h {
                assert_eq!(bgra[(y * panel_w) * 4 + 3], 0, "flight left clipped at y={y}");
                assert_eq!(bgra[(y * panel_w + panel_w - 1) * 4 + 3], 0, "flight right clipped at y={y}");
            }
            bgra
        };

        let render_click_panel = || -> Vec<u8> {
            let mut bgra = vec![0u8; panel_w * panel_h * 4];
            let tip_x = 114.0f32;
            let tip_y = 66.0f32;
            draw_dual_ripple(
                &mut bgra,
                panel_w as i32,
                panel_w as i32,
                panel_h as i32,
                tip_x,
                tip_y,
                0.145,
                scale,
                AG_CYAN_RIPPLE,
                AG_BLUE,
                1.0,
            );
            let squish = cursor_squish_curve(0.038); // peak ~0.84 tactile press dip
            draw_skydive_cursor(
                &mut bgra,
                panel_w as i32,
                panel_w as i32,
                panel_h as i32,
                tip_x,
                tip_y,
                scale,
                squish,
                0.42,
                1.0,
            );
            bgra
        };

        let render_rest_panel = || -> Vec<u8> {
            let mut bgra = vec![0u8; panel_w * panel_h * 4];
            draw_skydive_cursor(
                &mut bgra,
                panel_w as i32,
                panel_w as i32,
                panel_h as i32,
                108.0,
                58.0,
                scale,
                1.0,
                0.75,
                1.0,
            );
            bgra
        };

        let f_flight = render_flight_panel();
        let f_click = render_click_panel();
        let f_rest = render_rest_panel();

        // Sanity checks: tip pixel has strong opacity and trail pixels exist behind the flying cursor.
        let non_zero_flight = f_flight.chunks_exact(4).filter(|p| p[3] > 10).count();
        let non_zero_click = f_click.chunks_exact(4).filter(|p| p[3] > 10).count();
        assert!(non_zero_flight > 600, "expected cursor + trail mist pixels, got {non_zero_flight}");
        assert!(non_zero_click > 900, "expected cursor + dual ripple pixels, got {non_zero_click}");

        // Layout: 1800 × 560 verification sheet:
        //   Top row (y=0..168): 1x actual size on split dark (#111827) / light (#F8FAFC) backdrop
        //   Bottom row (y=176..560): 2.5x zoom (sampled cleanly as 5x2? use exact 2.5x bilinear/nearest!)
        let out_w = 1800usize;
        let out_h = 560usize;
        let mut out_rgb = vec![0u8; out_w * out_h * 3];

        let dark = [17, 24, 39];
        let light = [248, 250, 252];
        let div = [51, 65, 85];

        // Top row 1x: 3 cards × 600px wide, left dark / right light.
        let cards = [&f_flight, &f_click, &f_rest];
        fill_rect_rgb(&mut out_rgb, out_w, 0, 168, out_w, 8, [30, 41, 59]);
        for (idx, frame) in cards.iter().enumerate() {
            let x0 = idx * 600;
            fill_rect_rgb(&mut out_rgb, out_w, x0, 0, 300, 168, dark);
            fill_rect_rgb(&mut out_rgb, out_w, x0 + 300, 0, 300, 168, light);
            if idx > 0 {
                fill_rect_rgb(&mut out_rgb, out_w, x0, 0, 2, 168, div);
            }
            // Composite one copy on dark half and one copy on light half at 1x.
            composite_premul_onto_rgb(&mut out_rgb, out_w, out_h, x0 as i32 + 30, 10, frame, panel_w, panel_w, panel_h, 1);
            composite_premul_onto_rgb(&mut out_rgb, out_w, out_h, x0 as i32 + 330, 10, frame, panel_w, panel_w, panel_h, 1);
        }

        // Bottom row 2.5x zoom (600×375 each card, split dark left / light right right under cursor!).
        let composite_zoom_2_5 = |dst: &mut [u8], dx0: usize, dy0: usize, src: &[u8]| {
            let zw = (panel_w as f32 * 2.5).round() as usize; // 600
            let zh = (panel_h as f32 * 2.5).round() as usize; // 375
            for oy in 0..zh {
                let sy = ((oy as f32) / 2.5).floor() as usize;
                let sy = sy.min(panel_h - 1);
                let py = dy0 + oy;
                if py >= out_h {
                    continue;
                }
                for ox in 0..zw {
                    let sx = ((ox as f32) / 2.5).floor() as usize;
                    let sx = sx.min(panel_w - 1);
                    let px = dx0 + ox;
                    if px >= out_w {
                        continue;
                    }
                    let si = (sy * panel_w + sx) * 4;
                    let sa = src[si + 3] as f32 / 255.0;
                    if sa <= 0.0 {
                        continue;
                    }
                    let inv = 1.0 - sa;
                    let di = (py * out_w + px) * 3;
                    dst[di] = (src[si + 2] as f32 + dst[di] as f32 * inv).round().clamp(0.0, 255.0) as u8;
                    dst[di + 1] = (src[si + 1] as f32 + dst[di + 1] as f32 * inv).round().clamp(0.0, 255.0) as u8;
                    dst[di + 2] = (src[si] as f32 + dst[di + 2] as f32 * inv).round().clamp(0.0, 255.0) as u8;
                }
            }
        };

        for (idx, frame) in cards.iter().enumerate() {
            let x0 = idx * 600;
            let y0 = 176usize;
            let ch = out_h - y0;
            fill_rect_rgb(&mut out_rgb, out_w, x0, y0, 300, ch, dark);
            fill_rect_rgb(&mut out_rgb, out_w, x0 + 300, y0, 300, ch, light);
            if idx > 0 {
                fill_rect_rgb(&mut out_rgb, out_w, x0, y0, 2, ch, div);
            }
            composite_zoom_2_5(&mut out_rgb, x0, y0 + 4, frame);
        }

        let out_dir = verify_out_dir();
        let path = out_dir.join("verify_rust_cursor.png");
        write_rgb_png(
            path.to_str().expect("utf8 path"),
            out_w as u32,
            out_h as u32,
            &out_rgb,
        )
        .expect("failed to write verify_rust_cursor.png");
    }

    #[test]
    #[ignore]
    fn render_verify_rust_cursor_mp4() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let w = 640usize;
        let h = 360usize;
        let fps = 60u32;
        let frames = 120usize; // 2.0s @ 60fps
        let dt = 1.0f32 / fps as f32;
        let scale = 1.0f32;
        let arch = ArchMask::build(scale);
        let mut text_cache = TextCache::new();
        let hdc = unsafe { GetDC(None) };
        assert!(!hdc.is_invalid(), "GetDC(None) failed");

        // Prebuild clean split dark (#111827) / light (#F3F6FA) desktop mockup backdrop with two rounded target buttons.
        let mut base_rgb = vec![0u8; w * h * 3];
        let dark = [17u8, 24, 39];
        let light = [243u8, 246, 250];
        fill_rect_rgb(&mut base_rgb, w, 0, 0, w / 2, h, dark);
        fill_rect_rgb(&mut base_rgb, w, w / 2, 0, w / 2, h, light);
        fill_rect_rgb(&mut base_rgb, w, w / 2 - 1, 0, 2, h, [148, 163, 184]);

        let draw_mock_btn = |dst: &mut [u8], cx: f32, cy: f32, bw: f32, bh: f32, fill: [u8; 3], border: [u8; 3]| {
            let r = 9.0f32;
            let hx = bw * 0.5 - r;
            let hy = bh * 0.5 - r;
            let x0 = (cx - bw * 0.5 - 3.0).floor() as i32;
            let x1 = (cx + bw * 0.5 + 3.0).ceil() as i32;
            let y0 = (cy - bh * 0.5 - 3.0).floor() as i32;
            let y1 = (cy + bh * 0.5 + 3.0).ceil() as i32;
            for py in y0.max(0)..=y1.min(h as i32 - 1) {
                let fy = py as f32 + 0.5;
                for px in x0.max(0)..=x1.min(w as i32 - 1) {
                    let fx = px as f32 + 0.5;
                    let d = rounded_rect_sdf(fx, fy, cx, cy, hx, hy, r);
                    let fcov = (0.5 - d).clamp(0.0, 1.0);
                    let bcov = (0.5 - (d.abs() - 0.8)).clamp(0.0, 1.0);
                    if fcov > 0.0 || bcov > 0.0 {
                        let di = (py as usize * w + px as usize) * 3;
                        let mut rr = dst[di] as f32;
                        let mut gg = dst[di + 1] as f32;
                        let mut bb = dst[di + 2] as f32;
                        if fcov > 0.0 {
                            rr = fill[0] as f32 * fcov + rr * (1.0 - fcov);
                            gg = fill[1] as f32 * fcov + gg * (1.0 - fcov);
                            bb = fill[2] as f32 * fcov + bb * (1.0 - fcov);
                        }
                        if bcov > 0.0 {
                            rr = border[0] as f32 * bcov + rr * (1.0 - bcov);
                            gg = border[1] as f32 * bcov + gg * (1.0 - bcov);
                            bb = border[2] as f32 * bcov + bb * (1.0 - bcov);
                        }
                        dst[di] = rr.round().clamp(0.0, 255.0) as u8;
                        dst[di + 1] = gg.round().clamp(0.0, 255.0) as u8;
                        dst[di + 2] = bb.round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        };
        draw_mock_btn(&mut base_rgb, 160.0, 224.0, 240.0, 150.0, [24, 33, 52], [45, 58, 82]);
        draw_mock_btn(&mut base_rgb, 480.0, 224.0, 240.0, 150.0, [255, 255, 255], [222, 228, 236]);
        draw_mock_btn(&mut base_rgb, 190.0, 215.0, 118.0, 38.0, [34, 47, 74], [65, 92, 134]);
        draw_mock_btn(&mut base_rgb, 470.0, 195.0, 118.0, 38.0, [238, 242, 247], [198, 208, 222]);

        let out_mp4 = verify_out_dir().join("verify_rust_cursor.mp4");
        let out_mp4_str = out_mp4.to_str().expect("utf8 path");
        let mut child = Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-s",
                "640x360",
                "-r",
                "60",
                "-i",
                "-",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-crf",
                "18",
                "-movflags",
                "+faststart",
                out_mp4_str,
            ])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn ffmpeg");

        let mut stdin = child.stdin.take().expect("ffmpeg stdin");
        let t0 = Instant::now();
        let mut cur = SkydiveCursor::new(t0);
        let cloud_w = 240usize;
        let cloud_h = 120usize;
        let mut cloud_bgra = vec![0u8; cloud_w * cloud_h * 4];
        let mut annot_bgra = vec![0u8; w * h * 4];
        let mut frame_rgb = vec![0u8; w * h * 3];

        let spawn = (320.0f32, CLOUD_CENTER_Y_LOGICAL + 30.0);
        for f in 0..frames {
            let time_s = f as f32 * dt;
            let now = t0 + Duration::from_secs_f64(f as f64 / fps as f64);
            if f == 0 {
                cur.command_move(190.0, 215.0, true, spawn, scale, time_s, now);
            } else if f == 31 {
                cur.command_move(470.0, 195.0, true, spawn, scale, time_s, now);
            } else {
                cur.tick(dt, now, time_s, scale);
            }

            // Calm breathing Exact 1 cloud at top-center.
            cloud_bgra.fill(0);
            unsafe {
                render_cloud_pill_into_surface(
                    hdc,
                    &mut cloud_bgra,
                    cloud_w as i32,
                    cloud_w as i32,
                    cloud_h as i32,
                    &arch,
                    &mut text_cache,
                    &CloudPillFrameParams {
                        scale,
                        time_s,
                        mesh_phase: time_s * 1.15,
                        voice: 0.0,
                        abort_blend: 0.0,
                        master_alpha: 1.0,
                        pill_reveal: 0.0,
                        pill_text: None,
                        shake_dx: 0.0,
                    },
                );
            }

            // Real SkydiveCursor ripples + mist trail + arrow body.
            annot_bgra.fill(0);
            for rip in &cur.ripples {
                let re = now.duration_since(rip.started_at).as_secs_f32();
                draw_dual_ripple(
                    &mut annot_bgra,
                    w as i32,
                    w as i32,
                    h as i32,
                    rip.x,
                    rip.y,
                    re,
                    scale,
                    AG_CYAN_RIPPLE,
                    AG_BLUE,
                    1.0,
                );
            }
            if cur.visible && cur.alpha > 0.004 {
                cur.draw_trail(&mut annot_bgra, w as i32, w as i32, h as i32, 0.0, 0.0, scale, time_s);
                let (rx, ry) = cur.render_tip(scale, time_s);
                draw_skydive_cursor(
                    &mut annot_bgra,
                    w as i32,
                    w as i32,
                    h as i32,
                    rx,
                    ry,
                    scale,
                    cur.squish_scale(),
                    time_s,
                    cur.alpha,
                );
            }

            frame_rgb.copy_from_slice(&base_rgb);
            composite_premul_onto_rgb(
                &mut frame_rgb,
                w,
                h,
                ((w - cloud_w) / 2) as i32,
                0,
                &cloud_bgra,
                cloud_w,
                cloud_w,
                cloud_h,
                1,
            );
            composite_premul_onto_rgb(&mut frame_rgb, w, h, 0, 0, &annot_bgra, w, w, h, 1);
            stdin.write_all(&frame_rgb).expect("write frame to ffmpeg");
        }
        drop(stdin);
        unsafe {
            let _ = ReleaseDC(None, hdc);
        }
        let status = child.wait_with_output().expect("wait ffmpeg");
        assert!(
            status.status.success(),
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );
        let meta = std::fs::metadata(out_mp4).expect("mp4 metadata");
        assert!(meta.len() > 20_000, "unexpectedly small mp4: {} bytes", meta.len());
    }

    fn resolve_env_dir(raw: Option<String>, default_subdir: &str) -> std::path::PathBuf {
        match raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            Some(dir) => std::path::PathBuf::from(dir),
            None => std::env::temp_dir().join(default_subdir),
        }
    }

    fn verify_out_dir() -> std::path::PathBuf {
        let dir = resolve_env_dir(std::env::var("SKYDIVE_VERIFY_OUT").ok(), "skydive_verify");
        std::fs::create_dir_all(&dir).expect("create verify output dir");
        dir
    }

    #[test]
    fn resolve_env_dir_uses_env_or_temp_default() {
        assert_eq!(
            resolve_env_dir(Some("  C:\\Temp\\custom  ".into()), "fallback"),
            std::path::PathBuf::from(r"C:\Temp\custom")
        );
        assert_eq!(
            resolve_env_dir(Some("   ".into()), "fallback"),
            std::env::temp_dir().join("fallback")
        );
        assert_eq!(
            resolve_env_dir(None, "fallback"),
            std::env::temp_dir().join("fallback")
        );
    }

    #[test]
    #[ignore]
    fn dump_cloud_gif_frames() {
        let out_dir = resolve_env_dir(
            std::env::var("SKYDIVE_GIF_OUT").ok(),
            "skydive_cloud_frames",
        );
        if out_dir.exists() {
            let _ = std::fs::remove_dir_all(&out_dir);
        }
        std::fs::create_dir_all(&out_dir).expect("create cloud_gif_frames dir");

        let scale = 1.5f32;
        let canvas_w = 460usize;
        let canvas_h = 220usize;
        let bg = [14u8, 19, 31]; // #0E131F deep slate
        let surf_w = canvas_w;
        let surf_h = (WIN_H_LOGICAL * scale).round() as usize; // 180
        let dst_y = 22i32;

        let fps = 30usize;
        let frames = 168usize; // 5.6s exact loop
        let dt = 1.0f32 / fps as f32;

        let arch = ArchMask::build(scale);
        let mut text_cache = TextCache::new();
        let hdc = unsafe { GetDC(None) };
        assert!(!hdc.is_invalid(), "GetDC(None) failed");

        let mut cloud_bgra = vec![0u8; surf_w * surf_h * 4];
        let mut frame_rgb = vec![0u8; canvas_w * canvas_h * 3];
        let mut base_rgb = vec![0u8; canvas_w * canvas_h * 3];
        fill_rect_rgb(&mut base_rgb, canvas_w, 0, 0, canvas_w, canvas_h, bg);

        let mut mesh_phase = 0.20f32;
        let mut pill_reveal = 0.0f32;
        let mut abort_blend = 0.0f32;
        let mut min_y = surf_h;
        let mut max_y = 0usize;

        for f in 0..frames {
            let t = f as f32 * dt;

            // Choreography:
            // 0.00 - 1.00s: smooth cubic ease-in -> calm breathing cloud-only (Observing)
            // 1.00 - 2.80s: voice-reactive speech morph (syllable peaks 0.15..0.85)
            // 2.80 - 4.40s: Acting tucked frosted pill springs out, holds, then retracts
            // 4.40 - 5.60s: brief coral #FC413D Aborted puff + damped shake -> graceful fade-out
            let enter_a = ease_out_cubic((t / 0.38).clamp(0.0, 1.0));
            let exit_a = if t >= 5.10 {
                1.0 - smoothstep01((t - 5.10) / 0.46)
            } else {
                1.0
            };
            let master_alpha = (enter_a * exit_a).clamp(0.0, 1.0);

            let voice = if (1.00..2.80).contains(&t) {
                let u = t - 1.00;
                let env = smoothstep01(u / 0.22) * (1.0 - smoothstep01((t - 2.52) / 0.28));
                let syl = 0.50
                    + 0.24 * (u * TAU * 2.15).sin()
                    + 0.11 * (u * TAU * 3.85 + 0.7).sin()
                    + 0.06 * (u * TAU * 0.90 - 0.4).cos();
                syl.clamp(0.15, 0.85) * env
            } else {
                0.0
            };

            let is_acting = (2.80..4.16).contains(&t);
            if is_acting {
                pill_reveal = (pill_reveal + dt / PILL_REVEAL_IN_S).min(1.0);
            } else {
                pill_reveal = (pill_reveal - dt / PILL_REVEAL_OUT_S).max(0.0);
            }
            let pill_text = if pill_reveal > 0.005 {
                Some("Нажимаю «Отправить»")
            } else {
                None
            };

            let (target_abort, shake_dx) = if t >= 4.40 {
                (1.0f32, abort_shake_dx(t - 4.40, scale))
            } else {
                (0.0f32, 0.0f32)
            };
            if target_abort > abort_blend {
                abort_blend = (abort_blend + dt / ABORT_BLEND_IN_S).min(target_abort);
            } else {
                abort_blend = (abort_blend - dt / ABORT_BLEND_IN_S).max(target_abort);
            }

            // Match OverlayEngine::tick swirl speed formula.
            let swirl_speed = 1.0 + voice * 3.4 + if is_acting { 0.35 } else { 0.0 };
            mesh_phase += dt * swirl_speed;

            cloud_bgra.fill(0);
            unsafe {
                render_cloud_pill_into_surface(
                    hdc,
                    &mut cloud_bgra,
                    surf_w as i32,
                    surf_w as i32,
                    surf_h as i32,
                    &arch,
                    &mut text_cache,
                    &CloudPillFrameParams {
                        scale,
                        time_s: t + 0.35,
                        mesh_phase,
                        voice,
                        abort_blend,
                        master_alpha,
                        pill_reveal,
                        pill_text,
                        shake_dx,
                    },
                );
            }

            // Track vertical pixel bounds for clip verification.
            for y in 0..surf_h {
                let row = y * surf_w * 4;
                if (0..surf_w).any(|x| cloud_bgra[row + x * 4 + 3] > 2) {
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }

            frame_rgb.copy_from_slice(&base_rgb);
            composite_premul_onto_rgb(
                &mut frame_rgb,
                canvas_w,
                canvas_h,
                0,
                dst_y,
                &cloud_bgra,
                surf_w,
                surf_w,
                surf_h,
                1,
            );

            let frame_path = out_dir.join(format!("frame_{f:03}.png"));
            write_rgb_png(
                frame_path.to_str().expect("utf8 path"),
                canvas_w as u32,
                canvas_h as u32,
                &frame_rgb,
            )
            .expect("write frame png");
        }

        unsafe {
            let _ = ReleaseDC(None, hdc);
        }
        println!(
            "dumped {frames} frames ({canvas_w}x{canvas_h} @ {fps}fps, scale={scale}), surf_y=[{min_y}..{max_y}]/{surf_h}"
        );
    }

    #[test]
    #[ignore]
    fn dump_cursor_gif_frames() {
        let out_dir = resolve_env_dir(
            std::env::var("SKYDIVE_GIF_OUT").ok(),
            "skydive_cursor_frames",
        );
        if out_dir.exists() {
            let _ = std::fs::remove_dir_all(&out_dir);
        }
        std::fs::create_dir_all(&out_dir).expect("create cursor_gif_frames dir");

        let w = 520usize;
        let h = 260usize;
        let fps = 60u32;
        let frames = 120usize; // 2.0s @ 60fps
        let dt = 1.0f32 / fps as f32;
        let scale = 1.5f32;

        // Clean split dark (#0E131F) / light (#F3F6FA) showcase with subtle target buttons.
        let mut base_rgb = vec![0u8; w * h * 3];
        let dark = [14u8, 19, 31];
        let light = [243u8, 246, 250];
        fill_rect_rgb(&mut base_rgb, w, 0, 0, w / 2, h, dark);
        fill_rect_rgb(&mut base_rgb, w, w / 2, 0, w / 2, h, light);
        fill_rect_rgb(&mut base_rgb, w, w / 2 - 1, 0, 2, h, [148, 163, 184]);

        let draw_mock_btn =
            |dst: &mut [u8], cx: f32, cy: f32, bw: f32, bh: f32, fill: [u8; 3], border: [u8; 3]| {
                let r = 9.0f32;
                let hx = bw * 0.5 - r;
                let hy = bh * 0.5 - r;
                let x0 = (cx - bw * 0.5 - 3.0).floor() as i32;
                let x1 = (cx + bw * 0.5 + 3.0).ceil() as i32;
                let y0 = (cy - bh * 0.5 - 3.0).floor() as i32;
                let y1 = (cy + bh * 0.5 + 3.0).ceil() as i32;
                for py in y0.max(0)..=y1.min(h as i32 - 1) {
                    let fy = py as f32 + 0.5;
                    for px in x0.max(0)..=x1.min(w as i32 - 1) {
                        let fx = px as f32 + 0.5;
                        let d = rounded_rect_sdf(fx, fy, cx, cy, hx, hy, r);
                        let fcov = (0.5 - d).clamp(0.0, 1.0);
                        let bcov = (0.5 - (d.abs() - 0.8)).clamp(0.0, 1.0);
                        if fcov > 0.0 || bcov > 0.0 {
                            let di = (py as usize * w + px as usize) * 3;
                            let mut rr = dst[di] as f32;
                            let mut gg = dst[di + 1] as f32;
                            let mut bb = dst[di + 2] as f32;
                            if fcov > 0.0 {
                                rr = fill[0] as f32 * fcov + rr * (1.0 - fcov);
                                gg = fill[1] as f32 * fcov + gg * (1.0 - fcov);
                                bb = fill[2] as f32 * fcov + bb * (1.0 - fcov);
                            }
                            if bcov > 0.0 {
                                rr = border[0] as f32 * bcov + rr * (1.0 - bcov);
                                gg = border[1] as f32 * bcov + gg * (1.0 - bcov);
                                bb = border[2] as f32 * bcov + bb * (1.0 - bcov);
                            }
                            dst[di] = rr.round().clamp(0.0, 255.0) as u8;
                            dst[di + 1] = gg.round().clamp(0.0, 255.0) as u8;
                            dst[di + 2] = bb.round().clamp(0.0, 255.0) as u8;
                        }
                    }
                }
            };
        draw_mock_btn(&mut base_rgb, 130.0, 136.0, 212.0, 154.0, [22, 30, 46], [45, 58, 82]);
        draw_mock_btn(&mut base_rgb, 390.0, 136.0, 212.0, 154.0, [255, 255, 255], [220, 227, 236]);
        draw_mock_btn(&mut base_rgb, 130.0, 142.0, 116.0, 38.0, [34, 47, 74], [68, 98, 142]);
        draw_mock_btn(&mut base_rgb, 390.0, 128.0, 116.0, 38.0, [238, 242, 247], [194, 206, 222]);

        let t0 = Instant::now();
        let mut cur = SkydiveCursor::new(t0);
        let mut annot_bgra = vec![0u8; w * h * 4];
        let mut frame_rgb = vec![0u8; w * h * 3];
        let spawn = (260.0f32, 38.0f32);

        for f in 0..frames {
            let time_s = f as f32 * dt;
            let now = t0 + Duration::from_secs_f64(f as f64 / fps as f64);
            if f == 0 {
                cur.command_move(130.0, 142.0, true, spawn, scale, time_s, now);
            } else if f == 42 {
                cur.command_move(390.0, 128.0, true, spawn, scale, time_s, now);
            } else if f == 84 {
                cur.command_move(130.0, 142.0, false, spawn, scale, time_s, now);
            } else {
                cur.tick(dt, now, time_s, scale);
            }

            annot_bgra.fill(0);
            for rip in &cur.ripples {
                let re = now.duration_since(rip.started_at).as_secs_f32();
                draw_dual_ripple(
                    &mut annot_bgra,
                    w as i32,
                    w as i32,
                    h as i32,
                    rip.x,
                    rip.y,
                    re,
                    scale,
                    AG_CYAN_RIPPLE,
                    AG_BLUE,
                    1.0,
                );
            }
            if cur.visible && cur.alpha > 0.004 {
                cur.draw_trail(&mut annot_bgra, w as i32, w as i32, h as i32, 0.0, 0.0, scale, time_s);
                let (rx, ry) = cur.render_tip(scale, time_s);
                draw_skydive_cursor(
                    &mut annot_bgra,
                    w as i32,
                    w as i32,
                    h as i32,
                    rx,
                    ry,
                    scale,
                    cur.squish_scale(),
                    time_s,
                    cur.alpha,
                );
            }

            frame_rgb.copy_from_slice(&base_rgb);
            composite_premul_onto_rgb(&mut frame_rgb, w, h, 0, 0, &annot_bgra, w, w, h, 1);

            let frame_path = out_dir.join(format!("frame_{f:03}.png"));
            write_rgb_png(
                frame_path.to_str().expect("utf8 path"),
                w as u32,
                h as u32,
                &frame_rgb,
            )
            .expect("write cursor frame png");
        }

        println!("dumped {frames} cursor frames ({w}x{h} @ {fps}fps, scale={scale})");
    }
}
