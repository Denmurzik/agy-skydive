use crate::state::{AbortReason, AppState};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Instant;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

const DOUBLE_ESC_WINDOW_MS: u64 = 800;
pub(crate) const SKYD_EXTRA_INFO: usize = 0x534B_5944; // 'SKYD'

static START_INSTANT: OnceLock<Instant> = OnceLock::new();
static LAST_ESC_MS: AtomicU64 = AtomicU64::new(0); // 0 = no prior Esc; stored as elapsed_ms + 1
static ESC_HELD: AtomicBool = AtomicBool::new(false);
static HOOKS_STARTED: AtomicBool = AtomicBool::new(false);
static GLOBAL_STATE: OnceLock<Arc<AppState>> = OnceLock::new();

struct HookGuard(Option<HHOOK>);

impl Drop for HookGuard {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            if !h.is_invalid() {
                unsafe {
                    let _ = UnhookWindowsHookEx(h);
                }
            }
        }
    }
}

fn monotonic_ms_nonzero() -> u64 {
    let base = START_INSTANT.get_or_init(Instant::now);
    (base.elapsed().as_millis() as u64).saturating_add(1)
}

pub(crate) fn evaluate_esc_press(prev_nonzero: u64, now_nonzero: u64, was_held: bool) -> (bool, u64) {
    if was_held {
        return (false, prev_nonzero);
    }
    if prev_nonzero > 0 && now_nonzero >= prev_nonzero && (now_nonzero - prev_nonzero) <= DOUBLE_ESC_WINDOW_MS {
        (true, 0)
    } else {
        (false, now_nonzero)
    }
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let msg = wparam.0 as u32;
        if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN || msg == WM_KEYUP || msg == WM_SYSKEYUP {
            let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            // Ignore injected events (LLKHF_INJECTED = 0x10)
            let is_injected = (kb.flags.0 & 0x10) != 0;
            if !is_injected && kb.vkCode == VK_ESCAPE.0 as u32 {
                if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                    ESC_HELD.store(false, Ordering::SeqCst);
                } else {
                    let was_held = ESC_HELD.swap(true, Ordering::SeqCst);
                    if !was_held {
                        let now = monotonic_ms_nonzero();
                        let prev = LAST_ESC_MS.load(Ordering::SeqCst);
                        let (triggered, next_prev) = evaluate_esc_press(prev, now, false);
                        LAST_ESC_MS.store(next_prev, Ordering::SeqCst);
                        if triggered {
                            if let Some(state) = GLOBAL_STATE.get() {
                                state.trigger_abort_reason(AbortReason::UserEsc);
                            }
                        }
                    }
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

pub fn spawn_input_safety_hooks(state: Arc<AppState>) {
    let _ = START_INSTANT.get_or_init(Instant::now);
    let _ = GLOBAL_STATE.set(state);
    if HOOKS_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }

    let spawned = thread::Builder::new()
        .name("skydive-input-hooks".into())
        .spawn(|| unsafe {
            let kb_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0).ok();
            let _kb_guard = HookGuard(kb_hook);
            if _kb_guard.0.is_none() {
                HOOKS_STARTED.store(false, Ordering::SeqCst);
                return;
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
    if spawned.is_err() {
        HOOKS_STARTED.store(false, Ordering::SeqCst);
    }
}

#[allow(dead_code)]
pub fn spawn_esc_kill_switch(state: Arc<AppState>) {
    spawn_input_safety_hooks(state);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_esc_triggers_user_esc_abort() {
        let st = AppState::new();
        st.begin_act();
        let (t1, next) = evaluate_esc_press(0, 100, false);
        assert!(!t1);
        let (t_repeat, next_repeat) = evaluate_esc_press(next, 150, true);
        assert!(!t_repeat);
        assert_eq!(next_repeat, next);
        let (t2, next2) = evaluate_esc_press(next_repeat, 500, false);
        assert!(t2);
        assert_eq!(next2, 0);
        st.trigger_abort_reason(AbortReason::UserEsc);
        assert!(st.is_aborted());
        assert_eq!(st.abort_reason(), AbortReason::UserEsc);
    }
}
