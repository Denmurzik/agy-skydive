use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{Interface, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    eCommunications, eConsole, eMultimedia, eRender, AudioSessionStateActive,
    AudioSessionStateInactive, IAudioSessionControl2, IAudioSessionManager2, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_VOICE_WAKE: u32 = WM_APP + 8;
pub const VOICE_WAKE_THRESHOLD: f32 = 0.02;

const POLL_IDLE_MS: u64 = 66; // ~15Hz while silent (<0.1% CPU)
const POLL_ACTIVE_MS: u64 = 16; // ~60Hz while speaking
const ATTACK_TAU_S: f32 = 0.040; // 40ms fast attack
const RELEASE_TAU_S: f32 = 0.180; // 180ms smooth release
const RESCAN_EMPTY_INTERVAL: Duration = Duration::from_millis(250);
const RESCAN_IDLE_INTERVAL: Duration = Duration::from_millis(1200);
const RESCAN_ACTIVE_INTERVAL: Duration = Duration::from_millis(2500);
const DEVICE_RETRY_INTERVAL: Duration = Duration::from_millis(2000);
const WAKE_REPOST_INTERVAL: Duration = Duration::from_millis(180);

pub struct VoiceMeterHandle {
    level_bits: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
}

impl VoiceMeterHandle {
    pub fn spawn(wake_hwnd: Arc<AtomicIsize>) -> Self {
        let level_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let stop = Arc::new(AtomicBool::new(false));
        let level_bg = Arc::clone(&level_bits);
        let stop_bg = Arc::clone(&stop);

        thread::Builder::new()
            .name("skydive-voice-meter".into())
            .spawn(move || voice_meter_thread(level_bg, stop_bg, wake_hwnd))
            .ok();

        Self { level_bits, stop }
    }

    #[inline]
    pub fn level(&self) -> f32 {
        let v = f32::from_bits(self.level_bits.load(Ordering::Acquire));
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

impl Drop for VoiceMeterHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[inline]
pub fn shape_peak(raw: f32) -> f32 {
    if !raw.is_finite() || raw <= 0.008 {
        return 0.0;
    }
    (raw * 1.45).clamp(0.0, 1.0).powf(0.75)
}

#[inline]
pub fn smooth_level(prev: f32, target: f32, dt_s: f32) -> f32 {
    let dt = dt_s.clamp(0.001, 0.25);
    let tau = if target > prev {
        ATTACK_TAU_S
    } else {
        RELEASE_TAU_S
    };
    let alpha = 1.0 - (-dt / tau).exp();
    let next = (prev + (target - prev) * alpha).clamp(0.0, 1.0);
    if next < 0.001 {
        0.0
    } else {
        next
    }
}

pub fn is_target_exe_name(name_lower: &str) -> bool {
    name_lower == "agy.exe"
        || name_lower == "antigravity.exe"
        || (name_lower.starts_with("agy") && !name_lower.contains("skydive"))
}

fn is_shell_host_exe(name_lower: &str) -> bool {
    matches!(
        name_lower,
        "explorer.exe"
            | "cmd.exe"
            | "pwsh.exe"
            | "powershell.exe"
            | "conhost.exe"
            | "windowsterminal.exe"
            | "openconsole.exe"
            | "code.exe"
            | "wezterm-gui.exe"
            | "svchost.exe"
            | "services.exe"
            | "wininit.exe"
    )
}

struct AncestorInfo {
    self_pid: u32,
    target_ancestor_pids: HashSet<u32>,
}

struct BoundEndpoint {
    id: String,
    mgr: IAudioSessionManager2,
}

fn query_process_exe_lower(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || size == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        let base = full.rsplit(['\\', '/']).next().unwrap_or(&full);
        Some(base.to_ascii_lowercase())
    }
}

fn snapshot_process_parents() -> HashMap<u32, u32> {
    let mut map = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return map;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                map.insert(entry.th32ProcessID, entry.th32ParentProcessID);
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    map
}

fn discover_ancestors() -> AncestorInfo {
    let self_pid = unsafe { GetCurrentProcessId() };
    let parents = snapshot_process_parents();
    let mut target_ancestor_pids = HashSet::new();
    let mut cur = self_pid;
    for _ in 0..6 {
        let Some(&ppid) = parents.get(&cur) else {
            break;
        };
        if ppid == 0 || ppid == cur {
            break;
        }
        if let Some(name) = query_process_exe_lower(ppid) {
            if is_target_exe_name(&name) {
                target_ancestor_pids.insert(ppid);
                break;
            }
            if !is_shell_host_exe(&name) && name.contains("antigravity") {
                target_ancestor_pids.insert(ppid);
                break;
            }
        }
        cur = ppid;
    }
    AncestorInfo {
        self_pid,
        target_ancestor_pids,
    }
}

unsafe fn query_endpoint_id(device: &IMMDevice) -> Option<String> {
    let raw = device.GetId().ok()?;
    let id = raw.to_string().ok();
    CoTaskMemFree(Some(raw.0 as *const c_void));
    id
}

unsafe fn query_default_devices(enumerator: &IMMDeviceEnumerator) -> Vec<(String, IMMDevice)> {
    let mut out = Vec::with_capacity(2);
    let primary = enumerator
        .GetDefaultAudioEndpoint(eRender, eMultimedia)
        .or_else(|_| enumerator.GetDefaultAudioEndpoint(eRender, eConsole));
    if let Ok(dev) = primary {
        if let Some(id) = query_endpoint_id(&dev) {
            out.push((id, dev));
        }
    }
    if let Ok(comm_dev) = enumerator.GetDefaultAudioEndpoint(eRender, eCommunications) {
        if let Some(comm_id) = query_endpoint_id(&comm_dev) {
            if !out.iter().any(|(existing, _)| existing == &comm_id) {
                out.push((comm_id, comm_dev));
            }
        }
    }
    out
}

unsafe fn bind_default_endpoints(enumerator: &IMMDeviceEnumerator) -> Vec<BoundEndpoint> {
    let devices = query_default_devices(enumerator);
    let mut bound = Vec::with_capacity(devices.len());
    for (id, dev) in devices {
        if let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) {
            bound.push(BoundEndpoint { id, mgr });
        }
    }
    bound
}

unsafe fn endpoint_ids_match(enumerator: &IMMDeviceEnumerator, bound: &[BoundEndpoint]) -> bool {
    let current = query_default_devices(enumerator);
    if current.len() != bound.len() {
        return false;
    }
    current
        .iter()
        .all(|(id, _)| bound.iter().any(|b| &b.id == id))
}

unsafe fn collect_matching_meters(
    endpoints: &[BoundEndpoint],
    ancestors: &AncestorInfo,
    pid_match_cache: &mut HashMap<u32, bool>,
) -> Option<Vec<(bool, IAudioMeterInformation)>> {
    let mut primary = Vec::new();
    let mut secondary = Vec::new();
    let mut any_enum_ok = false;

    if pid_match_cache.len() > 256 {
        pid_match_cache.clear();
    }

    for ep in endpoints {
        let Ok(enumerator) = ep.mgr.GetSessionEnumerator() else {
            continue;
        };
        let Ok(count) = enumerator.GetCount() else {
            continue;
        };
        any_enum_ok = true;

        for i in 0..count {
            let Ok(ctrl) = enumerator.GetSession(i) else {
                continue;
            };
            let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else {
                continue;
            };
            let Ok(pid) = ctrl2.GetProcessId() else {
                continue;
            };
            if pid == 0 || pid == ancestors.self_pid {
                continue;
            }
            let is_own_ancestor = ancestors.target_ancestor_pids.contains(&pid);
            let is_target_name = if is_own_ancestor {
                true
            } else {
                *pid_match_cache.entry(pid).or_insert_with(|| {
                    query_process_exe_lower(pid)
                        .map(|n| is_target_exe_name(&n))
                        .unwrap_or(false)
                })
            };
            if !is_target_name {
                continue;
            }
            let Ok(state) = ctrl.GetState() else {
                continue;
            };
            // Retain Inactive target sessions so short utterances wake on the very first 66ms tick.
            if state != AudioSessionStateActive && state != AudioSessionStateInactive {
                continue;
            }
            let Ok(meter) = ctrl.cast::<IAudioMeterInformation>() else {
                continue;
            };
            if is_own_ancestor {
                primary.push((true, meter));
            } else {
                secondary.push((false, meter));
            }
        }
    }

    if !any_enum_ok && !endpoints.is_empty() {
        return None;
    }
    if !primary.is_empty() {
        Some(primary)
    } else {
        Some(secondary)
    }
}

fn read_max_peak(meters: &[(bool, IAudioMeterInformation)]) -> Result<f32, ()> {
    let mut peak = 0.0f32;
    let mut any_ok = false;
    for (_, meter) in meters {
        let v = unsafe { meter.GetPeakValue() };
        match v {
            Ok(p) => {
                any_ok = true;
                if p.is_finite() && p > peak {
                    peak = p;
                }
            }
            Err(_) => return Err(()),
        }
    }
    if meters.is_empty() || any_ok {
        Ok(peak.clamp(0.0, 1.0))
    } else {
        Err(())
    }
}

fn elapsed_at_least(last: Option<Instant>, now: Instant, interval: Duration) -> bool {
    last.map(|t| now.saturating_duration_since(t) >= interval)
        .unwrap_or(true)
}

fn voice_meter_thread(
    level_bits: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    wake_hwnd: Arc<AtomicIsize>,
) {
    let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let need_uninit = com_hr.is_ok();

    {
        let ancestors = discover_ancestors();
        let mut pid_match_cache: HashMap<u32, bool> = HashMap::new();
        let mut dev_enum: Option<IMMDeviceEnumerator> = None;
        let mut endpoints: Vec<BoundEndpoint> = Vec::new();
        let mut meters: Vec<(bool, IAudioMeterInformation)> = Vec::new();
        let mut last_device_try: Option<Instant> = None;
        let mut last_bind_try: Option<Instant> = None;
        let mut last_scan: Option<Instant> = None;
        let mut last_tick = Instant::now();
        let mut last_wake_post: Option<Instant> = None;
        let mut smoothed = 0.0f32;
        let mut was_above_thresh = false;

        while !stop.load(Ordering::Acquire) {
            let now = Instant::now();
            let dt = now.saturating_duration_since(last_tick).as_secs_f32();
            last_tick = now;

            if dev_enum.is_none() && elapsed_at_least(last_device_try, now, DEVICE_RETRY_INTERVAL) {
                last_device_try = Some(now);
                dev_enum = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok() };
                endpoints.clear();
                meters.clear();
                last_bind_try = None;
                last_scan = None;
            }

            if endpoints.is_empty()
                && dev_enum.is_some()
                && elapsed_at_least(last_bind_try, now, DEVICE_RETRY_INTERVAL)
            {
                last_bind_try = Some(now);
                if let Some(ref de) = dev_enum {
                    endpoints = unsafe { bind_default_endpoints(de) };
                    meters.clear();
                    last_scan = None;
                }
            }

            let scan_interval = if smoothed > 0.01 {
                RESCAN_ACTIVE_INTERVAL
            } else if meters.is_empty() {
                RESCAN_EMPTY_INTERVAL
            } else {
                RESCAN_IDLE_INTERVAL
            };

            if !endpoints.is_empty() && elapsed_at_least(last_scan, now, scan_interval) {
                last_scan = Some(now);
                let unchanged = dev_enum
                    .as_ref()
                    .map(|de| unsafe { endpoint_ids_match(de, &endpoints) })
                    .unwrap_or(false);
                if !unchanged {
                    meters.clear();
                    endpoints = dev_enum
                        .as_ref()
                        .map(|de| unsafe { bind_default_endpoints(de) })
                        .unwrap_or_default();
                }
                if !endpoints.is_empty() {
                    match unsafe {
                        collect_matching_meters(&endpoints, &ancestors, &mut pid_match_cache)
                    } {
                        Some(list) => meters = list,
                        None => {
                            endpoints.clear();
                            meters.clear();
                            dev_enum = None;
                        }
                    }
                }
            }

            let raw_peak = if !meters.is_empty() {
                match read_max_peak(&meters) {
                    Ok(p) => p,
                    Err(()) => {
                        endpoints.clear();
                        meters.clear();
                        last_scan = None;
                        0.0
                    }
                }
            } else {
                0.0
            };

            let target = shape_peak(raw_peak);
            smoothed = smooth_level(smoothed, target, dt);
            level_bits.store(smoothed.to_bits(), Ordering::Release);

            let above = smoothed > VOICE_WAKE_THRESHOLD;
            if above
                && (!was_above_thresh
                    || elapsed_at_least(last_wake_post, now, WAKE_REPOST_INTERVAL))
            {
                let raw_hwnd = wake_hwnd.load(Ordering::Acquire);
                if raw_hwnd != 0 {
                    unsafe {
                        let _ = PostMessageW(
                            HWND(raw_hwnd as *mut c_void),
                            WM_VOICE_WAKE,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    last_wake_post = Some(now);
                }
            }
            was_above_thresh = above;

            let sleep_ms = if raw_peak > 0.01 || smoothed > 0.01 {
                POLL_ACTIVE_MS
            } else {
                POLL_IDLE_MS
            };
            thread::sleep(Duration::from_millis(sleep_ms));
        }
    }

    if need_uninit {
        unsafe {
            CoUninitialize();
        }
    }
    level_bits.store(0.0f32.to_bits(), Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exe_name_matching_filters_correctly() {
        assert!(is_target_exe_name("agy.exe"));
        assert!(is_target_exe_name("antigravity.exe"));
        assert!(is_target_exe_name("agy-voice.exe"));
        assert!(!is_target_exe_name("agy-skydive-mcp.exe"));
        assert!(!is_target_exe_name("explorer.exe"));
        assert!(!is_target_exe_name("chrome.exe"));
    }

    #[test]
    fn smooth_attack_faster_than_release() {
        let up = smooth_level(0.0, 1.0, 0.040);
        let down = 1.0 - smooth_level(1.0, 0.0, 0.040);
        assert!(up > 0.60 && up < 0.66, "attack 1-tau ~= 0.632, got {up}");
        assert!(down < 0.25, "release 40ms/180ms should decay slowly, got {down}");
        assert_eq!(smooth_level(0.0008, 0.0, 0.1), 0.0);
    }

    #[test]
    fn peak_shaping_gates_noise_floor() {
        assert_eq!(shape_peak(0.0), 0.0);
        assert_eq!(shape_peak(0.005), 0.0);
        assert_eq!(shape_peak(f32::NAN), 0.0);
        assert!(shape_peak(0.05) > VOICE_WAKE_THRESHOLD);
        assert!(shape_peak(1.0) <= 1.0);
    }
}
