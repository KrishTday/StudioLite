use crate::config::{AppConfig, AudioSourceKind, HotkeyBinding, HotkeysConfig};
use crate::encoder::EncoderController;
use crate::state::SharedRuntime;
use parking_lot::RwLock;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MsgWaitForMultipleObjects, PeekMessageW, MSG, PM_NOREMOVE, PM_REMOVE, QS_ALLINPUT,
    WM_APP, WM_HOTKEY, WM_QUIT,
};

const WM_RELOAD_HOTKEYS: u32 = WM_APP + 1;
const WM_QUIT_HOTKEYS: u32 = WM_APP + 2;

pub struct GlobalHotkeyThread {
    runtime: Arc<SharedRuntime>,
    handle: Option<JoinHandle<()>>,
}

impl GlobalHotkeyThread {
    pub fn spawn(
        config: Arc<RwLock<AppConfig>>,
        runtime: Arc<SharedRuntime>,
        encoder: Arc<EncoderController>,
    ) -> Self {
        let rt_clone = runtime.clone();
        let handle = thread::Builder::new()
            .name("kestrel-hotkeys".to_string())
            .spawn(move || {
                run_hotkey_loop(config, rt_clone, encoder);
            })
            .ok();

        Self { runtime, handle }
    }

    pub fn join(&mut self) {
        self.runtime.wake_hotkeys(true);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn run_hotkey_loop(
    config: Arc<RwLock<AppConfig>>,
    runtime: Arc<SharedRuntime>,
    encoder: Arc<EncoderController>,
) {
    // Force Win32 to create this thread's message queue before publishing our thread ID.
    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    let tid = unsafe { GetCurrentThreadId() };
    runtime.set_hotkey_thread_id(tid);

    let mut cached_rev = runtime.config_revision.load(Ordering::Relaxed);
    let mut bindings = config.read().hotkeys.clone();
    let mut registered = [false; 4];
    let mut prev_fallback = [false; 4];
    let mut has_fallback = register_all(&bindings, &mut registered);

    while !runtime.is_shutdown() {
        if !has_fallback {
            // Zero-CPU, zero-wakeup event-driven wait: sleeps in kernel until OS hotkey/config/quit!
            let res = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if res.0 <= 0 {
                break;
            }
            if handle_thread_msg(
                &msg,
                &config,
                &runtime,
                &encoder,
                &mut cached_rev,
                &mut bindings,
                &mut registered,
                &mut prev_fallback,
                &mut has_fallback,
            ) {
                break;
            }
        } else {
            // Fallback mode ONLY when another app already claimed one of the bindings.
            unsafe {
                let _ = MsgWaitForMultipleObjects(None, false, 50, QS_ALLINPUT);
            }
            let mut should_quit = false;
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if handle_thread_msg(
                    &msg,
                    &config,
                    &runtime,
                    &encoder,
                    &mut cached_rev,
                    &mut bindings,
                    &mut registered,
                    &mut prev_fallback,
                    &mut has_fallback,
                ) {
                    should_quit = true;
                    break;
                }
            }
            if should_quit || runtime.is_shutdown() {
                break;
            }
            let all = binding_array(&bindings);
            for i in 0..4 {
                if !registered[i] && all[i].vk != 0 {
                    let down = is_binding_pressed(all[i]);
                    if down && !prev_fallback[i] {
                        dispatch_hotkey_action(i, &config, &runtime, &encoder);
                    }
                    prev_fallback[i] = down;
                } else {
                    prev_fallback[i] = false;
                }
            }
        }
    }

    unregister_all(&mut registered);
    runtime.set_hotkey_thread_id(0);
}

#[allow(clippy::too_many_arguments)]
fn handle_thread_msg(
    msg: &MSG,
    config: &Arc<RwLock<AppConfig>>,
    runtime: &Arc<SharedRuntime>,
    encoder: &Arc<EncoderController>,
    cached_rev: &mut u64,
    bindings: &mut HotkeysConfig,
    registered: &mut [bool; 4],
    prev_fallback: &mut [bool; 4],
    has_fallback: &mut bool,
) -> bool {
    match msg.message {
        WM_QUIT | WM_QUIT_HOTKEYS => true,
        WM_RELOAD_HOTKEYS => {
            let rev = runtime.config_revision.load(Ordering::Relaxed);
            if rev != *cached_rev {
                let new_bindings = config.read().hotkeys.clone();
                if new_bindings != *bindings {
                    unregister_all(registered);
                    *bindings = new_bindings;
                    *prev_fallback = [false; 4];
                    *has_fallback = register_all(bindings, registered);
                }
                *cached_rev = rev;
            }
            false
        }
        WM_HOTKEY => {
            let id = msg.wParam.0;
            if (1..=4).contains(&id) {
                dispatch_hotkey_action(id - 1, config, runtime, encoder);
            }
            false
        }
        _ => false,
    }
}

fn binding_array(h: &HotkeysConfig) -> [&HotkeyBinding; 4] {
    [
        &h.toggle_recording,
        &h.toggle_replay_buffer,
        &h.save_replay,
        &h.toggle_mic_mute,
    ]
}

fn register_all(h: &HotkeysConfig, registered: &mut [bool; 4]) -> bool {
    let mut any_fallback = false;
    for (i, b) in binding_array(h).iter().enumerate() {
        if b.vk == 0 {
            registered[i] = false;
            continue;
        }
        let mut mods = MOD_NOREPEAT;
        if b.ctrl {
            mods |= MOD_CONTROL;
        }
        if b.shift {
            mods |= MOD_SHIFT;
        }
        if b.alt {
            mods |= MOD_ALT;
        }
        let ok = unsafe { RegisterHotKey(None, (i + 1) as i32, mods, b.vk) }.is_ok();
        registered[i] = ok;
        if !ok {
            log::warn!(
                "RegisterHotKey('{}') conflicted with another app — using fallback poll for this key",
                b.label
            );
            any_fallback = true;
        }
    }
    any_fallback
}

fn unregister_all(registered: &mut [bool; 4]) {
    for (i, flag) in registered.iter_mut().enumerate() {
        if *flag {
            unsafe {
                let _ = UnregisterHotKey(None, (i + 1) as i32);
            }
            *flag = false;
        }
    }
}

fn dispatch_hotkey_action(
    idx: usize,
    config: &Arc<RwLock<AppConfig>>,
    runtime: &Arc<SharedRuntime>,
    encoder: &Arc<EncoderController>,
) {
    match idx {
        0 => encoder.toggle_recording(),
        1 => encoder.toggle_replay_buffer(),
        2 => encoder.save_replay(),
        3 => {
            let mut cfg = config.write();
            let mut toggled_state = None;
            for src in &mut cfg.audio_sources {
                if matches!(src.kind, AudioSourceKind::Microphone { .. }) {
                    src.muted = !src.muted;
                    toggled_state = Some(src.muted);
                }
            }
            drop(cfg);
            if let Some(muted) = toggled_state {
                runtime.bump_config_revision();
                runtime.set_status(
                    if muted {
                        "Microphone muted (hotkey)"
                    } else {
                        "Microphone unmuted (hotkey)"
                    },
                    false,
                );
            }
        }
        _ => {}
    }
}

fn is_vk_down(vk: i32) -> bool {
    unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
}

fn is_binding_pressed(b: &HotkeyBinding) -> bool {
    if b.vk == 0 {
        return false;
    }
    if !is_vk_down(b.vk as i32) {
        return false;
    }
    let ctrl = is_vk_down(VK_CONTROL.0 as i32);
    let shift = is_vk_down(VK_SHIFT.0 as i32);
    let alt = is_vk_down(VK_MENU.0 as i32);
    ctrl == b.ctrl && shift == b.shift && alt == b.alt
}
