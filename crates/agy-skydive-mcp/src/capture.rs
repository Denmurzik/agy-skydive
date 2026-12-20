use crate::state::{Rect, UiElement};
use base64::Engine;
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use std::cell::RefCell;
use std::ffi::c_void;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC,
    GetMonitorInfoW, MonitorFromWindow, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, GetWindowRect, IsWindow, PW_RENDERFULLCONTENT, SM_CXSCREEN,
    SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

pub fn live_jpeg_path() -> PathBuf {
    resolve_live_jpeg_path(std::env::var("USERPROFILE").ok().as_deref())
}

fn resolve_live_jpeg_path(user_profile: Option<&str>) -> PathBuf {
    if let Some(profile) = user_profile.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(profile)
            .join(".gemini")
            .join("antigravity-cli")
            .join("skydive_live.jpg");
    }
    std::env::temp_dir().join("skydive_live.jpg")
}
static LIVE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub struct ScreenMetrics {
    pub primary_w: i32,
    pub primary_h: i32,
    pub virt_x: i32,
    pub virt_y: i32,
    pub virt_w: i32,
    pub virt_h: i32,
    pub cursor_x: i32,
    pub cursor_y: i32,
}

pub fn get_screen_metrics() -> ScreenMetrics {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        ScreenMetrics {
            primary_w: GetSystemMetrics(SM_CXSCREEN).max(1),
            primary_h: GetSystemMetrics(SM_CYSCREEN).max(1),
            virt_x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            virt_y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            virt_w: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            virt_h: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            cursor_x: pt.x,
            cursor_y: pt.y,
        }
    }
}

pub struct CapturedJpeg {
    pub base64_jpeg: String,
    pub orig_rect: Rect,
    pub out_w: u16,
    pub out_h: u16,
    pub bytes: usize,
    pub elapsed_ms: u128,
}

pub fn get_monitor_rect_for_hwnd(hwnd_val: isize) -> Option<Rect> {
    if hwnd_val == 0 {
        return None;
    }
    unsafe {
        let hwnd = HWND(hwnd_val as *mut c_void);
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if hmon.0.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            let r = info.rcMonitor;
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            if w > 0 && h > 0 {
                return Some(Rect {
                    x: r.left,
                    y: r.top,
                    w,
                    h,
                });
            }
        }
        None
    }
}

pub const MAX_CAPTURE_DIM: i32 = 16384;

pub(crate) fn clamp_capture_region(
    req: &Rect,
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
) -> Result<Rect, String> {
    if req.w <= 0 || req.h <= 0 {
        return Err("Invalid capture region dimensions".into());
    }
    let rx2 = req.x.saturating_add(req.w);
    let ry2 = req.y.saturating_add(req.h);
    let vx2 = vx.saturating_add(vw.max(1));
    let vy2 = vy.saturating_add(vh.max(1));

    let x0 = req.x.max(vx);
    let y0 = req.y.max(vy);
    let x1 = rx2.min(vx2);
    let y1 = ry2.min(vy2);
    let w = (x1 - x0).min(MAX_CAPTURE_DIM);
    let h = (y1 - y0).min(MAX_CAPTURE_DIM);
    if w <= 0 || h <= 0 {
        return Err("Capture region is outside the virtual desktop".into());
    }
    Ok(Rect { x: x0, y: y0, w, h })
}

struct ReusableDib {
    hdc_mem: HDC,
    hbm: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl ReusableDib {
    fn new() -> Self {
        Self {
            hdc_mem: HDC::default(),
            hbm: HBITMAP::default(),
            old: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            w: 0,
            h: 0,
        }
    }

    unsafe fn release_bitmap(&mut self) {
        if !self.hdc_mem.is_invalid() && !self.old.is_invalid() {
            SelectObject(self.hdc_mem, self.old);
            self.old = HGDIOBJ::default();
        }
        if !self.hbm.is_invalid() {
            let _ = DeleteObject(self.hbm);
            self.hbm = HBITMAP::default();
        }
        self.bits = std::ptr::null_mut();
        self.w = 0;
        self.h = 0;
    }

    unsafe fn ensure(&mut self, hdc_screen: HDC, w: i32, h: i32) -> Result<(HDC, *const u8), String> {
        if self.hdc_mem.is_invalid() {
            self.hdc_mem = CreateCompatibleDC(hdc_screen);
            if self.hdc_mem.is_invalid() {
                return Err("CreateCompatibleDC failed".into());
            }
        }
        if self.w != w || self.h != h || self.hbm.is_invalid() || self.bits.is_null() {
            self.release_bitmap();
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits_ptr: *mut c_void = std::ptr::null_mut();
            let hbm = match CreateDIBSection(self.hdc_mem, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) {
                Ok(b) if !b.is_invalid() && !bits_ptr.is_null() => b,
                _ => return Err("CreateDIBSection failed".into()),
            };
            self.old = SelectObject(self.hdc_mem, hbm);
            self.hbm = hbm;
            self.bits = bits_ptr as *mut u8;
            self.w = w;
            self.h = h;
        }
        Ok((self.hdc_mem, self.bits as *const u8))
    }
}

impl Drop for ReusableDib {
    fn drop(&mut self) {
        unsafe {
            self.release_bitmap();
            if !self.hdc_mem.is_invalid() {
                let _ = DeleteDC(self.hdc_mem);
                self.hdc_mem = HDC::default();
            }
        }
    }
}

thread_local! {
    static THREAD_DIB: RefCell<ReusableDib> = RefCell::new(ReusableDib::new());
}

pub(crate) fn with_bitblt_bgra<R>(
    rect: &Rect,
    f: impl FnOnce(&[u8]) -> Result<R, String>,
) -> Result<R, String> {
    if rect.w <= 0 || rect.h <= 0 {
        return Err("Invalid capture region dimensions".into());
    }
    let total = (rect.w as usize)
        .checked_mul(rect.h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "Capture buffer size overflow".to_string())?;

    THREAD_DIB.with(|cell| {
        let mut dib = cell.borrow_mut();
        unsafe {
            let hdc_screen = GetDC(None);
            if hdc_screen.is_invalid() {
                return Err("GetDC(screen) failed".into());
            }
            let res = (|| {
                let (hdc_mem, bits_ptr) = dib.ensure(hdc_screen, rect.w, rect.h)?;
                let blt_ok = BitBlt(hdc_mem, 0, 0, rect.w, rect.h, hdc_screen, rect.x, rect.y, SRCCOPY);
                if blt_ok.is_err() {
                    return Err("BitBlt failed".into());
                }
                let _ = GdiFlush();
                let slice = std::slice::from_raw_parts(bits_ptr, total);
                f(slice)
            })();
            let _ = ReleaseDC(None, hdc_screen);
            res
        }
    })
}

/// Checks whether a top-down BGRA buffer contains non-uniform BGR pixels
/// using a fast uniform grid (up to 64x64 samples, ignoring alpha).
#[allow(dead_code)]
pub(crate) fn has_rgb_variance(bgra: &[u8], w: i32, h: i32) -> bool {
    if w <= 0 || h <= 0 {
        return false;
    }
    let wu = w as usize;
    let hu = h as usize;
    let Some(expected) = wu.checked_mul(hu).and_then(|n| n.checked_mul(4)) else {
        return false;
    };
    if bgra.len() < expected || expected < 4 {
        return false;
    }
    let first = (bgra[0], bgra[1], bgra[2]);
    let nx = wu.min(64);
    let ny = hu.min(64);
    for gy in 0..ny {
        let sy = (gy * hu) / ny;
        let row_off = sy * wu * 4;
        for gx in 0..nx {
            let sx = (gx * wu) / nx;
            let off = row_off + sx * 4;
            if (bgra[off], bgra[off + 1], bgra[off + 2]) != first {
                return true;
            }
        }
    }
    false
}

/// Captures a clamped virtual-screen region as a top-down BGRA byte buffer.
pub fn capture_region_bgra(rect: &Rect) -> Result<Vec<u8>, String> {
    let m = get_screen_metrics();
    let cap_rect = clamp_capture_region(rect, m.virt_x, m.virt_y, m.virt_w, m.virt_h)?;
    with_bitblt_bgra(&cap_rect, |bgra| Ok(bgra.to_vec()))
}

/// Renders a window via `PrintWindow(PW_RENDERFULLCONTENT)` and returns the
/// top-down BGRA buffer cropped to `cap_rect` (zero-filled outside window bounds).
pub(crate) fn try_print_window_bgra(hwnd_val: isize, cap_rect: &Rect) -> Result<Vec<u8>, String> {
    if hwnd_val == 0 {
        return Err("Invalid HWND for PrintWindow".into());
    }
    if cap_rect.w <= 0 || cap_rect.h <= 0 {
        return Err("Invalid capture region dimensions".into());
    }
    let out_len = (cap_rect.w as usize)
        .checked_mul(cap_rect.h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "PrintWindow output buffer overflow".to_string())?;

    unsafe {
        let hwnd = HWND(hwnd_val as *mut c_void);
        if !IsWindow(hwnd).as_bool() {
            return Err("Target HWND is no longer valid".into());
        }
        let mut wr = RECT::default();
        GetWindowRect(hwnd, &mut wr).map_err(|e| format!("GetWindowRect failed: {e}"))?;
        let win_w = wr.right - wr.left;
        let win_h = wr.bottom - wr.top;
        if win_w <= 0 || win_h <= 0 || win_w > MAX_CAPTURE_DIM || win_h > MAX_CAPTURE_DIM {
            return Err("Invalid window dimensions for PrintWindow".into());
        }
        let win_len = (win_w as usize)
            .checked_mul(win_h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "PrintWindow source buffer overflow".to_string())?;

        let hdc_screen = GetDC(None);
        if hdc_screen.is_invalid() {
            return Err("GetDC(screen) failed".into());
        }
        let mut local_dib = ReusableDib::new();
        let res = (|| {
            let (hdc_mem, bits_ptr) = local_dib.ensure(hdc_screen, win_w, win_h)?;
            if !PrintWindow(hwnd, hdc_mem, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool() {
                return Err("PrintWindow(PW_RENDERFULLCONTENT) failed".into());
            }
            let _ = GdiFlush();
            let src = std::slice::from_raw_parts(bits_ptr, win_len);

            if cap_rect.x == wr.left
                && cap_rect.y == wr.top
                && cap_rect.w == win_w
                && cap_rect.h == win_h
            {
                return Ok(src.to_vec());
            }

            let ix0 = cap_rect.x.max(wr.left);
            let iy0 = cap_rect.y.max(wr.top);
            let ix1 = cap_rect.x.saturating_add(cap_rect.w).min(wr.right);
            let iy1 = cap_rect.y.saturating_add(cap_rect.h).min(wr.bottom);
            let mut out = vec![0u8; out_len];
            if ix1 <= ix0 || iy1 <= iy0 {
                return Ok(out);
            }
            let copy_bytes = ((ix1 - ix0) as usize) * 4;
            let src_stride = (win_w as usize) * 4;
            let dst_stride = (cap_rect.w as usize) * 4;
            for sy_abs in iy0..iy1 {
                let sy = (sy_abs - wr.top) as usize;
                let sx = (ix0 - wr.left) as usize;
                let dy = (sy_abs - cap_rect.y) as usize;
                let dx = (ix0 - cap_rect.x) as usize;
                let s_off = sy * src_stride + sx * 4;
                let d_off = dy * dst_stride + dx * 4;
                out[d_off..d_off + copy_bytes].copy_from_slice(&src[s_off..s_off + copy_bytes]);
            }
            Ok(out)
        })();
        let _ = ReleaseDC(None, hdc_screen);
        res
    }
}

/// Captures a window region via `BitBlt`, falling back to `PrintWindow(PW_RENDERFULLCONTENT)`
/// when `BitBlt` returns a completely uniform frame (common on DirectComposition/UWP surfaces).
#[allow(dead_code)]
pub fn capture_window_bgra_with_fallback(hwnd: isize, rect: &Rect) -> Result<Vec<u8>, String> {
    let m = get_screen_metrics();
    let cap_rect = clamp_capture_region(rect, m.virt_x, m.virt_y, m.virt_w, m.virt_h)?;
    let (blt_buf, has_var) = with_bitblt_bgra(&cap_rect, |bgra| {
        Ok((bgra.to_vec(), has_rgb_variance(bgra, cap_rect.w, cap_rect.h)))
    })?;
    if !has_var && hwnd != 0 {
        if let Ok(pw_buf) = try_print_window_bgra(hwnd, &cap_rect) {
            if has_rgb_variance(&pw_buf, cap_rect.w, cap_rect.h) {
                return Ok(pw_buf);
            }
        }
    }
    Ok(blt_buf)
}

fn capture_jpeg_bytes(
    region: Option<Rect>,
    max_width: u32,
    quality: u8,
    annotate_elements: Option<&[UiElement]>,
    draw_grid: bool,
    draw_cursor: bool,
) -> Result<(Vec<u8>, Rect, u16, u16), String> {
    let m = get_screen_metrics();
    let raw_rect = region.unwrap_or(Rect {
        x: 0,
        y: 0,
        w: m.primary_w,
        h: m.primary_h,
    });
    let cap_rect = clamp_capture_region(&raw_rect, m.virt_x, m.virt_y, m.virt_w, m.virt_h)?;

    let src_w = cap_rect.w as u32;
    let src_h = cap_rect.h as u32;
    let target_max_w = max_width.clamp(320, 3840);
    let (dst_w, dst_h) = if src_w > target_max_w {
        let h = ((src_h as u64 * target_max_w as u64) / src_w as u64).max(1) as u32;
        (target_max_w, h)
    } else {
        (src_w, src_h)
    };
    if dst_w > u16::MAX as u32 || dst_h > u16::MAX as u32 {
        return Err(format!("Scaled JPEG dimensions {dst_w}x{dst_h} exceed JPEG limit"));
    }

    let mut rgb = with_bitblt_bgra(&cap_rect, |bgra| {
        downscale_bgra_to_rgb(bgra, src_w, src_h, dst_w, dst_h)
    })?;

    let scale_x = dst_w as f32 / src_w as f32;
    let scale_y = dst_h as f32 / src_h as f32;

    if draw_grid {
        draw_coord_grid(&mut rgb, dst_w, dst_h, &cap_rect, scale_x, scale_y);
    }

    if let Some(elems) = annotate_elements {
        draw_som_annotations(&mut rgb, dst_w, dst_h, &cap_rect, scale_x, scale_y, elems);
    }

    if draw_cursor
        && m.cursor_x >= cap_rect.x
        && m.cursor_x < cap_rect.x + cap_rect.w
        && m.cursor_y >= cap_rect.y
        && m.cursor_y < cap_rect.y + cap_rect.h
    {
        let cx = ((m.cursor_x - cap_rect.x) as f32 * scale_x) as i32;
        let cy = ((m.cursor_y - cap_rect.y) as f32 * scale_y) as i32;
        draw_crosshair(&mut rgb, dst_w, dst_h, cx, cy);
    }

    let mut jpeg_buf = Vec::with_capacity((dst_w * dst_h / 8).max(4096) as usize);
    let mut encoder = Encoder::new(&mut jpeg_buf, quality.clamp(35, 95));
    encoder.set_sampling_factor(SamplingFactor::F_2_2); // 4:2:0 chroma subsampling
    encoder
        .encode(&rgb, dst_w as u16, dst_h as u16, ColorType::Rgb)
        .map_err(|e| format!("JPEG encode failed: {e}"))?;

    Ok((jpeg_buf, cap_rect, dst_w as u16, dst_h as u16))
}

fn write_bytes_atomic(dest: &Path, bytes: &[u8]) -> Result<String, String> {
    if let Some(parent) = dest.parent() {
        if !parent.exists() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create_dir_all failed for {}: {e}", parent.display()))?;
        }
    }
    let seq = LIVE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("skydive_live.jpg");
    let tmp_path = dest.with_file_name(format!("{file_name}.{pid}.{seq}.tmp"));

    let write_res = (|| -> Result<(), String> {
        let mut f = std::fs::File::create(&tmp_path)
            .map_err(|e| format!("create tmp jpeg failed: {e}"))?;
        f.write_all(bytes)
            .map_err(|e| format!("write tmp jpeg failed: {e}"))?;
        f.flush().map_err(|e| format!("flush tmp jpeg failed: {e}"))?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    let mut last_err = None;
    for attempt in 0..3 {
        match std::fs::rename(&tmp_path, dest) {
            Ok(()) => return Ok(dest.to_string_lossy().to_string()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
    }
    let _ = std::fs::remove_file(&tmp_path);
    Err(format!(
        "atomic rename to {} failed: {}",
        dest.display(),
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

pub fn write_live_jpeg_atomic(jpeg_bytes: &[u8]) -> Result<String, String> {
    write_bytes_atomic(&live_jpeg_path(), jpeg_bytes)
}

pub fn capture_and_write_live_jpeg(
    region: Option<Rect>,
    max_width: u32,
    quality: u8,
) -> Result<String, String> {
    let (jpeg_buf, _, _, _) = capture_jpeg_bytes(region, max_width, quality, None, false, true)?;
    write_live_jpeg_atomic(&jpeg_buf)
}

pub fn capture_jpeg(
    region: Option<Rect>,
    max_width: u32,
    quality: u8,
    annotate_elements: Option<&[UiElement]>,
    draw_grid: bool,
) -> Result<CapturedJpeg, String> {
    let t0 = Instant::now();
    let (jpeg_buf, cap_rect, out_w, out_h) =
        capture_jpeg_bytes(region, max_width, quality, annotate_elements, draw_grid, true)?;

    // Keep skydive_live.jpg fresh on every explicit capture (best-effort, non-fatal).
    let _ = write_live_jpeg_atomic(&jpeg_buf);

    let bytes = jpeg_buf.len();
    let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg_buf);

    Ok(CapturedJpeg {
        base64_jpeg: b64,
        orig_rect: cap_rect,
        out_w,
        out_h,
        bytes,
        elapsed_ms: t0.elapsed().as_millis(),
    })
}

/// Q8 fixed-point bilinear downscaler + BGRA->RGB swizzle.
/// Uses precomputed integer LUTs so inner loops avoid per-pixel floating point math.
pub(crate) fn downscale_bgra_to_rgb(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>, String> {
    let src_len = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "BGRA buffer size overflow".to_string())?;
    if bgra.len() < src_len || src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err("Invalid downscale dimensions or buffer length".into());
    }
    let rgb_len = (dst_w as usize)
        .checked_mul(dst_h as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| "RGB buffer size overflow".to_string())?;
    let mut rgb = vec![0u8; rgb_len];
    if src_w == dst_w && src_h == dst_h {
        for (dst_px, chunk) in rgb.chunks_exact_mut(3).zip(bgra[..src_len].chunks_exact(4)) {
            dst_px[0] = chunk[2];
            dst_px[1] = chunk[1];
            dst_px[2] = chunk[0];
        }
        return Ok(rgb);
    }

    // Precompute horizontal LUT: (sx0_byte_off, sx1_byte_off, iwx_q8, wx_q8)
    let x_ratio = src_w as f64 / dst_w as f64;
    let y_ratio = src_h as f64 / dst_h as f64;
    let mut x_lut: Vec<(usize, usize, u32, u32)> = Vec::with_capacity(dst_w as usize);
    let max_x = src_w - 1;
    for dx in 0..dst_w {
        let sx_f = ((dx as f64 + 0.5) * x_ratio - 0.5).clamp(0.0, max_x as f64);
        let sx0 = sx_f.floor() as u32;
        let sx1 = (sx0 + 1).min(max_x);
        let wx = ((sx_f - sx0 as f64) * 256.0).round() as u32;
        let wx = wx.min(256);
        let iwx = 256 - wx;
        x_lut.push(((sx0 * 4) as usize, (sx1 * 4) as usize, iwx, wx));
    }

    let max_y = src_h - 1;
    let stride = (src_w as usize) * 4;
    for dy in 0..dst_h {
        let sy_f = ((dy as f64 + 0.5) * y_ratio - 0.5).clamp(0.0, max_y as f64);
        let sy0 = sy_f.floor() as u32;
        let sy1 = (sy0 + 1).min(max_y);
        let wy = ((sy_f - sy0 as f64) * 256.0).round() as u32;
        let wy = wy.min(256);
        let iwy = 256 - wy;

        let r0 = &bgra[(sy0 as usize) * stride..((sy0 as usize) + 1) * stride];
        let r1 = &bgra[(sy1 as usize) * stride..((sy1 as usize) + 1) * stride];
        let dst_off = (dy as usize) * (dst_w as usize) * 3;
        let dst_row = &mut rgb[dst_off..dst_off + (dst_w as usize) * 3];

        for (&(x0, x1, iwx, wx), out_px) in x_lut.iter().zip(dst_row.chunks_exact_mut(3)) {
            let w00 = iwx * iwy;
            let w10 = wx * iwy;
            let w01 = iwx * wy;
            let w11 = wx * wy;

            let b = r0[x0] as u32 * w00
                + r0[x1] as u32 * w10
                + r1[x0] as u32 * w01
                + r1[x1] as u32 * w11;
            let g = r0[x0 + 1] as u32 * w00
                + r0[x1 + 1] as u32 * w10
                + r1[x0 + 1] as u32 * w01
                + r1[x1 + 1] as u32 * w11;
            let r = r0[x0 + 2] as u32 * w00
                + r0[x1 + 2] as u32 * w10
                + r1[x0 + 2] as u32 * w01
                + r1[x1 + 2] as u32 * w11;

            out_px[0] = ((r + 32768) >> 16) as u8;
            out_px[1] = ((g + 32768) >> 16) as u8;
            out_px[2] = ((b + 32768) >> 16) as u8;
        }
    }
    Ok(rgb)
}

#[inline]
fn blend_px(rgb: &mut [u8], w: u32, h: u32, x: i32, y: i32, col: [u8; 3], alpha: f32) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
        return;
    }
    let idx = ((y as u32 * w + x as u32) * 3) as usize;
    let inv = 1.0 - alpha;
    rgb[idx] = (rgb[idx] as f32 * inv + col[0] as f32 * alpha) as u8;
    rgb[idx + 1] = (rgb[idx + 1] as f32 * inv + col[1] as f32 * alpha) as u8;
    rgb[idx + 2] = (rgb[idx + 2] as f32 * inv + col[2] as f32 * alpha) as u8;
}

fn fill_rect(rgb: &mut [u8], w: u32, h: u32, x: i32, y: i32, rw: i32, rh: i32, col: [u8; 3], a: f32) {
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + rw).min(w as i32);
    let y1 = (y + rh).min(h as i32);
    for py in y0..y1 {
        for px in x0..x1 {
            blend_px(rgb, w, h, px, py, col, a);
        }
    }
}

fn stroke_rect(rgb: &mut [u8], w: u32, h: u32, x: i32, y: i32, rw: i32, rh: i32, col: [u8; 3], a: f32) {
    for px in x..(x + rw) {
        blend_px(rgb, w, h, px, y, col, a);
        blend_px(rgb, w, h, px, y + rh - 1, col, a);
    }
    for py in y..(y + rh) {
        blend_px(rgb, w, h, x, py, col, a);
        blend_px(rgb, w, h, x + rw - 1, py, col, a);
    }
}

fn draw_crosshair(rgb: &mut [u8], w: u32, h: u32, cx: i32, cy: i32) {
    let col = [0, 235, 255];
    for d in -8..=8 {
        blend_px(rgb, w, h, cx + d, cy, col, 0.9);
        blend_px(rgb, w, h, cx, cy + d, col, 0.9);
    }
    fill_rect(rgb, w, h, cx - 2, cy - 2, 5, 5, [255, 255, 255], 0.95);
}

fn draw_coord_grid(rgb: &mut [u8], w: u32, h: u32, cap: &Rect, sx: f32, sy: f32) {
    let step = 200;
    let col = [0, 210, 255];
    let mut gx = ((cap.x / step) + 1) * step;
    while gx < cap.x + cap.w {
        let px = ((gx - cap.x) as f32 * sx) as i32;
        for py in 0..h as i32 {
            if py % 4 == 0 {
                blend_px(rgb, w, h, px, py, col, 0.35);
            }
        }
        draw_badge(rgb, w, h, px + 2, 4, &gx.to_string(), [12, 20, 32], col);
        gx += step;
    }
    let mut gy = ((cap.y / step) + 1) * step;
    while gy < cap.y + cap.h {
        let py = ((gy - cap.y) as f32 * sy) as i32;
        for px in 0..w as i32 {
            if px % 4 == 0 {
                blend_px(rgb, w, h, px, py, col, 0.35);
            }
        }
        draw_badge(rgb, w, h, 4, py + 2, &gy.to_string(), [12, 20, 32], col);
        gy += step;
    }
}

fn role_color(role: &str) -> [u8; 3] {
    match role {
        "Edit" | "Document" | "ComboBox" => [255, 190, 40],
        "TabItem" | "MenuItem" | "ListItem" | "TreeItem" => [60, 230, 140],
        "Hyperlink" => [180, 130, 255],
        _ => [0, 220, 255],
    }
}

fn draw_som_annotations(
    rgb: &mut [u8],
    w: u32,
    h: u32,
    cap: &Rect,
    sx: f32,
    sy: f32,
    elements: &[UiElement],
) {
    let mut placed_badges: Vec<(i32, i32, i32, i32)> = Vec::new();
    for el in elements.iter().take(90) {
        let rx = ((el.rect.x - cap.x) as f32 * sx) as i32;
        let ry = ((el.rect.y - cap.y) as f32 * sy) as i32;
        let rw = ((el.rect.w as f32 * sx) as i32).max(4);
        let rh = ((el.rect.h as f32 * sy) as i32).max(4);
        if rx + rw < 0 || ry + rh < 0 || rx >= w as i32 || ry >= h as i32 {
            continue;
        }
        let col = role_color(&el.role);
        stroke_rect(rgb, w, h, rx, ry, rw, rh, col, 0.72);

        let label = el.id.to_string();
        let bw = (label.len() as i32) * 6 + 6;
        let bh = 11;
        let bx = rx.clamp(0, (w as i32 - bw - 1).max(0));
        let by = (ry - bh + 2).clamp(0, (h as i32 - bh - 1).max(0));

        let overlaps = placed_badges
            .iter()
            .any(|&(px, py, pw, ph)| bx < px + pw && bx + bw > px && by < py + ph && by + bh > py);
        if !overlaps {
            draw_badge(rgb, w, h, bx, by, &label, col, [10, 12, 16]);
            placed_badges.push((bx, by, bw, bh));
        }
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        _ => [0x00; 7],
    }
}

fn draw_badge(
    rgb: &mut [u8],
    w: u32,
    h: u32,
    x: i32,
    y: i32,
    text: &str,
    bg: [u8; 3],
    fg: [u8; 3],
) {
    let bw = (text.len() as i32) * 6 + 4;
    let bh = 11;
    fill_rect(rgb, w, h, x, y, bw, bh, bg, 0.90);
    for (ci, ch) in text.chars().enumerate() {
        let rows = glyph_5x7(ch);
        let gx = x + 2 + (ci as i32) * 6;
        let gy = y + 2;
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (bits >> (4 - rx)) & 1 != 0 {
                    blend_px(rgb, w, h, gx + rx, gy + ry as i32, fg, 1.0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_identity_swizzles_bgra_to_rgb() {
        let bgra = [10u8, 20, 30, 255, 40, 50, 60, 255];
        let rgb = downscale_bgra_to_rgb(&bgra, 2, 1, 2, 1).expect("identity ok");
        assert_eq!(rgb, vec![30, 20, 10, 60, 50, 40]);
    }

    #[test]
    fn downscale_q8_preserves_solid_color() {
        let mut bgra = Vec::with_capacity(8 * 8 * 4);
        for _ in 0..(8 * 8) {
            bgra.extend_from_slice(&[17, 128, 240, 255]);
        }
        let rgb = downscale_bgra_to_rgb(&bgra, 8, 8, 3, 5).expect("downscale ok");
        assert_eq!(rgb.len(), 3 * 5 * 3);
        for px in rgb.chunks_exact(3) {
            assert_eq!(px, &[240, 128, 17]);
        }
    }

    #[test]
    fn write_bytes_atomic_replaces_target_in_temp() {
        let dir = std::env::temp_dir().join(format!("skydive_cap_test_{}", std::process::id()));
        let target = dir.join("live.jpg");
        let _ = write_bytes_atomic(&target, b"first").expect("first write");
        assert_eq!(std::fs::read(&target).unwrap(), b"first");
        let _ = write_bytes_atomic(&target, b"second").expect("second write");
        assert_eq!(std::fs::read(&target).unwrap(), b"second");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clamp_capture_region_bounds_virtual_desktop() {
        let r = clamp_capture_region(
            &Rect { x: -50, y: -10, w: 400, h: 200 },
            0,
            0,
            1920,
            1080,
        )
        .expect("clamped");
        assert_eq!(r, Rect { x: 0, y: 0, w: 350, h: 190 });
    }

    #[test]
    fn has_rgb_variance_detects_uniform_and_diff_pixels() {
        let black = vec![0u8; 8 * 8 * 4];
        assert!(!has_rgb_variance(&black, 8, 8));

        let mut one_diff = black.clone();
        let off = (3 * 8 + 4) * 4;
        one_diff[off + 2] = 255; // single red pixel
        assert!(has_rgb_variance(&one_diff, 8, 8));

        let mut red_vs_blue = vec![0u8; 4 * 1 * 4];
        // equal luma ((R + 2G + B) >> 2 == 63) for both pure red and pure blue
        red_vs_blue[2] = 255;
        red_vs_blue[4] = 255;
        assert!(has_rgb_variance(&red_vs_blue, 4, 1));
    }

    #[test]
    fn resolve_live_jpeg_path_prefers_userprofile_then_temp() {
        let with_profile = resolve_live_jpeg_path(Some(r"C:\Users\Example"));
        assert_eq!(
            with_profile,
            PathBuf::from(r"C:\Users\Example")
                .join(".gemini")
                .join("antigravity-cli")
                .join("skydive_live.jpg")
        );
        let fallback = resolve_live_jpeg_path(Some("   "));
        assert_eq!(fallback, std::env::temp_dir().join("skydive_live.jpg"));
        assert_eq!(
            resolve_live_jpeg_path(None),
            std::env::temp_dir().join("skydive_live.jpg")
        );
    }
}
