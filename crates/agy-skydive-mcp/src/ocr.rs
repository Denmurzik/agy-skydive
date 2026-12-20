use crate::capture;
use crate::state::Rect;
use std::sync::mpsc;
use std::sync::OnceLock;
use std::time::Duration;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

const DEFAULT_MAX_OCR_DIM: i32 = 4096;
const OCR_CALL_TIMEOUT_SECS: u64 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OcrMatch {
    pub text: String,
    pub rect: Rect,
    pub line: String,
}

type OcrLineWords = Vec<(String, Rect)>;

struct OcrRequest {
    bgra: Vec<u8>,
    width: i32,
    height: i32,
    roi: Rect,
    query: Option<String>,
    prefer_cyrillic: bool,
    reply: mpsc::Sender<Result<Vec<OcrMatch>, String>>,
}

struct RoGuard(bool);

impl Drop for RoGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                RoUninitialize();
            }
        }
    }
}

struct NativeOcr {
    ru: Option<OcrEngine>,
    en: Option<OcrEngine>,
    en_is_distinct: bool,
    max_dim: i32,
}

impl NativeOcr {
    fn new() -> Self {
        let mk = |tag: &str| {
            let lang = Language::CreateLanguage(&HSTRING::from(tag)).ok()?;
            if !OcrEngine::IsLanguageSupported(&lang).unwrap_or(false) {
                return None;
            }
            OcrEngine::TryCreateFromLanguage(&lang).ok()
        };
        let ru = mk("ru");
        let en_exact = mk("en-US");
        let en_is_distinct = en_exact.is_some();
        let en = en_exact.or_else(|| {
            if ru.is_none() {
                OcrEngine::TryCreateFromUserProfileLanguages().ok()
            } else {
                None
            }
        });
        let max_dim = OcrEngine::MaxImageDimension()
            .map(|d| d.min(capture::MAX_CAPTURE_DIM as u32) as i32)
            .unwrap_or(DEFAULT_MAX_OCR_DIM)
            .max(64);
        Self {
            ru,
            en,
            en_is_distinct,
            max_dim,
        }
    }

    fn run_engine(
        eng: &OcrEngine,
        bgra: &[u8],
        width: i32,
        height: i32,
        roi: &Rect,
    ) -> Result<Vec<OcrLineWords>, String> {
        let ibuf = CryptographicBuffer::CreateFromByteArray(bgra)
            .map_err(|e| format!("CreateFromByteArray: {e}"))?;
        let bmp = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &ibuf,
            BitmapPixelFormat::Bgra8,
            width,
            height,
            BitmapAlphaMode::Ignore,
        )
        .map_err(|e| format!("CreateCopyWithAlphaFromBuffer: {e}"))?;

        let res_op = eng
            .RecognizeAsync(&bmp)
            .map_err(|e| format!("RecognizeAsync: {e}"));
        let res: Result<OcrResult, String> = res_op.and_then(|op| {
            op.get().map_err(|e| format!("OcrResult.get: {e}"))
        });
        let _ = bmp.Close();
        let res = res?;

        let sx = (roi.w as f64) / (width.max(1) as f64);
        let sy = (roi.h as f64) / (height.max(1) as f64);

        let lines = res.Lines().map_err(|e| format!("OcrResult.Lines: {e}"))?;
        let line_count = lines.Size().unwrap_or(0);
        let mut out = Vec::with_capacity(line_count as usize);

        for i in 0..line_count {
            let Ok(line) = lines.GetAt(i) else { continue };
            let Ok(words) = line.Words() else { continue };
            let wcount = words.Size().unwrap_or(0);
            let mut line_words = Vec::with_capacity(wcount as usize);
            for j in 0..wcount {
                let Ok(w) = words.GetAt(j) else { continue };
                let Ok(t) = w.Text() else { continue };
                let Ok(br) = w.BoundingRect() else { continue };
                let text = t.to_string();
                if text.is_empty() {
                    continue;
                }
                let wr = Rect {
                    x: roi.x + (br.X as f64 * sx).round() as i32,
                    y: roi.y + (br.Y as f64 * sy).round() as i32,
                    w: ((br.Width as f64 * sx).round() as i32).max(1),
                    h: ((br.Height as f64 * sy).round() as i32).max(1),
                };
                line_words.push((text, wr));
            }
            if !line_words.is_empty() {
                out.push(line_words);
            }
        }
        Ok(out)
    }

    fn recognize(
        &self,
        bgra: &[u8],
        width: i32,
        height: i32,
        roi: &Rect,
        prefer_cyrillic: bool,
        merge_bilingual: bool,
    ) -> Result<Vec<OcrLineWords>, String> {
        let (primary, secondary) = if prefer_cyrillic {
            (
                self.ru.as_ref().or(self.en.as_ref()),
                if self.ru.is_some() && self.en_is_distinct {
                    self.en.as_ref()
                } else {
                    None
                },
            )
        } else {
            (
                self.en.as_ref().or(self.ru.as_ref()),
                if self.en_is_distinct && self.ru.is_some() {
                    self.ru.as_ref()
                } else {
                    None
                },
            )
        };

        let primary = primary
            .ok_or_else(|| "No Windows.Media.Ocr language engine available".to_string())?;

        // Re-scale on worker if OS reported a lower MaxImageDimension than DEFAULT_MAX_OCR_DIM.
        let (owned_scaled, eff_w, eff_h) = if width > self.max_dim || height > self.max_dim {
            let (buf, nw, nh) = downscale_bgra_max_dim(bgra, width, height, self.max_dim)?;
            (Some(buf), nw, nh)
        } else {
            (None, width, height)
        };
        let eff_bgra = owned_scaled.as_deref().unwrap_or(bgra);

        if merge_bilingual {
            if let (Some(ru_eng), Some(en_eng)) = (
                self.ru.as_ref(),
                if self.en_is_distinct {
                    self.en.as_ref()
                } else {
                    None
                },
            ) {
                let ru_lines = Self::run_engine(ru_eng, eff_bgra, eff_w, eff_h, roi).unwrap_or_default();
                let en_lines = Self::run_engine(en_eng, eff_bgra, eff_w, eff_h, roi).unwrap_or_default();
                return Ok(merge_bilingual_lines(ru_lines, en_lines));
            }
        }

        let first = Self::run_engine(primary, eff_bgra, eff_w, eff_h, roi)?;
        if first.is_empty() {
            if let Some(sec) = secondary {
                return Self::run_engine(sec, eff_bgra, eff_w, eff_h, roi);
            }
        }
        Ok(first)
    }

    fn execute(&self, req: &OcrRequest) -> Result<Vec<OcrMatch>, String> {
        let Some(ref query) = req.query else {
            let lines = self.recognize(
                &req.bgra,
                req.width,
                req.height,
                &req.roi,
                req.prefer_cyrillic,
                true,
            )?;
            return Ok(lines_to_matches(lines));
        };

        let mixed_script = has_cyrillic_char(query) && has_latin_char(query);
        if mixed_script {
            let lines = self.recognize(
                &req.bgra,
                req.width,
                req.height,
                &req.roi,
                true,
                true,
            )?;
            return Ok(match_ocr_lines(&lines, query));
        }

        let (primary, secondary) = if req.prefer_cyrillic {
            (
                self.ru.as_ref().or(self.en.as_ref()),
                if self.ru.is_some() && self.en_is_distinct {
                    self.en.as_ref()
                } else {
                    None
                },
            )
        } else {
            (
                self.en.as_ref().or(self.ru.as_ref()),
                if self.en_is_distinct && self.ru.is_some() {
                    self.ru.as_ref()
                } else {
                    None
                },
            )
        };
        let primary = primary
            .ok_or_else(|| "No Windows.Media.Ocr language engine available".to_string())?;

        let (owned_scaled, eff_w, eff_h) = if req.width > self.max_dim || req.height > self.max_dim
        {
            let (buf, nw, nh) = downscale_bgra_max_dim(&req.bgra, req.width, req.height, self.max_dim)?;
            (Some(buf), nw, nh)
        } else {
            (None, req.width, req.height)
        };
        let eff_bgra = owned_scaled.as_deref().unwrap_or(&req.bgra);

        let lines = Self::run_engine(primary, eff_bgra, eff_w, eff_h, &req.roi)?;
        let hits = match_ocr_lines(&lines, query);
        if !hits.is_empty() {
            return Ok(hits);
        }
        if let Some(sec) = secondary {
            let alt_lines = Self::run_engine(sec, eff_bgra, eff_w, eff_h, &req.roi)?;
            return Ok(match_ocr_lines(&alt_lines, query));
        }
        Ok(hits)
    }
}

fn ocr_worker_sender() -> Result<&'static mpsc::Sender<OcrRequest>, String> {
    static WORKER: OnceLock<Result<mpsc::Sender<OcrRequest>, String>> = OnceLock::new();
    let res = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<OcrRequest>();
        std::thread::Builder::new()
            .name("skydive-ocr".to_string())
            .spawn(move || {
                let initialized = unsafe {
                    match RoInitialize(RO_INIT_MULTITHREADED) {
                        Ok(()) => true,
                        Err(e) if e.code() == RPC_E_CHANGED_MODE => false,
                        Err(_) => false,
                    }
                };
                let _guard = RoGuard(initialized);
                let engine = NativeOcr::new();
                while let Ok(req) = rx.recv() {
                    let result = engine.execute(&req);
                    let _ = req.reply.send(result);
                }
            })
            .map_err(|e| format!("Failed to spawn skydive-ocr worker: {e}"))?;
        Ok(tx)
    });
    match res {
        Ok(tx) => Ok(tx),
        Err(e) => Err(e.clone()),
    }
}

pub(crate) fn is_cyrillic_query(text: &str) -> bool {
    text.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c))
}

pub(crate) fn downscale_bgra_max_dim(
    bgra: &[u8],
    src_w: i32,
    src_h: i32,
    max_dim: i32,
) -> Result<(Vec<u8>, i32, i32), String> {
    if src_w <= 0 || src_h <= 0 || max_dim <= 0 {
        return Err("Invalid OCR downscale dimensions".into());
    }
    if src_w <= max_dim && src_h <= max_dim {
        return Ok((bgra.to_vec(), src_w, src_h));
    }
    let (dst_w, dst_h) = if src_w >= src_h {
        let nh = (((src_h as i64) * (max_dim as i64)) / (src_w as i64)).clamp(1, max_dim as i64)
            as i32;
        (max_dim, nh)
    } else {
        let nw = (((src_w as i64) * (max_dim as i64)) / (src_h as i64)).clamp(1, max_dim as i64)
            as i32;
        (nw, max_dim)
    };
    let src_stride = (src_w as usize)
        .checked_mul(4)
        .ok_or_else(|| "OCR source stride overflow".to_string())?;
    let expected = src_stride
        .checked_mul(src_h as usize)
        .ok_or_else(|| "OCR source buffer overflow".to_string())?;
    if bgra.len() < expected {
        return Err("OCR BGRA buffer shorter than dimensions".into());
    }
    let out_len = (dst_w as usize)
        .checked_mul(dst_h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "OCR output buffer overflow".to_string())?;
    let mut out = vec![0u8; out_len];
    let swu = src_w as usize;
    let shu = src_h as usize;
    let dwu = dst_w as usize;
    let dhu = dst_h as usize;
    for dy in 0..dhu {
        let sy = ((dy * shu) / dhu).min(shu - 1);
        let s_row = sy * src_stride;
        let d_row = dy * dwu * 4;
        for dx in 0..dwu {
            let sx = ((dx * swu) / dwu).min(swu - 1);
            let s_off = s_row + sx * 4;
            let d_off = d_row + dx * 4;
            out[d_off..d_off + 4].copy_from_slice(&bgra[s_off..s_off + 4]);
        }
    }
    Ok((out, dst_w, dst_h))
}

fn union_rect(words: &[(String, Rect)]) -> Rect {
    let mut x0 = i32::MAX;
    let mut y0 = i32::MAX;
    let mut x1 = i32::MIN;
    let mut y1 = i32::MIN;
    for (_, r) in words {
        x0 = x0.min(r.x);
        y0 = y0.min(r.y);
        x1 = x1.max(r.x.saturating_add(r.w));
        y1 = y1.max(r.y.saturating_add(r.h));
    }
    Rect {
        x: x0,
        y: y0,
        w: (x1 - x0).max(1),
        h: (y1 - y0).max(1),
    }
}

fn lines_to_matches(lines: Vec<OcrLineWords>) -> Vec<OcrMatch> {
    let mut out = Vec::new();
    for words in lines {
        let line_text = words
            .iter()
            .map(|(t, _)| t.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        for (text, rect) in words {
            out.push(OcrMatch {
                text,
                rect,
                line: line_text.clone(),
            });
        }
    }
    out
}

/// Case-insensitive substring matcher over OCR lines and words, returning tight
/// physical bounding rects ranked: exact > prefix > substring > line fallback.
pub(crate) fn match_ocr_lines(lines: &[OcrLineWords], query: &str) -> Vec<OcrMatch> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }

    let mut ranked: Vec<(u8, usize, usize, OcrMatch)> = Vec::new();
    let mut seq = 0usize;

    for words in lines {
        if words.is_empty() {
            continue;
        }
        let line_text = words
            .iter()
            .map(|(t, _)| t.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let lower_words: Vec<String> = words.iter().map(|(t, _)| t.to_lowercase()).collect();

        let has_ws = q.chars().any(char::is_whitespace);
        let mut word_hits = 0usize;
        if !has_ws {
            // Single-word matches first when query has no whitespace.
            for (idx, lw) in lower_words.iter().enumerate() {
                let rank = if lw == &q {
                    Some(0u8)
                } else if lw.starts_with(&q) {
                    Some(1u8)
                } else if lw.contains(&q) {
                    Some(2u8)
                } else {
                    None
                };
                if let Some(r) = rank {
                    ranked.push((
                        r,
                        lw.chars().count(),
                        seq,
                        OcrMatch {
                            text: words[idx].0.clone(),
                            rect: words[idx].1.clone(),
                            line: line_text.clone(),
                        },
                    ));
                    seq += 1;
                    word_hits += 1;
                }
            }
        }

        // Contiguous multi-word span matches: emit only minimal tight spans covering `q`
        // (neither trimming the first word nor trimming the last word still contains `q`).
        if words.len() > 1 && (has_ws || word_hits == 0) && line_text.to_lowercase().contains(&q) {
            let mut matched_span = false;
            for start in 0..words.len() {
                for end in (start + 1)..words.len() {
                    let span_lower = lower_words[start..=end].join(" ");
                    if !span_lower.contains(&q) {
                        continue;
                    }
                    let trim_left_has =
                        start + 1 <= end && lower_words[(start + 1)..=end].join(" ").contains(&q);
                    let trim_right_has =
                        end > start && lower_words[start..end].join(" ").contains(&q);
                    if trim_left_has || trim_right_has {
                        continue;
                    }
                    let rank = if span_lower == q {
                        0u8
                    } else if span_lower.starts_with(&q) {
                        1u8
                    } else {
                        2u8
                    };
                    let span_text = words[start..=end]
                        .iter()
                        .map(|(t, _)| t.as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    ranked.push((
                        rank,
                        span_lower.chars().count(),
                        seq,
                        OcrMatch {
                            text: span_text,
                            rect: union_rect(&words[start..=end]),
                            line: line_text.clone(),
                        },
                    ));
                    seq += 1;
                    matched_span = true;
                    break;
                }
            }
            if !matched_span {
                ranked.push((
                    3u8,
                    line_text.chars().count(),
                    seq,
                    OcrMatch {
                        text: line_text.clone(),
                        rect: union_rect(words),
                        line: line_text,
                    },
                ));
                seq += 1;
            }
        }
    }

    ranked.sort_by_key(|(rank, len, order, _)| (*rank, *len, *order));

    let mut out: Vec<OcrMatch> = Vec::with_capacity(ranked.len());
    for (_, _, _, m) in ranked {
        let dup = out
            .iter()
            .any(|e| e.rect == m.rect && e.text.to_lowercase() == m.text.to_lowercase());
        if !dup {
            out.push(m);
        }
    }
    out
}

fn has_cyrillic_char(s: &str) -> bool {
    s.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c))
}

fn has_latin_char(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_alphabetic())
}

fn rect_iou(a: &Rect, b: &Rect) -> f32 {
    let ix0 = a.x.max(b.x);
    let iy0 = a.y.max(b.y);
    let ix1 = a.x.saturating_add(a.w).min(b.x.saturating_add(b.w));
    let iy1 = a.y.saturating_add(a.h).min(b.y.saturating_add(b.h));
    if ix1 <= ix0 || iy1 <= iy0 {
        return 0.0;
    }
    let inter = (ix1 - ix0) as f64 * (iy1 - iy0) as f64;
    let area_a = a.w.max(1) as f64 * a.h.max(1) as f64;
    let area_b = b.w.max(1) as f64 * b.h.max(1) as f64;
    (inter / (area_a + area_b - inter).max(1.0)) as f32
}

fn prefer_ru_word(ru_text: &str, en_text: &str) -> bool {
    let ru_cyr = has_cyrillic_char(ru_text);
    let ru_lat = has_latin_char(ru_text);
    let en_cyr = has_cyrillic_char(en_text);
    let en_lat = has_latin_char(en_text);
    // Clean single-script word always beats mixed Cyrillic+Latin homoglyph noise.
    if en_lat && !en_cyr && ru_cyr && ru_lat {
        return false;
    }
    if ru_cyr && !ru_lat && en_lat && en_cyr {
        return true;
    }
    if ru_cyr && !ru_lat {
        return true;
    }
    if en_lat && !en_cyr {
        return false;
    }
    if ru_cyr && !en_lat {
        return true;
    }
    ru_text.chars().count() > en_text.chars().count()
}

pub(crate) fn merge_bilingual_lines(
    ru_lines: Vec<OcrLineWords>,
    en_lines: Vec<OcrLineWords>,
) -> Vec<OcrLineWords> {
    if en_lines.is_empty() {
        return ru_lines;
    }
    if ru_lines.is_empty() {
        return en_lines;
    }
    let mut merged: Vec<(bool, String, Rect)> = Vec::new();
    for line in ru_lines {
        for (text, rect) in line {
            merged.push((true, text, rect));
        }
    }
    for line in en_lines {
        for (text, rect) in line {
            if let Some(idx) = merged.iter().position(|(_, _, r)| rect_iou(r, &rect) >= 0.45) {
                let (existing_is_ru, ref existing_text, _) = merged[idx];
                if existing_is_ru && !prefer_ru_word(existing_text, &text) {
                    merged[idx] = (false, text, rect);
                }
            } else {
                merged.push((false, text, rect));
            }
        }
    }
    merged.sort_by_key(|(_, _, r)| (r.y + r.h / 2, r.x));
    let mut lines: Vec<OcrLineWords> = Vec::new();
    for (_, text, rect) in merged {
        let cy = rect.y + rect.h / 2;
        let same_line = lines.last().and_then(|ln| ln.first()).is_some_and(|(_, r0)| {
            let cy0 = r0.y + r0.h / 2;
            let tol = (r0.h.min(rect.h).max(8) as f32 * 0.6).round() as i32;
            (cy - cy0).abs() <= tol
        });
        if same_line {
            lines.last_mut().unwrap().push((text, rect));
        } else {
            lines.push(vec![(text, rect)]);
        }
    }
    for line in &mut lines {
        line.sort_by_key(|(_, r)| r.x);
    }
    lines
}

fn run_ocr_rect(
    rect: &Rect,
    query: Option<String>,
    prefer_cyrillic: bool,
) -> Result<Vec<OcrMatch>, String> {
    if rect.w <= 0 || rect.h <= 0 {
        return Ok(Vec::new());
    }
    let m = capture::get_screen_metrics();
    let cap_rect = capture::clamp_capture_region(rect, m.virt_x, m.virt_y, m.virt_w, m.virt_h)?;
    if cap_rect.w <= 0 || cap_rect.h <= 0 {
        return Ok(Vec::new());
    }
    let raw_bgra = capture::capture_region_bgra(&cap_rect)?;
    let (bgra, width, height) =
        if cap_rect.w > DEFAULT_MAX_OCR_DIM || cap_rect.h > DEFAULT_MAX_OCR_DIM {
            downscale_bgra_max_dim(&raw_bgra, cap_rect.w, cap_rect.h, DEFAULT_MAX_OCR_DIM)?
        } else {
            (raw_bgra, cap_rect.w, cap_rect.h)
        };
    let tx = ocr_worker_sender()?;
    let (reply_tx, reply_rx) = mpsc::channel();
    tx.send(OcrRequest {
        bgra,
        width,
        height,
        roi: cap_rect,
        query,
        prefer_cyrillic,
        reply: reply_tx,
    })
    .map_err(|_| "skydive-ocr worker channel closed".to_string())?;
    reply_rx
        .recv_timeout(Duration::from_secs(OCR_CALL_TIMEOUT_SECS))
        .map_err(|e| format!("skydive-ocr worker timeout/error: {e}"))?
}

/// Runs native offline `Windows.Media.Ocr` on `rect` (preferring Russian `ru` with
/// automatic `en-US` fallback) and returns word matches in physical screen coordinates.
pub fn ocr_rect(rect: &Rect) -> Result<Vec<OcrMatch>, String> {
    run_ocr_rect(rect, None, true)
}

/// Finds `query` inside `rect` using native offline `Windows.Media.Ocr` (`ru` + `en-US`).
/// Selects the primary engine by script (Cyrillic vs Latin) and retries the secondary
/// engine once on zero hits, returning ranked matches in physical screen coordinates.
pub fn find_text_ocr(rect: &Rect, query: &str) -> Result<Vec<OcrMatch>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() || rect.w <= 0 || rect.h <= 0 {
        return Ok(Vec::new());
    }
    let prefer_cyrillic = is_cyrillic_query(trimmed);
    run_ocr_rect(rect, Some(trimmed.to_string()), prefer_cyrillic)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cyrillic_script_detection() {
        assert!(is_cyrillic_query("Любимые треки"));
        assert!(is_cyrillic_query("Настройки"));
        assert!(!is_cyrillic_query("Settings"));
        assert!(!is_cyrillic_query("Play 123"));
    }

    #[test]
    fn match_ocr_lines_ranks_exact_and_phrase_spans() {
        let lines = vec![vec![
            ("14:02".to_string(), Rect { x: 100, y: 200, w: 36, h: 16 }),
            ("Любимые".to_string(), Rect { x: 146, y: 200, w: 68, h: 16 }),
            ("треки".to_string(), Rect { x: 220, y: 200, w: 46, h: 16 }),
            ("142".to_string(), Rect { x: 280, y: 200, w: 28, h: 16 }),
        ]];
        let hits = match_ocr_lines(&lines, "любимые треки");
        assert!(!hits.is_empty());
        assert_eq!(hits[0].text, "Любимые треки");
        assert_eq!(hits[0].rect, Rect { x: 146, y: 200, w: 120, h: 16 });
        assert_eq!(hits[0].line, "14:02 Любимые треки 142");
    }

    #[test]
    fn match_ocr_lines_prefers_exact_over_prefix_and_substring() {
        let lines = vec![vec![
            ("MySettings".to_string(), Rect { x: 10, y: 10, w: 80, h: 16 }),
            ("SettingsPanel".to_string(), Rect { x: 100, y: 10, w: 96, h: 16 }),
            ("Settings".to_string(), Rect { x: 210, y: 10, w: 60, h: 16 }),
        ]];
        let hits = match_ocr_lines(&lines, "settings");
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].text, "Settings");
        assert_eq!(hits[1].text, "SettingsPanel");
        assert_eq!(hits[2].text, "MySettings");
    }

    #[test]
    fn downscale_bgra_max_dim_preserves_aspect_and_bounds() {
        let src = vec![0u8; 6000 * 1000 * 4];
        let (out, nw, nh) = downscale_bgra_max_dim(&src, 6000, 1000, 4096).expect("downscale ok");
        assert!(nw <= 4096 && nh <= 4096);
        assert_eq!(nw, 4096);
        assert_eq!(nh, 682);
        assert_eq!(out.len(), (nw * nh * 4) as usize);
    }

    #[test]
    fn zero_size_rect_and_empty_query_return_empty() {
        assert!(ocr_rect(&Rect { x: 0, y: 0, w: 0, h: 100 }).unwrap().is_empty());
        assert!(find_text_ocr(&Rect { x: 0, y: 0, w: 100, h: 100 }, "   ").unwrap().is_empty());
    }

    #[test]
    fn minimal_spans_and_bilingual_merge() {
        let lines = vec![vec![
            ("A".into(), Rect { x: 0, y: 10, w: 10, h: 16 }),
            ("foo".into(), Rect { x: 14, y: 10, w: 24, h: 16 }),
            ("bar".into(), Rect { x: 42, y: 10, w: 24, h: 16 }),
            ("x".into(), Rect { x: 70, y: 10, w: 10, h: 16 }),
            ("foo".into(), Rect { x: 84, y: 10, w: 24, h: 16 }),
            ("bar".into(), Rect { x: 112, y: 10, w: 24, h: 16 }),
            ("Z".into(), Rect { x: 140, y: 10, w: 10, h: 16 }),
        ]];
        let hits = match_ocr_lines(&lines, "foo bar");
        assert_eq!(hits.len(), 2, "expected only 2 minimal spans, got {hits:?}");
        assert_eq!(hits[0].text, "foo bar");
        assert_eq!(hits[0].rect.x, 14);
        assert_eq!(hits[1].text, "foo bar");
        assert_eq!(hits[1].rect.x, 84);

        let ru = vec![vec![
            ("Треки".into(), Rect { x: 10, y: 20, w: 50, h: 18 }),
            ("Рlау".into(), Rect { x: 70, y: 20, w: 40, h: 18 }), // Cyrillic homoglyphs
        ]];
        let en = vec![vec![
            ("Tpeku".into(), Rect { x: 10, y: 20, w: 50, h: 18 }),
            ("Play".into(), Rect { x: 70, y: 20, w: 40, h: 18 }),
        ]];
        let merged = merge_bilingual_lines(ru, en);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].len(), 2);
        assert_eq!(merged[0][0].0, "Треки");
        assert_eq!(merged[0][1].0, "Play");
    }

    #[test]
    fn native_winrt_ocr_recognizes_ru_and_en_synthetic_dib() {
        use std::ffi::c_void;
        use std::time::Instant;
        use windows::Win32::Foundation::{COLORREF, RECT};
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC,
            DeleteObject, FillRect, GdiFlush, SelectObject, SetBkMode, SetTextColor, TextOutW,
            BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, TRANSPARENT,
        };
        use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

        let w = 640i32;
        let h = 160i32;
        let bgra = unsafe {
            let hdc = CreateCompatibleDC(None);
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let hbm = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .expect("CreateDIBSection");
            let old_bm = SelectObject(hdc, hbm);
            let brush = CreateSolidBrush(COLORREF(0x00FFFFFF));
            let rc = RECT { left: 0, top: 0, right: w, bottom: h };
            let _ = FillRect(hdc, &rc, brush);
            let _ = DeleteObject(brush);

            let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
            let font = CreateFontW(
                -32, 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0,
                windows::core::PCWSTR(face.as_ptr()),
            );
            let old_f = SelectObject(hdc, font);
            let _ = SetBkMode(hdc, TRANSPARENT);
            let _ = SetTextColor(hdc, COLORREF(0x00000000));
            let en: Vec<u16> = "Play Next".encode_utf16().collect();
            let ru: Vec<u16> = "Любимые треки".encode_utf16().collect();
            let _ = TextOutW(hdc, 24, 24, &en);
            let _ = TextOutW(hdc, 24, 88, &ru);
            let _ = GdiFlush();

            let slice = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
            let out = slice.to_vec();

            SelectObject(hdc, old_f);
            let _ = DeleteObject(font);
            SelectObject(hdc, old_bm);
            let _ = DeleteObject(hbm);
            let _ = DeleteDC(hdc);
            out
        };

        let ro_ok = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
        let engine = NativeOcr::new();
        let roi = Rect { x: 100, y: 200, w, h };

        let t_en = Instant::now();
        let en_hits = engine
            .execute(&OcrRequest {
                bgra: bgra.clone(),
                width: w,
                height: h,
                roi: roi.clone(),
                query: Some("Play Next".to_string()),
                prefer_cyrillic: false,
                reply: mpsc::channel().0,
            })
            .expect("en ocr");
        let en_ms = t_en.elapsed().as_secs_f64() * 1000.0;

        let t_ru = Instant::now();
        let ru_hits = engine
            .execute(&OcrRequest {
                bgra,
                width: w,
                height: h,
                roi,
                query: Some("Любимые треки".to_string()),
                prefer_cyrillic: true,
                reply: mpsc::channel().0,
            })
            .expect("ru ocr");
        let ru_ms = t_ru.elapsed().as_secs_f64() * 1000.0;

        drop(engine);
        if ro_ok {
            unsafe { RoUninitialize() };
        }

        eprintln!("LIVE_OCR_EN: {en_ms:.2}ms hits={en_hits:?}");
        eprintln!("LIVE_OCR_RU: {ru_ms:.2}ms hits={ru_hits:?}");
        assert!(!en_hits.is_empty(), "expected EN hit");
        assert!(en_hits[0].rect.x >= 100 && en_hits[0].rect.y >= 200);
        assert!(!ru_hits.is_empty(), "expected RU hit");
        assert!(ru_hits[0].rect.x >= 100 && ru_hits[0].rect.y >= 260);
    }
}
