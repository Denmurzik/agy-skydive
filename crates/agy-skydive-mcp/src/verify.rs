use crate::capture;
use crate::state::{AppState, Rect};
use std::cell::RefCell;
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};

const INNER_DIM: usize = 64;
const LOCAL_DIM: usize = 112; // 224x224 sampled at stride 2
const LOCAL_SPAN: i32 = 224;
const GRID_W: usize = 160;
const GRID_H: usize = 90;

const PIXEL_DIFF_FLOOR: u8 = 14;
const GRID_DIFF_FLOOR: u8 = 16;
const SETTLE_DELTA_FLOOR_PCT: f32 = 0.25;

#[derive(Clone, Debug)]
pub struct RoiFingerprint {
    pub win_rect: Rect,
    pub target_pt: Option<(i32, i32)>,
    pub has_inner: bool,
    pub inner_64: [u8; INNER_DIM * INNER_DIM],
    pub local_112: [u8; LOCAL_DIM * LOCAL_DIM],
    pub win_grid: [u8; GRID_W * GRID_H],
    pub has_variance: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisualDiffSummary {
    pub inner_pct: f32,
    pub local_pct: f32,
    pub win_pct: f32,
    pub diff_bbox: Option<Rect>,
    pub outside_changed_cells: usize,
    pub bbox_density: f32,
    pub caret_only: bool,
}

#[derive(Clone, Debug)]
pub struct PreActionProbe {
    pub win_rect: Rect,
    pub click_pt: Option<(i32, i32)>,
    pub fg_hwnd: isize,
    pub popup_count: usize,
    pub audio_peak: f32,
    pub fingerprint: Option<Box<RoiFingerprint>>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct StepVerification {
    pub status: &'static str,
    pub local_delta_pct: f32,
    pub win_delta_pct: f32,
    pub diff_bbox: Option<Rect>,
    pub audio_changed: bool,
    pub detail: String,
}

#[inline]
pub(crate) fn bgra_luma(b: u8, g: u8, r: u8) -> u8 {
    (((r as u16) + ((g as u16) << 1) + (b as u16)) >> 2) as u8
}

fn extract_win_grid(bgra: &[u8], w: i32, h: i32) -> Option<([u8; GRID_W * GRID_H], bool)> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let wu = w as usize;
    let hu = h as usize;
    let expected = wu.checked_mul(hu)?.checked_mul(4)?;
    if bgra.len() < expected {
        return None;
    }
    let stride = wu * 4;
    let mut x_offs = [0usize; GRID_W];
    for (gx, slot) in x_offs.iter_mut().enumerate() {
        let sx = (((gx as u64) * 2 + 1) * (wu as u64) / ((GRID_W as u64) * 2)).min(wu as u64 - 1);
        *slot = (sx as usize) * 4;
    }

    let mut grid = [0u8; GRID_W * GRID_H];
    let mut min_y = u8::MAX;
    let mut max_y = u8::MIN;
    for gy in 0..GRID_H {
        let sy = (((gy as u64) * 2 + 1) * (hu as u64) / ((GRID_H as u64) * 2)).min(hu as u64 - 1);
        let row_off = (sy as usize) * stride;
        let out_row = gy * GRID_W;
        for (gx, &x_off) in x_offs.iter().enumerate() {
            let off = row_off + x_off;
            let y = bgra_luma(bgra[off], bgra[off + 1], bgra[off + 2]);
            grid[out_row + gx] = y;
            if y < min_y {
                min_y = y;
            }
            if y > max_y {
                max_y = y;
            }
        }
    }
    Some((grid, max_y > min_y))
}

pub(crate) fn extract_fingerprint(
    bgra: &[u8],
    cap_rect: &Rect,
    target_pt: Option<(i32, i32)>,
) -> Option<RoiFingerprint> {
    let (win_grid, has_variance) = extract_win_grid(bgra, cap_rect.w, cap_rect.h)?;
    let wu = cap_rect.w as usize;
    let stride = wu * 4;
    let x_end = cap_rect.x.saturating_add(cap_rect.w);
    let y_end = cap_rect.y.saturating_add(cap_rect.h);

    let mut inner_64 = [0u8; INNER_DIM * INNER_DIM];
    let mut local_112 = [0u8; LOCAL_DIM * LOCAL_DIM];
    let mut has_inner = false;

    if let Some((tx, ty)) = target_pt {
        let ix0 = tx - (INNER_DIM as i32) / 2;
        let iy0 = ty - (INNER_DIM as i32) / 2;
        for dy in 0..INNER_DIM {
            let sy = iy0 + dy as i32;
            if sy < cap_rect.y || sy >= y_end {
                continue;
            }
            let row_off = ((sy - cap_rect.y) as usize) * stride;
            let out_row = dy * INNER_DIM;
            for dx in 0..INNER_DIM {
                let sx = ix0 + dx as i32;
                if sx < cap_rect.x || sx >= x_end {
                    continue;
                }
                let off = row_off + ((sx - cap_rect.x) as usize) * 4;
                inner_64[out_row + dx] = bgra_luma(bgra[off], bgra[off + 1], bgra[off + 2]);
                has_inner = true;
            }
        }

        let lx0 = tx - LOCAL_SPAN / 2;
        let ly0 = ty - LOCAL_SPAN / 2;
        for gy in 0..LOCAL_DIM {
            let sy = ly0 + (gy as i32) * 2;
            if sy < cap_rect.y || sy >= y_end {
                continue;
            }
            let row_off = ((sy - cap_rect.y) as usize) * stride;
            let out_row = gy * LOCAL_DIM;
            for gx in 0..LOCAL_DIM {
                let sx = lx0 + (gx as i32) * 2;
                if sx < cap_rect.x || sx >= x_end {
                    continue;
                }
                let off = row_off + ((sx - cap_rect.x) as usize) * 4;
                local_112[out_row + gx] = bgra_luma(bgra[off], bgra[off + 1], bgra[off + 2]);
            }
        }
    }

    Some(RoiFingerprint {
        win_rect: cap_rect.clone(),
        target_pt,
        has_inner,
        inner_64,
        local_112,
        win_grid,
        has_variance,
    })
}

fn capture_fingerprint(win_rect: &Rect, fg_hwnd: isize, target_pt: Option<(i32, i32)>) -> Option<Box<RoiFingerprint>> {
    if win_rect.w <= 0 || win_rect.h <= 0 {
        return None;
    }
    let m = capture::get_screen_metrics();
    let cap_rect = capture::clamp_capture_region(win_rect, m.virt_x, m.virt_y, m.virt_w, m.virt_h).ok()?;
    let fp = capture::with_bitblt_bgra(&cap_rect, |bgra| {
        extract_fingerprint(bgra, &cap_rect, target_pt)
            .ok_or_else(|| "Failed to extract ROI fingerprint".to_string())
    })
    .ok()?;

    if !fp.has_variance && fg_hwnd != 0 {
        if let Ok(pw_buf) = capture::try_print_window_bgra(fg_hwnd, &cap_rect) {
            if let Some(pw_fp) = extract_fingerprint(&pw_buf, &cap_rect, target_pt) {
                if pw_fp.has_variance {
                    return Some(Box::new(pw_fp));
                }
            }
        }
    }
    Some(Box::new(fp))
}

#[inline]
pub(crate) fn grid_delta_pct(a: &[u8; GRID_W * GRID_H], b: &[u8; GRID_W * GRID_H]) -> f32 {
    let mut changed = 0usize;
    for i in 0..(GRID_W * GRID_H) {
        if a[i].abs_diff(b[i]) >= GRID_DIFF_FLOOR {
            changed += 1;
        }
    }
    (changed as f32) * 100.0 / ((GRID_W * GRID_H) as f32)
}

#[inline]
fn point_in_rect(x: i32, y: i32, r: &Rect) -> bool {
    x >= r.x && x < r.x.saturating_add(r.w) && y >= r.y && y < r.y.saturating_add(r.h)
}

#[inline]
fn intersect_rects(a: &Rect, b: &Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.x.saturating_add(a.w).min(b.x.saturating_add(b.w));
    let y1 = a.y.saturating_add(a.h).min(b.y.saturating_add(b.h));
    Rect {
        x: x0,
        y: y0,
        w: (x1 - x0).max(0),
        h: (y1 - y0).max(0),
    }
}

pub(crate) fn diff_fingerprints(before: &RoiFingerprint, after: &RoiFingerprint) -> VisualDiffSummary {
    let common = intersect_rects(&before.win_rect, &after.win_rect);

    let mut inner_pct = 0.0f32;
    let mut caret_only = false;
    let mut local_pct = 0.0f32;

    if before.has_inner && after.has_inner && before.target_pt == after.target_pt {
        if let Some((tx, ty)) = before.target_pt {
            let ix0 = tx - (INNER_DIM as i32) / 2;
            let iy0 = ty - (INNER_DIM as i32) / 2;
            let mut valid = 0usize;
            let mut changed = 0usize;
            let mut min_dx = INNER_DIM;
            let mut max_dx = 0usize;
            let mut min_dy = INNER_DIM;
            let mut max_dy = 0usize;
            for dy in 0..INNER_DIM {
                let sy = iy0 + dy as i32;
                if sy < common.y || sy >= common.y.saturating_add(common.h) {
                    continue;
                }
                let row = dy * INNER_DIM;
                for dx in 0..INNER_DIM {
                    let sx = ix0 + dx as i32;
                    if sx < common.x || sx >= common.x.saturating_add(common.w) {
                        continue;
                    }
                    valid += 1;
                    let idx = row + dx;
                    if before.inner_64[idx].abs_diff(after.inner_64[idx]) >= PIXEL_DIFF_FLOOR {
                        changed += 1;
                        if dx < min_dx {
                            min_dx = dx;
                        }
                        if dx > max_dx {
                            max_dx = dx;
                        }
                        if dy < min_dy {
                            min_dy = dy;
                        }
                        if dy > max_dy {
                            max_dy = dy;
                        }
                    }
                }
            }
            if valid > 0 {
                inner_pct = (changed as f32) * 100.0 / (valid as f32);
            }
            if (8..=44).contains(&changed) && (max_dx - min_dx + 1) <= 4 && (max_dy - min_dy + 1) >= 8 {
                caret_only = true;
            }

            let lx0 = tx - LOCAL_SPAN / 2;
            let ly0 = ty - LOCAL_SPAN / 2;
            let mut l_valid = 0usize;
            let mut l_changed = 0usize;
            for gy in 0..LOCAL_DIM {
                let sy = ly0 + (gy as i32) * 2;
                if sy < common.y || sy >= common.y.saturating_add(common.h) {
                    continue;
                }
                let row = gy * LOCAL_DIM;
                for gx in 0..LOCAL_DIM {
                    let sx = lx0 + (gx as i32) * 2;
                    if sx < common.x || sx >= common.x.saturating_add(common.w) {
                        continue;
                    }
                    l_valid += 1;
                    let idx = row + gx;
                    if before.local_112[idx].abs_diff(after.local_112[idx]) >= PIXEL_DIFF_FLOOR {
                        l_changed += 1;
                    }
                }
            }
            if l_valid > 0 {
                local_pct = (l_changed as f32) * 100.0 / (l_valid as f32);
            }
        }
    }

    let inner_exclude = before.target_pt.map(|(tx, ty)| Rect {
        x: tx - (INNER_DIM as i32) / 2,
        y: ty - (INNER_DIM as i32) / 2,
        w: INNER_DIM as i32,
        h: INNER_DIM as i32,
    });

    let mut total_changed = 0usize;
    let mut outside_changed = 0usize;
    let mut min_gx = GRID_W;
    let mut max_gx = 0usize;
    let mut min_gy = GRID_H;
    let mut max_gy = 0usize;

    for gy in 0..GRID_H {
        let row = gy * GRID_W;
        let cy = after.win_rect.y + ((gy as i32 * 2 + 1) * after.win_rect.h) / (GRID_H as i32 * 2);
        for gx in 0..GRID_W {
            let idx = row + gx;
            if before.win_grid[idx].abs_diff(after.win_grid[idx]) < GRID_DIFF_FLOOR {
                continue;
            }
            total_changed += 1;
            let cx = after.win_rect.x + ((gx as i32 * 2 + 1) * after.win_rect.w) / (GRID_W as i32 * 2);
            let inside_inner = inner_exclude
                .as_ref()
                .map(|r| point_in_rect(cx, cy, r))
                .unwrap_or(false);
            if !inside_inner {
                outside_changed += 1;
                if gx < min_gx {
                    min_gx = gx;
                }
                if gx > max_gx {
                    max_gx = gx;
                }
                if gy < min_gy {
                    min_gy = gy;
                }
                if gy > max_gy {
                    max_gy = gy;
                }
            }
        }
    }

    let win_pct = (total_changed as f32) * 100.0 / ((GRID_W * GRID_H) as f32);
    let (diff_bbox, bbox_density) = if outside_changed >= 4 && after.win_rect.w > 0 && after.win_rect.h > 0 {
        let bx0 = after.win_rect.x + (min_gx as i32 * after.win_rect.w) / (GRID_W as i32);
        let by0 = after.win_rect.y + (min_gy as i32 * after.win_rect.h) / (GRID_H as i32);
        let bx1 = after.win_rect.x + (((max_gx + 1) as i32 * after.win_rect.w) / (GRID_W as i32)).min(after.win_rect.w);
        let by1 = after.win_rect.y + (((max_gy + 1) as i32 * after.win_rect.h) / (GRID_H as i32)).min(after.win_rect.h);
        let bb_cells = (max_gx - min_gx + 1) * (max_gy - min_gy + 1);
        let density = (outside_changed as f32) / (bb_cells.max(1) as f32);
        (
            Some(Rect {
                x: bx0,
                y: by0,
                w: (bx1 - bx0).max(1),
                h: (by1 - by0).max(1),
            }),
            density,
        )
    } else {
        (None, 0.0)
    };

    VisualDiffSummary {
        inner_pct,
        local_pct,
        win_pct,
        diff_bbox,
        outside_changed_cells: outside_changed,
        bbox_density,
        caret_only,
    }
}

#[inline]
pub(crate) fn is_audio_changed(before: f32, after: f32) -> bool {
    if !before.is_finite() || !after.is_finite() {
        return false;
    }
    let b = before.clamp(0.0, 1.0);
    let a = after.clamp(0.0, 1.0);
    let b_on = b > 0.015;
    let a_on = a > 0.015;
    b_on != a_on && (a - b).abs() >= 0.02
}

pub(crate) fn classify_step_outcome(
    before: &PreActionProbe,
    fg_hwnd: isize,
    win_rect: &Rect,
    popup_count: usize,
    audio_peak: f32,
    readback_changed: bool,
    diff: Option<&VisualDiffSummary>,
) -> StepVerification {
    let audio_changed = is_audio_changed(before.audio_peak, audio_peak);
    let (local_delta_pct, win_delta_pct, diff_bbox) = match diff {
        Some(d) => (d.inner_pct.max(d.local_pct), d.win_pct, d.diff_bbox.clone()),
        None => (0.0, 0.0, None),
    };

    let win_moved_or_resized = (before.win_rect.w - win_rect.w).abs() > 8
        || (before.win_rect.h - win_rect.h).abs() > 8
        || (before.win_rect.x - win_rect.x).abs() > 16
        || (before.win_rect.y - win_rect.y).abs() > 16;

    let mut parts: Vec<String> = Vec::with_capacity(4);
    if readback_changed {
        parts.push("readback".to_string());
    }
    if audio_changed {
        let state_tag = if audio_peak > before.audio_peak { "playing" } else { "paused" };
        parts.push(format!("audio:{:.2}->{:.2}({})", before.audio_peak, audio_peak, state_tag));
    }
    if let Some(d) = diff {
        if d.caret_only {
            parts.push(format!("inner={:.1}%(caret_only)", d.inner_pct));
        } else if d.inner_pct > 0.0 || d.local_pct > 0.0 {
            parts.push(format!("inner={:.1}% local={:.1}%", d.inner_pct, d.local_pct));
        }
        parts.push(format!("win={:.1}%", d.win_pct));
        if let Some(ref bb) = d.diff_bbox {
            parts.push(format!("diff=[{},{} {}x{}]", bb.x, bb.y, bb.w, bb.h));
        }
    } else {
        parts.push("capture_unavailable".to_string());
    }

    let status = if popup_count > before.popup_count {
        parts.insert(0, format!("popups:{}->{}", before.popup_count, popup_count));
        "popup_opened"
    } else if fg_hwnd != before.fg_hwnd || win_moved_or_resized {
        if fg_hwnd != before.fg_hwnd {
            parts.insert(0, format!("fg:{:#x}->{:#x}", before.fg_hwnd, fg_hwnd));
        } else {
            parts.insert(0, "win_geom_changed".to_string());
        }
        "window_changed"
    } else if readback_changed
        || audio_changed
        || diff
            .map(|d| {
                (!d.caret_only && (d.inner_pct >= 2.5 || d.local_pct >= 1.2)) || d.win_pct >= 0.4
            })
            .unwrap_or(false)
    {
        "confirmed"
    } else {
        "no_effect"
    };

    StepVerification {
        status,
        local_delta_pct,
        win_delta_pct,
        diff_bbox,
        audio_changed,
        detail: parts.join(" "),
    }
}

impl PreActionProbe {
    pub fn capture_before(
        click_pt: Option<(i32, i32)>,
        win_rect: &Rect,
        fg_hwnd: isize,
        popup_count: usize,
        audio_peak: f32,
    ) -> PreActionProbe {
        let fingerprint = capture_fingerprint(win_rect, fg_hwnd, click_pt);
        PreActionProbe {
            win_rect: win_rect.clone(),
            click_pt,
            fg_hwnd,
            popup_count,
            audio_peak,
            fingerprint,
        }
    }
}

pub fn verify_after(
    before: &PreActionProbe,
    fg_hwnd: isize,
    win_rect: &Rect,
    popup_count: usize,
    audio_peak: f32,
    readback_changed: bool,
) -> StepVerification {
    let diff = match before.fingerprint.as_deref() {
        Some(pre_fp) => capture_fingerprint(win_rect, fg_hwnd, before.click_pt)
            .map(|post_fp| diff_fingerprints(pre_fp, &post_fp)),
        None => None,
    };
    classify_step_outcome(
        before,
        fg_hwnd,
        win_rect,
        popup_count,
        audio_peak,
        readback_changed,
        diff.as_ref(),
    )
}

fn sample_win_grid(cap_rect: &Rect) -> Option<[u8; GRID_W * GRID_H]> {
    capture::with_bitblt_bgra(cap_rect, |bgra| {
        extract_win_grid(bgra, cap_rect.w, cap_rect.h)
            .map(|(g, _)| g)
            .ok_or_else(|| "Grid extraction failed".to_string())
    })
    .ok()
}

#[inline]
pub(crate) fn is_settle_tick_quiet(epoch_dirty: bool, delta_pct: f32) -> bool {
    !epoch_dirty && delta_pct < SETTLE_DELTA_FLOOR_PCT
}

/// Polls the 160x90 window luma grid at ~60Hz (16ms) combined with `state.dirty_epoch`
/// until 2 consecutive quiet frames (`delta < 0.25%`) and `quiet_ms` have elapsed,
/// or until `timeout_ms` / `state.is_aborted()`. Returns elapsed milliseconds.
pub fn wait_visual_settle(
    win_rect: &Rect,
    state: &AppState,
    quiet_ms: u64,
    timeout_ms: u64,
) -> u128 {
    let t0 = Instant::now();
    if timeout_ms == 0 || state.is_aborted() || win_rect.w <= 0 || win_rect.h <= 0 {
        return 0;
    }
    let m = capture::get_screen_metrics();
    let Ok(cap_rect) = capture::clamp_capture_region(win_rect, m.virt_x, m.virt_y, m.virt_w, m.virt_h) else {
        return 0;
    };

    let timeout = Duration::from_millis(timeout_ms);
    let quiet_dur = Duration::from_millis(quiet_ms);
    let tick = Duration::from_millis(16);

    let mut prev_epoch = state.current_dirty_epoch();
    let mut prev_grid = sample_win_grid(&cap_rect);
    let mut quiet_frames = 0u32;
    let mut last_change = t0;

    loop {
        if state.is_aborted() {
            break;
        }
        let elapsed = t0.elapsed();
        if elapsed >= timeout {
            break;
        }
        crate::input::precise_sleep_ms(tick.min(timeout.saturating_sub(elapsed)).as_millis().max(1) as u64);
        if state.is_aborted() {
            break;
        }

        let cur_epoch = state.current_dirty_epoch();
        let cur_grid = sample_win_grid(&cap_rect);
        let epoch_dirty = cur_epoch != prev_epoch;
        let delta_pct = match (&prev_grid, &cur_grid) {
            (Some(a), Some(b)) => grid_delta_pct(a, b),
            _ => 0.0,
        };

        if is_settle_tick_quiet(epoch_dirty, delta_pct) {
            quiet_frames += 1;
            if quiet_frames >= 2 && last_change.elapsed() >= quiet_dur {
                break;
            }
        } else {
            quiet_frames = 0;
            last_change = Instant::now();
        }

        prev_epoch = cur_epoch;
        prev_grid = cur_grid;
    }

    t0.elapsed().as_millis()
}

struct AudioMeterSlot {
    meter: Option<IAudioMeterInformation>,
    did_init_com: bool,
}

impl Drop for AudioMeterSlot {
    fn drop(&mut self) {
        self.meter = None;
        if self.did_init_com {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

thread_local! {
    static SYS_AUDIO_METER: RefCell<AudioMeterSlot> = RefCell::new(AudioMeterSlot {
        meter: None,
        did_init_com: false,
    });
}

fn acquire_default_render_meter() -> Option<IAudioMeterInformation> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eMultimedia)
            .ok()?;
        device.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None).ok()
    }
}

/// Queries the default multimedia render endpoint peak (`0.0..=1.0`, ~0.02ms cached).
/// Returns `0.0` gracefully if COM apartment is incompatible or no audio device exists.
pub fn query_system_audio_peak() -> f32 {
    SYS_AUDIO_METER.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return 0.0;
        };
        if !slot.did_init_com && slot.meter.is_none() {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            slot.did_init_com = hr.is_ok();
        }
        if slot.meter.is_none() {
            slot.meter = acquire_default_render_meter();
        }
        if let Some(ref meter) = slot.meter {
            if let Ok(peak) = unsafe { meter.GetPeakValue() } {
                return if peak.is_finite() { peak.clamp(0.0, 1.0) } else { 0.0 };
            }
            // Retry once after endpoint switch/invalidation.
            slot.meter = acquire_default_render_meter();
            if let Some(ref meter2) = slot.meter {
                if let Ok(peak) = unsafe { meter2.GetPeakValue() } {
                    return if peak.is_finite() { peak.clamp(0.0, 1.0) } else { 0.0 };
                }
            }
        }
        0.0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_bgra(w: i32, h: i32, b: u8, g: u8, r: u8) -> Vec<u8> {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for px in buf.chunks_exact_mut(4) {
            px[0] = b;
            px[1] = g;
            px[2] = r;
            px[3] = 255;
        }
        buf
    }

    fn fill_bgra_rect(buf: &mut [u8], buf_w: i32, x0: i32, y0: i32, rw: i32, rh: i32, val: u8) {
        for y in y0..(y0 + rh) {
            for x in x0..(x0 + rw) {
                let off = ((y * buf_w + x) * 4) as usize;
                buf[off] = val;
                buf[off + 1] = val;
                buf[off + 2] = val;
                buf[off + 3] = 255;
            }
        }
    }

    #[test]
    fn small_icon_toggle_confirms_via_inner_patch() {
        let win = Rect { x: 0, y: 0, w: 640, h: 360 };
        let pre_buf = make_solid_bgra(640, 360, 20, 20, 20);
        let mut post_buf = pre_buf.clone();
        // 14x14 glyph toggle at click center (100, 100) -> 196/4096 = 4.78%
        fill_bgra_rect(&mut post_buf, 640, 93, 93, 14, 14, 220);

        let pre = extract_fingerprint(&pre_buf, &win, Some((100, 100))).unwrap();
        let post = extract_fingerprint(&post_buf, &win, Some((100, 100))).unwrap();
        let diff = diff_fingerprints(&pre, &post);
        assert!(diff.inner_pct >= 4.5 && diff.inner_pct <= 5.0);
        assert!(!diff.caret_only);

        let probe = PreActionProbe {
            win_rect: win.clone(),
            click_pt: Some((100, 100)),
            fg_hwnd: 42,
            popup_count: 0,
            audio_peak: 0.0,
            fingerprint: Some(Box::new(pre)),
        };
        let v = classify_step_outcome(&probe, 42, &win, 0, 0.0, false, Some(&diff));
        assert_eq!(v.status, "confirmed");
        assert!(v.local_delta_pct >= 4.5);
    }

    #[test]
    fn blinking_caret_sliver_is_no_effect() {
        let win = Rect { x: 0, y: 0, w: 400, h: 300 };
        let pre_buf = make_solid_bgra(400, 300, 255, 255, 255);
        let mut post_buf = pre_buf.clone();
        // 2x16 vertical caret = 32 px
        fill_bgra_rect(&mut post_buf, 400, 100, 92, 2, 16, 0);

        let pre = extract_fingerprint(&pre_buf, &win, Some((100, 100))).unwrap();
        let post = extract_fingerprint(&post_buf, &win, Some((100, 100))).unwrap();
        let diff = diff_fingerprints(&pre, &post);
        assert!(diff.caret_only);

        let probe = PreActionProbe {
            win_rect: win.clone(),
            click_pt: Some((100, 100)),
            fg_hwnd: 1,
            popup_count: 0,
            audio_peak: 0.0,
            fingerprint: Some(Box::new(pre)),
        };
        let v = classify_step_outcome(&probe, 1, &win, 0, 0.0, false, Some(&diff));
        assert_eq!(v.status, "no_effect");
        assert!(v.detail.contains("caret_only"));
    }

    #[test]
    fn sprouted_dropdown_sets_diff_bbox_and_popup_opened() {
        let win = Rect { x: 100, y: 100, w: 800, h: 600 };
        let pre_buf = make_solid_bgra(800, 600, 30, 30, 30);
        let mut post_buf = pre_buf.clone();
        // Menu appears right below click (259, 140) -> local coords (152..362, 60..320)
        fill_bgra_rect(&mut post_buf, 800, 152, 60, 210, 260, 200);

        let pre = extract_fingerprint(&pre_buf, &win, Some((259, 140))).unwrap();
        let post = extract_fingerprint(&post_buf, &win, Some((259, 140))).unwrap();
        let diff = diff_fingerprints(&pre, &post);
        let bb = diff.diff_bbox.clone().expect("diff_bbox expected");
        assert!(bb.x >= 240 && bb.x <= 270);
        assert!(bb.w >= 190 && bb.h >= 240);

        let probe = PreActionProbe {
            win_rect: win.clone(),
            click_pt: Some((259, 140)),
            fg_hwnd: 7,
            popup_count: 0,
            audio_peak: 0.0,
            fingerprint: Some(Box::new(pre)),
        };
        let v = classify_step_outcome(&probe, 7, &win, 0, 0.0, false, Some(&diff));
        assert_eq!(v.status, "confirmed");
        assert!(v.diff_bbox.is_some());
    }

    #[test]
    fn popup_hwnd_and_fg_change_and_audio_priority() {
        let win = Rect { x: 0, y: 0, w: 800, h: 600 };
        let probe = PreActionProbe {
            win_rect: win.clone(),
            click_pt: Some((50, 50)),
            fg_hwnd: 10,
            popup_count: 0,
            audio_peak: 0.0,
            fingerprint: None,
        };
        assert_eq!(
            classify_step_outcome(&probe, 10, &win, 1, 0.0, false, None).status,
            "popup_opened"
        );
        assert_eq!(
            classify_step_outcome(&probe, 20, &win, 0, 0.0, false, None).status,
            "window_changed"
        );
        let audio_v = classify_step_outcome(&probe, 10, &win, 0, 0.42, false, None);
        assert_eq!(audio_v.status, "confirmed");
        assert!(audio_v.audio_changed);
        assert!(!is_audio_changed(0.40, 0.22)); // jitter while already playing
        assert!(is_audio_changed(0.42, 0.0)); // paused transition
    }

    #[test]
    fn dither_noise_below_floor_is_no_effect() {
        let win = Rect { x: 0, y: 0, w: 320, h: 180 };
        let pre_buf = make_solid_bgra(320, 180, 100, 100, 100);
        let mut post_buf = pre_buf.clone();
        fill_bgra_rect(&mut post_buf, 320, 0, 0, 320, 180, 108); // |dY| = 8 < 14
        let pre = extract_fingerprint(&pre_buf, &win, Some((160, 90))).unwrap();
        let post = extract_fingerprint(&post_buf, &win, Some((160, 90))).unwrap();
        let diff = diff_fingerprints(&pre, &post);
        assert_eq!(diff.inner_pct, 0.0);
        assert_eq!(diff.local_pct, 0.0);
        assert_eq!(diff.win_pct, 0.0);
        assert!(diff.diff_bbox.is_none());
    }

    #[test]
    fn settle_tick_requires_clean_epoch_and_low_delta() {
        assert!(is_settle_tick_quiet(false, 0.0));
        assert!(is_settle_tick_quiet(false, 0.24));
        assert!(!is_settle_tick_quiet(false, 0.25));
        assert!(!is_settle_tick_quiet(true, 0.0));
    }

    #[test]
    fn roi_verify_1080p_timing_bench() {
        let win = Rect { x: 0, y: 0, w: 1920, h: 1080 };
        let pre_buf = make_solid_bgra(1920, 1080, 32, 32, 32);
        let mut post_buf = pre_buf.clone();
        fill_bgra_rect(&mut post_buf, 1920, 950, 530, 20, 20, 230);

        let t0 = Instant::now();
        let pre = extract_fingerprint(&pre_buf, &win, Some((960, 540))).unwrap();
        let post = extract_fingerprint(&post_buf, &win, Some((960, 540))).unwrap();
        let diff = diff_fingerprints(&pre, &post);
        let probe = PreActionProbe {
            win_rect: win.clone(),
            click_pt: Some((960, 540)),
            fg_hwnd: 1,
            popup_count: 0,
            audio_peak: 0.0,
            fingerprint: Some(Box::new(pre)),
        };
        let v = classify_step_outcome(&probe, 1, &win, 0, 0.0, false, Some(&diff));
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!("ROI_VERIFY_1080P_X2: {ms:.3}ms status={} detail={}", v.status, v.detail);
        assert_eq!(v.status, "confirmed");
    }
}
