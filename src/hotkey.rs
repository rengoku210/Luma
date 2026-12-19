use crate::settings::Shortcut;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
            UnregisterHotKey, VK_CONTROL, VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_MENU,
            VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_SHIFT,
        },
        WindowsAndMessaging::{
            CallNextHookEx, HHOOK, KBDLLHOOKSTRUCT, SetWindowsHookExW, UnhookWindowsHookEx,
            WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
        },
    },
};

pub const MAX_HOLD_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldAction {
    None,
    StartListening,
    Finalize,
    Discard,
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldPhase {
    Idle,
    Listening { started_ms: u64 },
}

pub struct HoldTracker {
    shortcut: Shortcut,
    phase: HoldPhase,
}

impl HoldTracker {
    pub fn new(shortcut: Shortcut) -> Self {
        Self {
            shortcut,
            phase: HoldPhase::Idle,
        }
    }

    pub fn set_shortcut(&mut self, shortcut: Shortcut) {
        self.shortcut = shortcut;
    }

    #[cfg(test)]
    pub fn is_listening(&self) -> bool {
        matches!(self.phase, HoldPhase::Listening { .. })
    }

    pub fn reset(&mut self) {
        self.phase = HoldPhase::Idle;
    }

    pub fn on_key(
        &mut self,
        vk: u32,
        down: bool,
        mods: Modifiers,
        now_ms: u64,
    ) -> (HoldAction, bool) {
        match self.phase {
            HoldPhase::Idle => {
                if down && vk == self.shortcut.vk && mods_match(self.shortcut, mods) {
                    self.phase = HoldPhase::Listening { started_ms: now_ms };
                    (HoldAction::StartListening, true)
                } else {
                    (HoldAction::None, false)
                }
            }
            HoldPhase::Listening { .. } => {
                if down && vk == VK_ESCAPE as u32 {
                    self.phase = HoldPhase::Idle;
                    return (HoldAction::Discard, true);
                }
                if down && vk == self.shortcut.vk {
                    // Suppress OS key auto-repeat while held.
                    return (HoldAction::None, true);
                }
                if !down && is_chord_member(self.shortcut, vk) {
                    self.phase = HoldPhase::Idle;
                    return (HoldAction::Finalize, false);
                }
                (HoldAction::None, false)
            }
        }
    }

    pub fn on_tick(&mut self, now_ms: u64, chord_still_down: bool) -> HoldAction {
        let HoldPhase::Listening { started_ms } = self.phase else {
            return HoldAction::None;
        };
        if now_ms.saturating_sub(started_ms) >= MAX_HOLD_MS {
            self.phase = HoldPhase::Idle;
            return HoldAction::TimedOut;
        }
        if !chord_still_down {
            self.phase = HoldPhase::Idle;
            return HoldAction::Finalize;
        }
        HoldAction::None
    }
}

pub(crate) fn mods_match(s: Shortcut, m: Modifiers) -> bool {
    m.ctrl == s.ctrl && m.alt == s.alt && m.shift == s.shift
}

fn is_chord_member(s: Shortcut, vk: u32) -> bool {
    if vk == s.vk {
        return true;
    }
    (s.ctrl && is_ctrl_vk(vk)) || (s.alt && is_alt_vk(vk)) || (s.shift && is_shift_vk(vk))
}

fn is_ctrl_vk(vk: u32) -> bool {
    vk == VK_CONTROL as u32 || vk == VK_LCONTROL as u32 || vk == VK_RCONTROL as u32
}

fn is_alt_vk(vk: u32) -> bool {
    vk == VK_MENU as u32 || vk == VK_LMENU as u32 || vk == VK_RMENU as u32
}

fn is_shift_vk(vk: u32) -> bool {
    vk == VK_SHIFT as u32 || vk == VK_LSHIFT as u32 || vk == VK_RSHIFT as u32
}

pub fn probe_system_hotkey_conflict(s: Shortcut) -> Result<(), String> {
    s.validate_policy().map_err(str::to_string)?;
    let mut mods = MOD_NOREPEAT;
    if s.ctrl {
        mods |= MOD_CONTROL;
    }
    if s.alt {
        mods |= MOD_ALT;
    }
    if s.shift {
        mods |= MOD_SHIFT;
    }
    unsafe {
        let id = 0x4C55;
        if RegisterHotKey(std::ptr::null_mut(), id, mods, s.vk) == 0 {
            return Err("Shortcut is already registered by another application.".into());
        }
        UnregisterHotKey(std::ptr::null_mut(), id);
    }
    Ok(())
}

pub fn async_modifiers() -> Modifiers {
    unsafe {
        Modifiers {
            ctrl: (GetAsyncKeyState(VK_CONTROL as i32) as u16 & 0x8000) != 0,
            alt: (GetAsyncKeyState(VK_MENU as i32) as u16 & 0x8000) != 0,
            shift: (GetAsyncKeyState(VK_SHIFT as i32) as u16 & 0x8000) != 0,
        }
    }
}

pub fn async_chord_held(s: Shortcut) -> bool {
    unsafe {
        let key_down = (GetAsyncKeyState(s.vk as i32) as u16 & 0x8000) != 0;
        let m = async_modifiers();
        key_down && (!s.ctrl || m.ctrl) && (!s.alt || m.alt) && (!s.shift || m.shift)
    }
}

type HookCb = unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT;

static mut HOOK_TARGET: isize = 0;
static mut HOOK_HANDLE: HHOOK = std::ptr::null_mut();
static mut HOOK_KEY_MSG: u32 = 0;
static HOOK_LISTENING: AtomicBool = AtomicBool::new(false);
static HOOK_VK: AtomicU32 = AtomicU32::new(0x20);
static HOOK_MODS: AtomicU32 = AtomicU32::new(0b011);
static VOICE_VK: AtomicU32 = AtomicU32::new(0x56);
static VOICE_MODS: AtomicU32 = AtomicU32::new(0b011);

fn encode_mods(s: Shortcut) -> u32 {
    (u32::from(s.ctrl)) | (u32::from(s.alt) << 1) | (u32::from(s.shift) << 2)
}

pub fn sync_hook_shortcuts(ptt: Shortcut, voice: Shortcut, listening: bool) {
    HOOK_VK.store(ptt.vk, Ordering::Relaxed);
    HOOK_MODS.store(encode_mods(ptt), Ordering::Relaxed);
    VOICE_VK.store(voice.vk, Ordering::Relaxed);
    VOICE_MODS.store(encode_mods(voice), Ordering::Relaxed);
    HOOK_LISTENING.store(listening, Ordering::Relaxed);
}

pub fn sync_hook_state(shortcut: Shortcut, listening: bool) {
    HOOK_VK.store(shortcut.vk, Ordering::Relaxed);
    HOOK_MODS.store(encode_mods(shortcut), Ordering::Relaxed);
    HOOK_LISTENING.store(listening, Ordering::Relaxed);
}

pub fn install_ll_hook(target_hwnd: isize, key_msg: u32, shortcut: Shortcut) -> Result<(), String> {
    sync_hook_state(shortcut, false);
    unsafe {
        HOOK_TARGET = target_hwnd;
        HOOK_KEY_MSG = key_msg;
        let cb: HookCb = ll_keyboard_proc;
        let h = SetWindowsHookExW(WH_KEYBOARD_LL, Some(cb), std::ptr::null_mut(), 0);
        if h.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        HOOK_HANDLE = h;
        Ok(())
    }
}

pub fn uninstall_ll_hook() {
    HOOK_LISTENING.store(false, Ordering::Relaxed);
    unsafe {
        if !HOOK_HANDLE.is_null() {
            UnhookWindowsHookEx(HOOK_HANDLE);
            HOOK_HANDLE = std::ptr::null_mut();
        }
        HOOK_TARGET = 0;
    }
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 && HOOK_TARGET != 0 {
            let kb = &*(lparam as *const KBDLLHOOKSTRUCT);
            // Ignore synthetic keystrokes injected by SendInput.
            if (kb.flags & 0x10) == 0 {
                let msg = wparam as u32;
                let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
                let up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
                if down || up {
                    let target = HOOK_TARGET as windows_sys::Win32::Foundation::HWND;
                    let state = (kb.vkCode & 0xffff) | if down { 1 << 16 } else { 0 };
                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                        target,
                        HOOK_KEY_MSG,
                        state as usize,
                        0,
                    );
                    let hk_vk = HOOK_VK.load(Ordering::Relaxed);
                    let hk_mods = HOOK_MODS.load(Ordering::Relaxed);
                    let listening = HOOK_LISTENING.load(Ordering::Relaxed);
                    if listening {
                        if down && (kb.vkCode == VK_ESCAPE as u32 || kb.vkCode == hk_vk) {
                            return 1;
                        }
                    } else if down {
                        let cur = async_modifiers();
                        let cur_bits = u32::from(cur.ctrl)
                            | (u32::from(cur.alt) << 1)
                            | (u32::from(cur.shift) << 2);
                        if kb.vkCode == hk_vk && cur_bits == hk_mods {
                            HOOK_LISTENING.store(true, Ordering::Relaxed);
                            return 1;
                        }
                        if kb.vkCode == VOICE_VK.load(Ordering::Relaxed)
                            && cur_bits == VOICE_MODS.load(Ordering::Relaxed)
                        {
                            return 1;
                        }
                    }
                }
            }
        }
        CallNextHookEx(HOOK_HANDLE, code, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord() -> Shortcut {
        Shortcut::parse("Ctrl+Alt+Space").unwrap()
    }

    fn mods(ctrl: bool, alt: bool, shift: bool) -> Modifiers {
        Modifiers { ctrl, alt, shift }
    }

    #[test]
    fn hold_suppresses_repeats_and_ignores_repeated_releases() {
        let mut h = HoldTracker::new(chord());
        assert_eq!(
            h.on_key(0x20, true, mods(true, true, false), 100),
            (HoldAction::StartListening, true)
        );
        // Key repeat while held
        assert_eq!(
            h.on_key(0x20, true, mods(true, true, false), 200),
            (HoldAction::None, true)
        );
        // First release finalizes once
        assert_eq!(
            h.on_key(0x20, false, mods(true, true, false), 500),
            (HoldAction::Finalize, false)
        );
        // Repeated releases of Space or Alt/Ctrl do nothing
        assert_eq!(
            h.on_key(0x20, false, mods(true, true, false), 510),
            (HoldAction::None, false)
        );
        assert_eq!(
            h.on_key(VK_MENU as u32, false, mods(true, false, false), 520),
            (HoldAction::None, false)
        );
    }

    #[test]
    fn esc_discards_only_when_listening() {
        let mut h = HoldTracker::new(chord());
        assert_eq!(
            h.on_key(VK_ESCAPE as u32, true, mods(false, false, false), 50),
            (HoldAction::None, false)
        );
        h.on_key(0x20, true, mods(true, true, false), 100);
        assert_eq!(
            h.on_key(VK_ESCAPE as u32, true, mods(false, false, false), 250),
            (HoldAction::Discard, true)
        );
        assert!(!h.is_listening());
    }

    #[test]
    fn stuck_key_timeout_and_lost_keyup_recover() {
        let mut h = HoldTracker::new(chord());
        h.on_key(0x20, true, mods(true, true, false), 1000);
        assert_eq!(h.on_tick(2000, true), HoldAction::None);
        assert_eq!(h.on_tick(1000 + MAX_HOLD_MS, true), HoldAction::TimedOut);
        assert!(!h.is_listening());

        h.on_key(0x20, true, mods(true, true, false), 5000);
        assert_eq!(h.on_tick(5200, false), HoldAction::Finalize);
        assert!(!h.is_listening());
    }
}
