use crate::{
    audio::{self, Recorder},
    cred,
    gemini::{self, GeminiError, SessionBudget},
    hotkey::{self, HoldAction, HoldTracker},
    insertion::{self, InsertionPlan, PreviewReason, TargetSnapshot},
    intent::{self, App, Intent, VoiceInput},
    platform::{self, Windows, wide},
    request::{Request, Status},
    settings::{Settings, Shortcut},
    speech::{self, SpeechCapabilities},
    sprite,
    tts::TtsHandle,
    wake::{self, MicStatus, VoiceCapture, WakeHandle},
};
use std::{
    cell::{RefCell, RefMut},
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{
        LibraryLoader::GetModuleHandleW, RemoteDesktop::*, SystemInformation::GetTickCount64,
        Threading::*,
    },
    UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};

const TRAY: u32 = WM_APP + 1;
const REVEAL: u32 = WM_APP + 2;
const HOTKEY_MSG: u32 = WM_APP + 3;
const TRANSCRIPT_DONE: u32 = WM_APP + 4;
const WAKE_DETECTED: u32 = WM_APP + 5;
const VOICE_DONE: u32 = WM_APP + 6;
const TTS_DONE: u32 = WM_APP + 7;
const WAKE_ERROR: u32 = WM_APP + 8;
const GEMINI_DONE: u32 = WM_APP + 9;
const BLINK: usize = 1;
const VERIFY: usize = 2;
const STUCK_KEY: usize = 3;
const COMMAND: usize = 10;
const HIDE: usize = 11;
const NOTEPAD: usize = 12;
const BRAVE: usize = 13;
const QUIT: usize = 14;
const SETTINGS_MENU: usize = 15;
const VOICE_CMD: usize = 16;
const TOGGLE_WAKE: usize = 17;
const TOGGLE_MUTE: usize = 18;
const SEND: usize = 20;
const CANCEL: usize = 21;
const CMD_VOICE: usize = 22;
const PREVIEW_COPY: usize = 40;
const PREVIEW_INSERT: usize = 41;
const PREVIEW_DISCARD: usize = 42;
const SETTINGS_SAVE: usize = 50;
const SETTINGS_CANCEL: usize = 51;
const SETTINGS_WAKE_CHK: usize = 52;
const SETTINGS_MUTE_CHK: usize = 53;
const SETTINGS_TTS_CHK: usize = 54;
const SETTINGS_VOICE_HK_EDIT: usize = 55;
const SETTINGS_ALIAS_EDIT: usize = 56;
const SETTINGS_ALIAS_PICK: usize = 57;
const SETTINGS_ALIAS_REMOVE: usize = 58;
const SETTINGS_ALIAS_LIST: usize = 59;
const SETTINGS_CLOUD_CHK: usize = 60;
const SETTINGS_KEY_EDIT: usize = 61;
const SETTINGS_KEY_SAVE: usize = 62;
const SETTINGS_KEY_CLEAR: usize = 63;
const SETTINGS_MODEL_EDIT: usize = 64;
const SCALE: i32 = 3;
const SIZE: i32 = 48 * SCALE;

const BS_AUTOCHECKBOX_U32: u32 = 0x0003;
const ES_PASSWORD_U32: u32 = 0x0020;
const BM_GETCHECK_U32: u32 = 0x00F0;
const BM_SETCHECK_U32: u32 = 0x00F1;
const LBS_NOTIFY_U32: u32 = 0x0001;
const LB_ADDSTRING_U32: u32 = 0x0180;
const LB_RESETCONTENT_U32: u32 = 0x0184;
const LB_GETCURSEL_U32: u32 = 0x0188;
const LB_GETTEXT_U32: u32 = 0x0189;
const LB_GETTEXTLEN_U32: u32 = 0x018A;

struct TranscriptJob {
    target: TargetSnapshot,
    result: Result<String, String>,
}

struct GeminiJob {
    query: String,
    spoken: bool,
    result: Result<String, GeminiError>,
}

struct State {
    pet: HWND,
    command: HWND,
    edit: HWND,
    response: HWND,
    cmd_voice_btn: HWND,
    preview: HWND,
    preview_reason: HWND,
    preview_edit: HWND,
    preview_insert_btn: HWND,
    settings_win: HWND,
    settings_shortcut_edit: HWND,
    settings_voice_edit: HWND,
    settings_wake_chk: HWND,
    settings_mute_chk: HWND,
    settings_tts_chk: HWND,
    settings_alias_edit: HWND,
    settings_alias_list: HWND,
    settings_cloud_chk: HWND,
    settings_key_status: HWND,
    settings_key_edit: HWND,
    settings_model_edit: HWND,
    settings_mic_status: HWND,
    settings_status: HWND,
    blink: bool,
    listening: bool,
    hidden: bool,
    locked: bool,
    dragging: Option<POINT>,
    request: Option<Request>,
    speak_pending_request: bool,
    started: Instant,
    next_id: u64,
    taskbar_message: u32,
    settings: Settings,
    hold: HoldTracker,
    recorder: Option<Recorder>,
    captured_target: Option<TargetSnapshot>,
    pending_transcript: Option<TargetSnapshot>,
    speech_caps: SpeechCapabilities,
    tts: TtsHandle,
    wake: WakeHandle,
    voice_capture: Option<VoiceCapture>,
    voice_gen: u64,
    gemini_budget: SessionBudget,
    gemini_gen: u64,
    gemini_cancel: Option<Arc<AtomicBool>>,
}
impl State {
    fn new(settings: Settings, speech_caps: SpeechCapabilities) -> Self {
        let hold = HoldTracker::new(settings.ptt_shortcut);
        let tts = TtsHandle::spawn(0, 0);
        let wake = WakeHandle::spawn(0, 0, 0, tts.state.clone());
        Self {
            pet: null_mut(),
            command: null_mut(),
            edit: null_mut(),
            response: null_mut(),
            cmd_voice_btn: null_mut(),
            preview: null_mut(),
            preview_reason: null_mut(),
            preview_edit: null_mut(),
            preview_insert_btn: null_mut(),
            settings_win: null_mut(),
            settings_shortcut_edit: null_mut(),
            settings_voice_edit: null_mut(),
            settings_wake_chk: null_mut(),
            settings_mute_chk: null_mut(),
            settings_tts_chk: null_mut(),
            settings_alias_edit: null_mut(),
            settings_alias_list: null_mut(),
            settings_cloud_chk: null_mut(),
            settings_key_status: null_mut(),
            settings_key_edit: null_mut(),
            settings_model_edit: null_mut(),
            settings_mic_status: null_mut(),
            settings_status: null_mut(),
            blink: false,
            listening: false,
            hidden: false,
            locked: false,
            dragging: None,
            request: None,
            speak_pending_request: false,
            started: Instant::now(),
            next_id: 1,
            taskbar_message: 0,
            settings,
            hold,
            recorder: None,
            captured_target: None,
            pending_transcript: None,
            speech_caps,
            tts,
            wake,
            voice_capture: None,
            voice_gen: 0,
            gemini_budget: SessionBudget::new(),
            gemini_gen: 0,
            gemini_cancel: None,
        }
    }
}
// Windows can reenter callbacks during modal menus and control messages.
// Skip nested state work rather than aliasing a mutable Rust reference.
unsafe fn state(hwnd: HWND) -> Option<RefMut<'static, State>> {
    unsafe {
        (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<State>)
            .as_ref()?
            .try_borrow_mut()
            .ok()
    }
}
pub fn run() -> Result<(), String> {
    unsafe {
        // Include the user name in the session-local mutex to isolate users.
        let identity = std::env::var("USERNAME").unwrap_or_else(|_| "local".into());
        let mutex = CreateMutexW(
            null(),
            0,
            wide(&format!("Local\\Luma.0.1.{identity}")).as_ptr(),
        );
        if mutex.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let already = GetLastError() == ERROR_ALREADY_EXISTS;
        if already {
            let existing = FindWindowW(wide("Luma.Sprite.1").as_ptr(), null());
            if !existing.is_null() {
                PostMessageW(existing, REVEAL, 0, 0);
            }
            CloseHandle(mutex);
            return Ok(());
        }
        let result = run_windows();
        CloseHandle(mutex);
        result
    }
}
struct ChildRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

fn register_class(
    instance: HMODULE,
    name: &str,
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    background: HBRUSH,
) -> Result<(), String> {
    unsafe {
        let class_name = wide(name);
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(proc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: background,
            lpszClassName: class_name.as_ptr(),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&class) == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }
}

unsafe fn run_windows() -> Result<(), String> {
    unsafe {
        SetProcessDPIAware();
        let instance = GetModuleHandleW(null());
        register_class(instance, "Luma.Sprite.1", pet_proc, null_mut())?;
        register_class(
            instance,
            "Luma.Command.1",
            command_proc,
            (COLOR_WINDOW + 1) as HBRUSH,
        )?;
        register_class(
            instance,
            "Luma.Preview.1",
            preview_proc,
            (COLOR_WINDOW + 1) as HBRUSH,
        )?;
        register_class(
            instance,
            "Luma.Settings.1",
            settings_proc,
            (COLOR_WINDOW + 1) as HBRUSH,
        )?;
        let settings = Settings::load();
        let speech_caps = speech::probe_capabilities();
        let storage = Box::new(RefCell::new(State::new(settings, speech_caps)));
        let pointer = Box::into_raw(storage);
        let mut state = (*pointer).borrow_mut();
        let mut work: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0);
        state.pet = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            wide("Luma.Sprite.1").as_ptr(),
            wide("Luma").as_ptr(),
            WS_POPUP,
            work.right - SIZE - 36,
            work.bottom - SIZE - 16,
            SIZE,
            SIZE,
            null_mut(),
            null_mut(),
            instance,
            pointer.cast(),
        );
        if state.pet.is_null() {
            drop(Box::from_raw(pointer));
            return Err(std::io::Error::last_os_error().to_string());
        }
        SetLayeredWindowAttributes(state.pet, 0xff00ff, 255, LWA_COLORKEY);
        state.command = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            wide("Luma.Command.1").as_ptr(),
            wide("Luma · commands").as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            540,
            240,
            null_mut(),
            null_mut(),
            instance,
            pointer.cast(),
        );
        if state.command.is_null() {
            DestroyWindow(state.pet);
            drop(Box::from_raw(pointer));
            return Err(std::io::Error::last_os_error().to_string());
        }
        let label = child(
            state.command,
            "STATIC",
            "A small request. One useful thing.",
            0,
            ChildRect {
                x: 16,
                y: 14,
                w: 480,
                h: 24,
            },
            0,
        );
        state.edit = child(
            state.command,
            "EDIT",
            "",
            WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP,
            ChildRect {
                x: 16,
                y: 45,
                w: 490,
                h: 28,
            },
            30,
        );
        SendMessageW(state.edit, 0x00c5, 512, 0); // EM_SETLIMITTEXT
        let send = child(
            state.command,
            "BUTTON",
            "Send",
            WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            ChildRect {
                x: 16,
                y: 83,
                w: 90,
                h: 30,
            },
            SEND,
        );
        let cancel = child(
            state.command,
            "BUTTON",
            "Cancel",
            WS_TABSTOP,
            ChildRect {
                x: 116,
                y: 83,
                w: 90,
                h: 30,
            },
            CANCEL,
        );
        state.cmd_voice_btn = child(
            state.command,
            "BUTTON",
            "Voice",
            WS_TABSTOP,
            ChildRect {
                x: 216,
                y: 83,
                w: 90,
                h: 30,
            },
            CMD_VOICE,
        );
        state.response = child(
            state.command,
            "STATIC",
            "Try: What time is it? Open Notepad. Open Brave.\nOpen YouTube in Brave.",
            0,
            ChildRect {
                x: 16,
                y: 126,
                w: 490,
                h: 65,
            },
            0,
        );
        for hwnd in [
            label,
            state.edit,
            send,
            cancel,
            state.cmd_voice_btn,
            state.response,
        ] {
            SendMessageW(
                hwnd,
                WM_SETFONT,
                GetStockObject(DEFAULT_GUI_FONT) as usize,
                1,
            );
        }
        state.tts = TtsHandle::spawn(state.pet as isize, TTS_DONE);
        state.wake = WakeHandle::spawn(
            state.pet as isize,
            WAKE_DETECTED,
            WAKE_ERROR,
            state.tts.state.clone(),
        );
        create_preview_window(instance, pointer, &mut state)?;
        create_settings_window(instance, pointer, &mut state)?;
        state.taskbar_message = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        tray(state.pet, NIM_ADD, "Luma · right-click for commands");
        WTSRegisterSessionNotification(state.pet, NOTIFY_FOR_THIS_SESSION);
        let _ =
            hotkey::install_ll_hook(state.pet as isize, HOTKEY_MSG, state.settings.ptt_shortcut);
        sync_audio_and_ui(&state);
        ShowWindow(state.pet, SW_SHOWNOACTIVATE);
        SetTimer(state.pet, BLINK, 4600, None);
        let command = state.command;
        let edit = state.edit;
        let preview = state.preview;
        let settings_win = state.settings_win;
        let settings_edit = state.settings_shortcut_edit;
        drop(state);
        let mut msg: MSG = std::mem::zeroed();
        loop {
            let result = GetMessageW(&mut msg, null_mut(), 0, 0);
            if result <= 0 {
                break;
            }
            if msg.message == WM_KEYDOWN && (msg.hwnd == edit || msg.hwnd == command) {
                if msg.wParam == VK_RETURN as usize {
                    PostMessageW(command, WM_COMMAND, SEND, 0);
                    continue;
                }
                if msg.wParam == VK_ESCAPE as usize {
                    let active = (*pointer).try_borrow().ok().is_some_and(|s| {
                        s.request
                            .as_ref()
                            .is_some_and(|r| r.status == Status::Dispatched)
                    });
                    if active {
                        PostMessageW(command, WM_COMMAND, CANCEL, 0);
                    } else {
                        ShowWindow(command, SW_HIDE);
                    }
                    continue;
                }
            }
            if msg.message == WM_KEYDOWN
                && msg.wParam == VK_ESCAPE as usize
                && (msg.hwnd == preview || IsChild(preview, msg.hwnd) != 0)
            {
                PostMessageW(preview, WM_COMMAND, PREVIEW_DISCARD, 0);
                continue;
            }
            if msg.message == WM_KEYDOWN && (msg.hwnd == settings_edit || msg.hwnd == settings_win)
            {
                if msg.wParam == VK_RETURN as usize {
                    PostMessageW(settings_win, WM_COMMAND, SETTINGS_SAVE, 0);
                    continue;
                }
                if msg.wParam == VK_ESCAPE as usize {
                    ShowWindow(settings_win, SW_HIDE);
                    continue;
                }
            }
            if IsWindowVisible(command) != 0 && IsDialogMessageW(command, &msg) != 0 {
                continue;
            }
            if IsWindowVisible(preview) != 0 && IsDialogMessageW(preview, &msg) != 0 {
                continue;
            }
            if IsWindowVisible(settings_win) != 0 && IsDialogMessageW(settings_win, &msg) != 0 {
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        hotkey::uninstall_ll_hook();
        if IsWindow(command) != 0 {
            DestroyWindow(command);
        }
        if IsWindow(preview) != 0 {
            DestroyWindow(preview);
        }
        if IsWindow(settings_win) != 0 {
            DestroyWindow(settings_win);
        }
        drop(Box::from_raw(pointer));
        Ok(())
    }
}
unsafe fn create_preview_window(
    instance: HMODULE,
    pointer: *mut RefCell<State>,
    state: &mut State,
) -> Result<(), String> {
    unsafe {
        state.preview = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            wide("Luma.Preview.1").as_ptr(),
            wide("Luma · dictation preview").as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            520,
            260,
            null_mut(),
            null_mut(),
            instance,
            pointer.cast(),
        );
        if state.preview.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        state.preview_reason = child(
            state.preview,
            "STATIC",
            "Review dictated text before inserting.",
            0,
            ChildRect {
                x: 16,
                y: 12,
                w: 472,
                h: 22,
            },
            0,
        );
        state.preview_edit = child(
            state.preview,
            "EDIT",
            "",
            WS_BORDER | WS_VSCROLL | ES_MULTILINE as u32 | ES_AUTOVSCROLL as u32 | WS_TABSTOP,
            ChildRect {
                x: 16,
                y: 40,
                w: 472,
                h: 124,
            },
            31,
        );
        let copy_btn = child(
            state.preview,
            "BUTTON",
            "Copy",
            WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            ChildRect {
                x: 16,
                y: 176,
                w: 96,
                h: 30,
            },
            PREVIEW_COPY,
        );
        state.preview_insert_btn = child(
            state.preview,
            "BUTTON",
            "Insert",
            WS_TABSTOP,
            ChildRect {
                x: 122,
                y: 176,
                w: 96,
                h: 30,
            },
            PREVIEW_INSERT,
        );
        let discard_btn = child(
            state.preview,
            "BUTTON",
            "Discard",
            WS_TABSTOP,
            ChildRect {
                x: 228,
                y: 176,
                w: 96,
                h: 30,
            },
            PREVIEW_DISCARD,
        );
        for hwnd in [
            state.preview_reason,
            state.preview_edit,
            copy_btn,
            state.preview_insert_btn,
            discard_btn,
        ] {
            SendMessageW(
                hwnd,
                WM_SETFONT,
                GetStockObject(DEFAULT_GUI_FONT) as usize,
                1,
            );
        }
        Ok(())
    }
}
unsafe fn create_settings_window(
    instance: HMODULE,
    pointer: *mut RefCell<State>,
    state: &mut State,
) -> Result<(), String> {
    unsafe {
        state.settings_win = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            wide("Luma.Settings.1").as_ptr(),
            wide("Luma · settings").as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            520,
            575,
            null_mut(),
            null_mut(),
            instance,
            pointer.cast(),
        );
        if state.settings_win.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let speech_lbl = child(
            state.settings_win,
            "STATIC",
            &state.speech_caps.detail,
            0,
            ChildRect {
                x: 16,
                y: 12,
                w: 472,
                h: 20,
            },
            0,
        );
        state.settings_mic_status = child(
            state.settings_win,
            "STATIC",
            "",
            0,
            ChildRect {
                x: 16,
                y: 34,
                w: 472,
                h: 20,
            },
            0,
        );
        let hk_lbl = child(
            state.settings_win,
            "STATIC",
            "Push-to-talk dictation shortcut (hold, Esc discards):",
            0,
            ChildRect {
                x: 16,
                y: 60,
                w: 270,
                h: 20,
            },
            0,
        );
        state.settings_shortcut_edit = child(
            state.settings_win,
            "EDIT",
            &state.settings.ptt_shortcut.format(),
            WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP,
            ChildRect {
                x: 16,
                y: 82,
                w: 226,
                h: 26,
            },
            32,
        );
        let voice_lbl = child(
            state.settings_win,
            "STATIC",
            "Voice command trigger shortcut:",
            0,
            ChildRect {
                x: 262,
                y: 60,
                w: 226,
                h: 20,
            },
            0,
        );
        state.settings_voice_edit = child(
            state.settings_win,
            "EDIT",
            &state.settings.voice_shortcut.format(),
            WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP,
            ChildRect {
                x: 262,
                y: 82,
                w: 226,
                h: 26,
            },
            SETTINGS_VOICE_HK_EDIT,
        );
        state.settings_wake_chk = child(
            state.settings_win,
            "BUTTON",
            "Enable \"Hey Futaba\" wake phrase (opt-in, local RAM buffer only)",
            BS_AUTOCHECKBOX_U32 | WS_TABSTOP,
            ChildRect {
                x: 16,
                y: 118,
                w: 472,
                h: 22,
            },
            SETTINGS_WAKE_CHK,
        );
        state.settings_mute_chk = child(
            state.settings_win,
            "BUTTON",
            "Hard mute microphone (disables wake and voice capture)",
            BS_AUTOCHECKBOX_U32 | WS_TABSTOP,
            ChildRect {
                x: 16,
                y: 144,
                w: 472,
                h: 22,
            },
            SETTINGS_MUTE_CHK,
        );
        state.settings_tts_chk = child(
            state.settings_win,
            "BUTTON",
            "Speak local voice replies aloud (Windows TTS)",
            BS_AUTOCHECKBOX_U32 | WS_TABSTOP,
            ChildRect {
                x: 16,
                y: 170,
                w: 472,
                h: 22,
            },
            SETTINGS_TTS_CHK,
        );
        let alias_lbl = child(
            state.settings_win,
            "STATIC",
            "Custom app aliases (alias name, then Pick .exe…):",
            0,
            ChildRect {
                x: 16,
                y: 202,
                w: 472,
                h: 20,
            },
            0,
        );
        state.settings_alias_edit = child(
            state.settings_win,
            "EDIT",
            "",
            WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP,
            ChildRect {
                x: 16,
                y: 224,
                w: 226,
                h: 26,
            },
            SETTINGS_ALIAS_EDIT,
        );
        let pick_btn = child(
            state.settings_win,
            "BUTTON",
            "Pick .exe…",
            WS_TABSTOP,
            ChildRect {
                x: 252,
                y: 224,
                w: 110,
                h: 26,
            },
            SETTINGS_ALIAS_PICK,
        );
        let rem_btn = child(
            state.settings_win,
            "BUTTON",
            "Remove",
            WS_TABSTOP,
            ChildRect {
                x: 372,
                y: 224,
                w: 116,
                h: 26,
            },
            SETTINGS_ALIAS_REMOVE,
        );
        state.settings_alias_list = child(
            state.settings_win,
            "LISTBOX",
            "",
            WS_BORDER | WS_VSCROLL | LBS_NOTIFY_U32 | WS_TABSTOP,
            ChildRect {
                x: 16,
                y: 258,
                w: 472,
                h: 64,
            },
            SETTINGS_ALIAS_LIST,
        );
        state.settings_cloud_chk = child(
            state.settings_win,
            "BUTTON",
            "Allow Gemini Live cloud conversation (explicit prompts only)",
            BS_AUTOCHECKBOX_U32 | WS_TABSTOP,
            ChildRect {
                x: 16,
                y: 332,
                w: 472,
                h: 22,
            },
            SETTINGS_CLOUD_CHK,
        );
        state.settings_key_status = child(
            state.settings_win,
            "STATIC",
            cred::key_source().label(),
            0,
            ChildRect {
                x: 16,
                y: 358,
                w: 472,
                h: 18,
            },
            0,
        );
        state.settings_key_edit = child(
            state.settings_win,
            "EDIT",
            "",
            WS_BORDER | ES_AUTOHSCROLL as u32 | ES_PASSWORD_U32 | WS_TABSTOP,
            ChildRect {
                x: 16,
                y: 380,
                w: 244,
                h: 26,
            },
            SETTINGS_KEY_EDIT,
        );
        let key_save_btn = child(
            state.settings_win,
            "BUTTON",
            "Save Key",
            WS_TABSTOP,
            ChildRect {
                x: 268,
                y: 380,
                w: 106,
                h: 26,
            },
            SETTINGS_KEY_SAVE,
        );
        let key_clear_btn = child(
            state.settings_win,
            "BUTTON",
            "Clear Key",
            WS_TABSTOP,
            ChildRect {
                x: 382,
                y: 380,
                w: 106,
                h: 26,
            },
            SETTINGS_KEY_CLEAR,
        );
        let model_lbl = child(
            state.settings_win,
            "STATIC",
            "Gemini model:",
            0,
            ChildRect {
                x: 16,
                y: 416,
                w: 104,
                h: 20,
            },
            0,
        );
        state.settings_model_edit = child(
            state.settings_win,
            "EDIT",
            &state.settings.gemini_model,
            WS_BORDER | ES_AUTOHSCROLL as u32 | WS_TABSTOP,
            ChildRect {
                x: 124,
                y: 412,
                w: 364,
                h: 26,
            },
            SETTINGS_MODEL_EDIT,
        );
        let save_btn = child(
            state.settings_win,
            "BUTTON",
            "Save",
            WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            ChildRect {
                x: 16,
                y: 452,
                w: 96,
                h: 30,
            },
            SETTINGS_SAVE,
        );
        let close_btn = child(
            state.settings_win,
            "BUTTON",
            "Close",
            WS_TABSTOP,
            ChildRect {
                x: 122,
                y: 452,
                w: 96,
                h: 30,
            },
            SETTINGS_CANCEL,
        );
        state.settings_status = child(
            state.settings_win,
            "STATIC",
            "Example shortcuts: Ctrl+Alt+Space, Ctrl+Shift+Space, F9",
            0,
            ChildRect {
                x: 16,
                y: 492,
                w: 472,
                h: 32,
            },
            0,
        );
        for hwnd in [
            speech_lbl,
            state.settings_mic_status,
            hk_lbl,
            state.settings_shortcut_edit,
            voice_lbl,
            state.settings_voice_edit,
            state.settings_wake_chk,
            state.settings_mute_chk,
            state.settings_tts_chk,
            alias_lbl,
            state.settings_alias_edit,
            pick_btn,
            rem_btn,
            state.settings_alias_list,
            state.settings_cloud_chk,
            state.settings_key_status,
            state.settings_key_edit,
            key_save_btn,
            key_clear_btn,
            model_lbl,
            state.settings_model_edit,
            save_btn,
            close_btn,
            state.settings_status,
        ] {
            SendMessageW(
                hwnd,
                WM_SETFONT,
                GetStockObject(DEFAULT_GUI_FONT) as usize,
                1,
            );
        }
        refresh_settings_controls(state);
        Ok(())
    }
}
unsafe fn child(
    parent: HWND,
    class: &str,
    text: &str,
    style: u32,
    rect: ChildRect,
    id: usize,
) -> HWND {
    unsafe {
        CreateWindowExW(
            0,
            wide(class).as_ptr(),
            wide(text).as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            parent,
            id as HMENU,
            GetModuleHandleW(null()),
            null(),
        )
    }
}
unsafe fn attach(hwnd: HWND, lparam: LPARAM) {
    unsafe {
        let create = &*(lparam as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
    }
}
unsafe fn tray(hwnd: HWND, operation: u32, tip_text: &str) {
    unsafe {
        let mut data: NOTIFYICONDATAW = std::mem::zeroed();
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = TRAY;
        data.hIcon = LoadIconW(null_mut(), IDI_INFORMATION);
        let tip = wide(tip_text);
        let count = tip.len().min(data.szTip.len());
        data.szTip[..count].copy_from_slice(&tip[..count]);
        data.szTip[data.szTip.len() - 1] = 0;
        Shell_NotifyIconW(operation, &data);
    }
}
unsafe fn open_window_focus(win: HWND, focus_ctrl: HWND) {
    unsafe {
        ShowWindow(
            win,
            if IsIconic(win) != 0 {
                SW_RESTORE
            } else {
                SW_SHOW
            },
        );
        SetForegroundWindow(win);
        if !focus_ctrl.is_null() {
            SetFocus(focus_ctrl);
            SendMessageW(focus_ctrl, 0x00b1, 0, -1); // EM_SETSEL
        }
    }
}
unsafe fn open_command(s: &State) {
    unsafe {
        open_window_focus(s.command, s.edit);
    }
}
unsafe fn read_control_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let count = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..count.max(0) as usize])
    }
}
unsafe fn reply(s: &State, text: &str) {
    unsafe {
        SetWindowTextW(s.response, wide(text).as_ptr());
    }
}
unsafe fn current_mic_status(s: &State) -> MicStatus {
    if s.settings.mic_muted {
        MicStatus::Muted
    } else if s.listening {
        MicStatus::Dictating
    } else if s.voice_capture.is_some() {
        MicStatus::VoiceCommand
    } else if s.settings.wake_enabled {
        MicStatus::WakeListening
    } else {
        MicStatus::Off
    }
}

unsafe fn sync_audio_and_ui(s: &State) {
    unsafe {
        let busy = s.listening || s.voice_capture.is_some();
        s.wake
            .sync_state(s.settings.wake_enabled, s.settings.mic_muted, busy);
        hotkey::sync_hook_shortcuts(
            s.settings.ptt_shortcut,
            s.settings.voice_shortcut,
            s.listening,
        );
        let status = current_mic_status(s);
        let tip = match status {
            MicStatus::Dictating => "Luma · listening… (Esc to discard)".to_string(),
            MicStatus::VoiceCommand => "Luma · listening for voice command…".to_string(),
            MicStatus::Muted => "Luma · microphone muted".to_string(),
            MicStatus::WakeListening => "Luma · Hey Futaba wake active".to_string(),
            MicStatus::Off => "Luma · right-click for commands".to_string(),
        };
        if !s.pet.is_null() {
            tray(s.pet, NIM_MODIFY, &tip);
            InvalidateRect(s.pet, null(), 0);
        }
        if !s.settings_mic_status.is_null() {
            SetWindowTextW(
                s.settings_mic_status,
                wide(&format!("Mic status: {}", status.label())).as_ptr(),
            );
        }
    }
}

unsafe fn refresh_settings_controls(s: &State) {
    unsafe {
        SetWindowTextW(
            s.settings_shortcut_edit,
            wide(&s.settings.ptt_shortcut.format()).as_ptr(),
        );
        SetWindowTextW(
            s.settings_voice_edit,
            wide(&s.settings.voice_shortcut.format()).as_ptr(),
        );
        SendMessageW(
            s.settings_wake_chk,
            BM_SETCHECK_U32,
            usize::from(s.settings.wake_enabled),
            0,
        );
        SendMessageW(
            s.settings_mute_chk,
            BM_SETCHECK_U32,
            usize::from(s.settings.mic_muted),
            0,
        );
        SendMessageW(
            s.settings_tts_chk,
            BM_SETCHECK_U32,
            usize::from(s.settings.tts_enabled),
            0,
        );
        SendMessageW(s.settings_alias_list, LB_RESETCONTENT_U32, 0, 0);
        for app in &s.settings.custom_apps {
            let line = wide(&format!("{} -> {}", app.alias, app.path.display()));
            SendMessageW(
                s.settings_alias_list,
                LB_ADDSTRING_U32,
                0,
                line.as_ptr() as isize,
            );
        }
        SendMessageW(
            s.settings_cloud_chk,
            BM_SETCHECK_U32,
            usize::from(s.settings.cloud_disclosed),
            0,
        );
        SetWindowTextW(
            s.settings_key_status,
            wide(cred::key_source().label()).as_ptr(),
        );
        SetWindowTextW(
            s.settings_model_edit,
            wide(&s.settings.gemini_model).as_ptr(),
        );
    }
}

unsafe fn reveal_no_activate(s: &mut State) {
    unsafe {
        s.hidden = false;
        ShowWindow(s.pet, SW_SHOWNOACTIVATE);
        SetWindowPos(
            s.pet,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        if !s.locked {
            SetTimer(s.pet, BLINK, 4600, None);
        }
    }
}

unsafe fn speak_if_enabled(s: &State, text: &str) {
    unsafe {
        if s.settings.tts_enabled {
            s.tts.speak(text);
            InvalidateRect(s.pet, null(), 0);
        }
    }
}

unsafe fn cancel(s: &mut State) {
    unsafe {
        KillTimer(s.pet, VERIFY);
        s.speak_pending_request = false;
        if let Some(r) = &mut s.request {
            r.cancel();
        }
        if let Some(r) = &s.request {
            reply(s, &r.reply);
        }
    }
}

unsafe fn execute_parsed_intent(s: &mut State, intent: Intent, spoken: bool) {
    unsafe {
        let mut request = Request::new(s.next_id, intent);
        s.next_id += 1;
        request.start(&mut Windows);
        s.started = Instant::now();
        let line = format!("#{} · {}", request.id, request.reply);
        reply(s, &line);
        if request.status == Status::Dispatched {
            s.speak_pending_request = spoken;
            SetTimer(s.pet, VERIFY, 250, None);
        } else if spoken {
            s.speak_pending_request = false;
            speak_if_enabled(s, &request.reply);
        }
        s.request = Some(request);
    }
}

unsafe fn cancel_gemini(s: &mut State) {
    s.gemini_gen += 1;
    if let Some(flag) = s.gemini_cancel.take() {
        flag.store(true, Ordering::Release);
    }
}

unsafe fn ensure_cloud_consent(s: &mut State) -> bool {
    if s.settings.cloud_disclosed {
        return true;
    }
    unsafe {
        let msg = wide(
            "Luma uses Google's Gemini Live API to answer conversational questions.\n\n\
             Only your explicit prompt (never background room audio) is sent when invoked.\n\n\
             Allow Gemini cloud replies?",
        );
        let choice = MessageBoxW(
            s.pet,
            msg.as_ptr(),
            wide("Luma · Cloud Privacy Notice").as_ptr(),
            MB_YESNO | MB_ICONINFORMATION | MB_SETFOREGROUND,
        );
        if choice == IDYES {
            s.settings.cloud_disclosed = true;
            let _ = s.settings.save();
            refresh_settings_controls(s);
            true
        } else {
            false
        }
    }
}

unsafe fn start_gemini_turn(s: &mut State, question: String, spoken: bool) {
    unsafe {
        let Some((api_key, _)) = cred::load_api_key() else {
            let msg = "Gemini API key not configured. Add it in Settings or set GEMINI_API_KEY; local commands still work.";
            reply(s, msg);
            if spoken {
                speak_if_enabled(s, msg);
            }
            return;
        };
        if !ensure_cloud_consent(s) {
            let msg = "Gemini cloud replies stayed off. Local commands and dictation still work.";
            reply(s, msg);
            if spoken {
                speak_if_enabled(s, msg);
            }
            return;
        }
        if let Err(backoff_msg) = s.gemini_budget.check_can_send(Instant::now()) {
            reply(s, &backoff_msg);
            if spoken {
                speak_if_enabled(s, &backoff_msg);
            }
            return;
        }

        cancel_gemini(s);
        let my_gen = s.gemini_gen;
        let cancel_flag = Arc::new(AtomicBool::new(false));
        s.gemini_cancel = Some(Arc::clone(&cancel_flag));
        let model = s.settings.gemini_model.clone();
        let history = s.gemini_budget.snapshot_history();
        let pet_addr = s.pet as usize;

        reply(s, "Thinking…");
        std::thread::spawn(move || {
            let result = gemini::ask_turn(&api_key, &model, &history, &question, &cancel_flag);
            let job = Box::into_raw(Box::new(GeminiJob {
                query: question,
                spoken,
                result,
            }));
            PostMessageW(pet_addr as HWND, GEMINI_DONE, my_gen as usize, job as isize);
        });
    }
}

unsafe fn submit(s: &mut State) {
    unsafe {
        s.tts.stop_now();
        cancel_gemini(s);
        cancel(s);
        let raw = read_control_text(s.edit);
        if let Some(question) = intent::parse_chat_prompt(&raw) {
            start_gemini_turn(s, question, false);
            return;
        }
        match intent::parse_with_custom(&raw, &s.settings.custom_apps) {
            Ok(intent) => execute_parsed_intent(s, intent, false),
            Err(error) => reply(s, &error),
        }
    }
}

unsafe fn cancel_voice_command(s: &mut State) {
    unsafe {
        s.voice_gen += 1;
        if let Some(vc) = s.voice_capture.take() {
            vc.cancel();
        }
        sync_audio_and_ui(s);
    }
}

unsafe fn handle_voice_transcript(s: &mut State, raw_text: &str) {
    unsafe {
        let cleaned = wake::strip_wake_prefix(raw_text);
        match intent::parse_voice(&cleaned, &s.settings.custom_apps) {
            Ok(VoiceInput::StopSpeaking) => {
                s.tts.stop_now();
                cancel_gemini(s);
                reply(s, "Stopped speaking.");
            }
            Ok(VoiceInput::MuteMic) => {
                s.tts.stop_now();
                cancel_gemini(s);
                s.settings.mic_muted = true;
                let _ = s.settings.save();
                sync_audio_and_ui(s);
                refresh_settings_controls(s);
                reply(s, "Microphone muted (hard mute).");
            }
            Ok(VoiceInput::Intent(intent)) => {
                execute_parsed_intent(s, intent, true);
            }
            Ok(VoiceInput::Conversation(q)) => {
                start_gemini_turn(s, q, true);
            }
            Err(err) => {
                reply(s, &err);
                speak_if_enabled(s, &err);
            }
        }
    }
}

unsafe fn start_voice_command(s: &mut State) {
    unsafe {
        s.tts.stop_now();
        cancel_gemini(s);
        if s.listening {
            return;
        }
        if s.settings.mic_muted {
            reply(
                s,
                "Microphone is muted (hard mute). Unmute in Settings or tray before using voice.",
            );
            open_command(s);
            return;
        }
        if s.voice_capture.is_some() {
            cancel_voice_command(s);
            reply(s, "Voice command cancelled.");
            return;
        }
        reveal_no_activate(s);
        s.voice_gen += 1;
        let my_gen = s.voice_gen;
        s.wake
            .sync_state(s.settings.wake_enabled, s.settings.mic_muted, true);
        let pet_addr = s.pet as usize;
        match VoiceCapture::start(4500, move |audio_res| {
            let result = match audio_res {
                Ok(mut pcm) => {
                    let tx = speech::transcribe_pcm(&pcm);
                    audio::wipe_pcm(&mut pcm);
                    tx
                }
                Err(err) => Err(err.message().to_string()),
            };
            let boxed = Box::into_raw(Box::new(result));
            PostMessageW(
                pet_addr as HWND,
                VOICE_DONE,
                my_gen as usize,
                boxed as isize,
            );
        }) {
            Ok(vc) => {
                s.voice_capture = Some(vc);
                sync_audio_and_ui(s);
                reply(s, "Listening for a voice command…");
            }
            Err(err) => {
                sync_audio_and_ui(s);
                reply(s, err.message());
                open_command(s);
            }
        }
    }
}

unsafe fn menu(hwnd: HWND) {
    unsafe {
        let (hidden, wake_enabled, mic_muted) = state(hwnd).map_or((false, false, false), |s| {
            (s.hidden, s.settings.wake_enabled, s.settings.mic_muted)
        });
        let menu = CreatePopupMenu();
        AppendMenuW(menu, MF_STRING, COMMAND, wide("Type a command…").as_ptr());
        AppendMenuW(
            menu,
            MF_STRING,
            VOICE_CMD,
            wide("Voice command (keyboard fallback)").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING
                | if wake_enabled {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                },
            TOGGLE_WAKE,
            wide("Wake phrase (\"Hey Futaba\")").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING | if mic_muted { MF_CHECKED } else { MF_UNCHECKED },
            TOGGLE_MUTE,
            wide("Hard mute microphone").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING,
            HIDE,
            wide(if hidden { "Show Luma" } else { "Hide Luma" }).as_ptr(),
        );
        AppendMenuW(menu, MF_STRING, SETTINGS_MENU, wide("Settings…").as_ptr());
        AppendMenuW(
            menu,
            MF_STRING,
            NOTEPAD,
            wide("Choose Notepad executable…").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING,
            BRAVE,
            wide("Choose Brave executable…").as_ptr(),
        );
        AppendMenuW(menu, MF_STRING, QUIT, wide("Quit Luma").as_ptr());
        let mut point: POINT = std::mem::zeroed();
        GetCursorPos(&mut point);
        SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        let Some(mut s) = state(hwnd) else {
            return;
        };
        match chosen as usize {
            COMMAND => open_command(&s),
            VOICE_CMD => start_voice_command(&mut s),
            TOGGLE_WAKE => {
                s.settings.wake_enabled = !s.settings.wake_enabled;
                if let Err(e) = s.settings.save() {
                    platform::error_box(&e);
                }
                sync_audio_and_ui(&s);
                refresh_settings_controls(&s);
            }
            TOGGLE_MUTE => {
                s.settings.mic_muted = !s.settings.mic_muted;
                if s.settings.mic_muted {
                    s.tts.stop_now();
                    cancel_voice_command(&mut s);
                    if s.listening {
                        s.hold.reset();
                        discard_dictation(&mut s);
                    }
                }
                if let Err(e) = s.settings.save() {
                    platform::error_box(&e);
                }
                sync_audio_and_ui(&s);
                refresh_settings_controls(&s);
            }
            SETTINGS_MENU => {
                refresh_settings_controls(&s);
                sync_audio_and_ui(&s);
                open_window_focus(s.settings_win, s.settings_shortcut_edit);
            }
            HIDE => {
                s.hidden = !s.hidden;
                ShowWindow(s.pet, if s.hidden { SW_HIDE } else { SW_SHOWNOACTIVATE });
                KillTimer(s.pet, BLINK);
                if !s.hidden && !s.locked {
                    SetTimer(s.pet, BLINK, 4600, None);
                }
            }
            NOTEPAD | BRAVE => {
                cancel(&mut s);
                let owner = if IsWindowVisible(s.command) != 0 {
                    s.command
                } else {
                    null_mut()
                };
                match platform::choose_executable(
                    owner,
                    if chosen as usize == NOTEPAD {
                        App::Notepad
                    } else {
                        App::Brave
                    },
                ) {
                    Ok(true) => {
                        reply(&s, "Executable saved locally. Type a command to use it.");
                        open_command(&s);
                    }
                    Err(e) => platform::error_box(&e),
                    _ => {}
                }
            }
            QUIT => {
                PostMessageW(s.pet, WM_CLOSE, 0, 0);
            }
            _ => {}
        }
    }
}
unsafe extern "system" fn command_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                attach(hwnd, l);
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_CTLCOLORSTATIC => {
                SetBkMode(w as HDC, TRANSPARENT as i32);
                return GetSysColorBrush(COLOR_WINDOW) as isize;
            }
            WM_CLOSE => {
                if let Some(mut s) = state(hwnd) {
                    cancel(&mut s);
                }
                ShowWindow(hwnd, SW_HIDE);
                return 0;
            }
            WM_COMMAND => {
                if let Some(mut s) = state(hwnd) {
                    match w & 0xffff {
                        SEND => submit(&mut s),
                        CANCEL => {
                            s.tts.stop_now();
                            cancel_gemini(&mut s);
                            cancel_voice_command(&mut s);
                            cancel(&mut s);
                        }
                        CMD_VOICE => start_voice_command(&mut s),
                        _ => {}
                    }
                }
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
unsafe fn show_preview(s: &mut State, reason: PreviewReason, text: &str, target: TargetSnapshot) {
    unsafe {
        let can_insert = target.fg_hwnd != 0
            && !matches!(
                reason,
                PreviewReason::ElevatedTarget | PreviewReason::PasswordField
            );
        s.pending_transcript = Some(target);
        SetWindowTextW(s.preview_reason, wide(reason.label()).as_ptr());
        SetWindowTextW(s.preview_edit, wide(text).as_ptr());
        EnableWindow(s.preview_insert_btn, i32::from(can_insert));
        open_window_focus(s.preview, s.preview_edit);
    }
}
unsafe fn hide_preview(s: &mut State) {
    unsafe {
        s.pending_transcript = None;
        SetWindowTextW(s.preview_edit, wide("").as_ptr());
        ShowWindow(s.preview, SW_HIDE);
    }
}
unsafe fn start_dictation(s: &mut State) {
    unsafe {
        s.tts.stop_now();
        cancel_gemini(s);
        cancel_voice_command(s);
        if s.settings.mic_muted {
            s.hold.reset();
            reply(s, "Microphone is muted (hard mute). Unmute to dictate.");
            open_command(s);
            return;
        }
        let target = insertion::capture_target();
        match Recorder::start() {
            Ok(rec) => {
                s.listening = true;
                s.recorder = Some(rec);
                s.captured_target = Some(target);
                sync_audio_and_ui(s);
                SetTimer(s.pet, STUCK_KEY, 250, None);
            }
            Err(err) => {
                s.hold.reset();
                s.listening = false;
                sync_audio_and_ui(s);
                reply(s, err.message());
                open_command(s);
            }
        }
    }
}
unsafe fn discard_dictation(s: &mut State) {
    unsafe {
        KillTimer(s.pet, STUCK_KEY);
        if let Some(rec) = s.recorder.take() {
            rec.discard();
        }
        s.captured_target = None;
        s.listening = false;
        sync_audio_and_ui(s);
        reply(s, "Dictation discarded.");
    }
}
unsafe fn finalize_dictation(s: &mut State, timed_out: bool) {
    unsafe {
        KillTimer(s.pet, STUCK_KEY);
        s.listening = false;
        sync_audio_and_ui(s);
        let Some(rec) = s.recorder.take() else {
            s.captured_target = None;
            return;
        };
        let target = s
            .captured_target
            .take()
            .unwrap_or_else(insertion::capture_target);
        let pet_addr = s.pet as usize;
        std::thread::spawn(move || {
            let result = match rec.stop_and_take() {
                Ok(mut pcm) => {
                    let text = speech::transcribe_pcm(&pcm);
                    audio::wipe_pcm(&mut pcm);
                    text
                }
                Err(err) => Err(err.message().to_string()),
            };
            let job = Box::into_raw(Box::new(TranscriptJob { target, result }));
            PostMessageW(
                pet_addr as HWND,
                TRANSCRIPT_DONE,
                usize::from(timed_out),
                job as isize,
            );
        });
    }
}
unsafe extern "system" fn preview_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                attach(hwnd, l);
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_CTLCOLORSTATIC => {
                SetBkMode(w as HDC, TRANSPARENT as i32);
                return GetSysColorBrush(COLOR_WINDOW) as isize;
            }
            WM_CLOSE => {
                if let Some(mut s) = state(hwnd) {
                    hide_preview(&mut s);
                } else {
                    ShowWindow(hwnd, SW_HIDE);
                }
                return 0;
            }
            WM_COMMAND => {
                if let Some(mut s) = state(hwnd) {
                    match w & 0xffff {
                        PREVIEW_COPY => {
                            let text = read_control_text(s.preview_edit);
                            match insertion::copy_to_clipboard(hwnd, &text) {
                                Ok(()) => hide_preview(&mut s),
                                Err(e) => {
                                    SetWindowTextW(s.preview_reason, wide(&e).as_ptr());
                                }
                            }
                        }
                        PREVIEW_INSERT => {
                            let text = read_control_text(s.preview_edit);
                            if let Some(target) = s.pending_transcript.clone() {
                                match insertion::try_insert_into_target(&target, &text) {
                                    Ok(()) => hide_preview(&mut s),
                                    Err(reason) => {
                                        SetWindowTextW(
                                            s.preview_reason,
                                            wide(reason.label()).as_ptr(),
                                        );
                                    }
                                }
                            }
                        }
                        PREVIEW_DISCARD => hide_preview(&mut s),
                        _ => {}
                    }
                }
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                attach(hwnd, l);
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_CTLCOLORSTATIC => {
                SetBkMode(w as HDC, TRANSPARENT as i32);
                return GetSysColorBrush(COLOR_WINDOW) as isize;
            }
            WM_CLOSE => {
                ShowWindow(hwnd, SW_HIDE);
                return 0;
            }
            WM_COMMAND => {
                if let Some(mut s) = state(hwnd) {
                    match w & 0xffff {
                        SETTINGS_WAKE_CHK | SETTINGS_MUTE_CHK | SETTINGS_TTS_CHK
                        | SETTINGS_CLOUD_CHK => {
                            s.settings.wake_enabled =
                                SendMessageW(s.settings_wake_chk, BM_GETCHECK_U32, 0, 0) != 0;
                            s.settings.mic_muted =
                                SendMessageW(s.settings_mute_chk, BM_GETCHECK_U32, 0, 0) != 0;
                            s.settings.tts_enabled =
                                SendMessageW(s.settings_tts_chk, BM_GETCHECK_U32, 0, 0) != 0;
                            s.settings.cloud_disclosed =
                                SendMessageW(s.settings_cloud_chk, BM_GETCHECK_U32, 0, 0) != 0;
                            if !s.settings.cloud_disclosed {
                                cancel_gemini(&mut s);
                                s.gemini_budget.clear_history();
                            }
                            if s.settings.mic_muted {
                                s.tts.stop_now();
                                cancel_gemini(&mut s);
                                cancel_voice_command(&mut s);
                            }
                            if !s.settings.tts_enabled {
                                s.tts.stop_now();
                            }
                            let _ = s.settings.save();
                            sync_audio_and_ui(&s);
                        }
                        SETTINGS_KEY_SAVE => {
                            let raw_key = read_control_text(s.settings_key_edit);
                            match cred::save_api_key(&raw_key) {
                                Ok(()) => {
                                    SetWindowTextW(s.settings_key_edit, wide("").as_ptr());
                                    refresh_settings_controls(&s);
                                    SetWindowTextW(
                                        s.settings_status,
                                        wide("Saved API key to Windows Credential Manager.")
                                            .as_ptr(),
                                    );
                                }
                                Err(e) => {
                                    SetWindowTextW(s.settings_status, wide(&e).as_ptr());
                                }
                            }
                        }
                        SETTINGS_KEY_CLEAR => match cred::clear_api_key() {
                            Ok(()) => {
                                cancel_gemini(&mut s);
                                s.gemini_budget.clear_history();
                                refresh_settings_controls(&s);
                                SetWindowTextW(
                                    s.settings_status,
                                    wide("Cleared stored API key from Credential Manager.")
                                        .as_ptr(),
                                );
                            }
                            Err(e) => {
                                SetWindowTextW(s.settings_status, wide(&e).as_ptr());
                            }
                        },
                        SETTINGS_ALIAS_PICK => {
                            let raw_alias = read_control_text(s.settings_alias_edit);
                            match platform::choose_custom_executable(s.settings_win, &raw_alias) {
                                Ok(Some(path)) => {
                                    let alias_input = if raw_alias.trim().is_empty() {
                                        path.file_stem()
                                            .and_then(|st| st.to_str())
                                            .unwrap_or("")
                                            .to_string()
                                    } else {
                                        raw_alias
                                    };
                                    match s.settings.upsert_custom_app(&alias_input, path) {
                                        Ok(alias) => {
                                            let _ = s.settings.save();
                                            SetWindowTextW(
                                                s.settings_alias_edit,
                                                wide("").as_ptr(),
                                            );
                                            refresh_settings_controls(&s);
                                            SetWindowTextW(
                                                s.settings_status,
                                                wide(&format!("Saved alias: open {alias}"))
                                                    .as_ptr(),
                                            );
                                        }
                                        Err(e) => {
                                            SetWindowTextW(s.settings_status, wide(e).as_ptr());
                                        }
                                    }
                                }
                                Ok(None) => {}
                                Err(e) => {
                                    SetWindowTextW(s.settings_status, wide(&e).as_ptr());
                                }
                            }
                        }
                        SETTINGS_ALIAS_REMOVE => {
                            let sel =
                                SendMessageW(s.settings_alias_list, LB_GETCURSEL_U32, 0, 0) as i32;
                            let target_alias = if sel >= 0 {
                                let len = SendMessageW(
                                    s.settings_alias_list,
                                    LB_GETTEXTLEN_U32,
                                    sel as usize,
                                    0,
                                )
                                .max(0) as usize;
                                let mut buf = vec![0u16; len + 1];
                                SendMessageW(
                                    s.settings_alias_list,
                                    LB_GETTEXT_U32,
                                    sel as usize,
                                    buf.as_mut_ptr() as isize,
                                );
                                let text = String::from_utf16_lossy(&buf[..len]);
                                text.split(" -> ").next().unwrap_or("").to_string()
                            } else {
                                read_control_text(s.settings_alias_edit)
                            };
                            if s.settings.remove_custom_app(&target_alias) {
                                let _ = s.settings.save();
                                refresh_settings_controls(&s);
                                SetWindowTextW(
                                    s.settings_status,
                                    wide("Removed custom app alias.").as_ptr(),
                                );
                            } else {
                                SetWindowTextW(
                                    s.settings_status,
                                    wide("Select or type a custom alias to remove.").as_ptr(),
                                );
                            }
                        }
                        SETTINGS_SAVE => {
                            let raw_ptt = read_control_text(s.settings_shortcut_edit);
                            let raw_voice = read_control_text(s.settings_voice_edit);
                            let ptt_res = Shortcut::parse(&raw_ptt).and_then(|sc| {
                                hotkey::probe_system_hotkey_conflict(sc).map(|()| sc)
                            });
                            let voice_res = Shortcut::parse(&raw_voice).and_then(|sc| {
                                hotkey::probe_system_hotkey_conflict(sc).map(|()| sc)
                            });
                            match (ptt_res, voice_res) {
                                (Ok(ptt), Ok(voice)) if ptt != voice => {
                                    s.settings.ptt_shortcut = ptt;
                                    s.settings.voice_shortcut = voice;
                                    s.settings.gemini_model = gemini::normalize_model_name(
                                        &read_control_text(s.settings_model_edit),
                                    );
                                    s.settings.wake_enabled =
                                        SendMessageW(s.settings_wake_chk, BM_GETCHECK_U32, 0, 0)
                                            != 0;
                                    s.settings.mic_muted =
                                        SendMessageW(s.settings_mute_chk, BM_GETCHECK_U32, 0, 0)
                                            != 0;
                                    s.settings.tts_enabled =
                                        SendMessageW(s.settings_tts_chk, BM_GETCHECK_U32, 0, 0)
                                            != 0;
                                    s.settings.cloud_disclosed =
                                        SendMessageW(s.settings_cloud_chk, BM_GETCHECK_U32, 0, 0)
                                            != 0;
                                    if !s.settings.cloud_disclosed {
                                        cancel_gemini(&mut s);
                                        s.gemini_budget.clear_history();
                                    }
                                    if s.settings.mic_muted {
                                        s.tts.stop_now();
                                        cancel_gemini(&mut s);
                                        cancel_voice_command(&mut s);
                                    }
                                    s.hold.set_shortcut(ptt);
                                    match s.settings.save() {
                                        Ok(()) => {
                                            refresh_settings_controls(&s);
                                            sync_audio_and_ui(&s);
                                            SetWindowTextW(
                                                s.settings_status,
                                                wide(&format!("Saved shortcut: {}", ptt.format()))
                                                    .as_ptr(),
                                            );
                                        }
                                        Err(e) => {
                                            SetWindowTextW(s.settings_status, wide(&e).as_ptr());
                                        }
                                    }
                                }
                                (Ok(_), Ok(_)) => {
                                    SetWindowTextW(
                                        s.settings_status,
                                        wide("Dictation and voice command shortcuts must differ.")
                                            .as_ptr(),
                                    );
                                }
                                (Err(e), _) | (_, Err(e)) => {
                                    SetWindowTextW(s.settings_status, wide(&e).as_ptr());
                                }
                            }
                        }
                        SETTINGS_CANCEL => {
                            ShowWindow(hwnd, SW_HIDE);
                        }
                        _ => {}
                    }
                }
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
unsafe extern "system" fn pet_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            attach(hwnd, l);
            return DefWindowProcW(hwnd, msg, w, l);
        }
        if msg == WM_ERASEBKGND {
            return 1;
        }
        if msg == WM_PAINT {
            let (blink, listening, talking, muted) =
                state(hwnd).map_or((false, false, false, false), |s| {
                    (
                        s.blink,
                        s.listening || s.voice_capture.is_some(),
                        s.tts.state.is_speaking(),
                        s.settings.mic_muted,
                    )
                });
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let frame = sprite::frame_for_status(blink, listening, talking, muted);
            let mut pixels = [0u32; 48 * 48];
            for (y, row) in frame.iter().enumerate() {
                for (x, pixel) in row.iter().enumerate() {
                    pixels[y * 48 + x] = sprite::PALETTE[*pixel as usize];
                }
            }
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = 48;
            info.bmiHeader.biHeight = -48;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            StretchDIBits(
                dc,
                0,
                0,
                SIZE,
                SIZE,
                0,
                0,
                48,
                48,
                pixels.as_ptr().cast(),
                &info,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            EndPaint(hwnd, &ps);
            return 0;
        }
        if msg == WM_CLOSE {
            DestroyWindow(hwnd);
            return 0;
        }
        let Some(mut s) = state(hwnd) else {
            return DefWindowProcW(hwnd, msg, w, l);
        };
        if msg == s.taskbar_message && msg != 0 {
            let tip = if s.listening {
                "Luma · listening… (Esc to discard)"
            } else {
                "Luma · right-click for commands"
            };
            tray(hwnd, NIM_ADD, tip);
            return 0;
        }
        match msg {
            WM_MOUSEACTIVATE => MA_NOACTIVATE as isize,
            WM_LBUTTONDBLCLK => {
                open_command(&s);
                0
            }
            WM_LBUTTONDOWN => {
                let mut p: POINT = std::mem::zeroed();
                GetCursorPos(&mut p);
                let mut r: RECT = std::mem::zeroed();
                GetWindowRect(hwnd, &mut r);
                s.dragging = Some(POINT {
                    x: p.x - r.left,
                    y: p.y - r.top,
                });
                SetCapture(hwnd);
                0
            }
            WM_MOUSEMOVE => {
                if let Some(offset) = s.dragging {
                    let mut p: POINT = std::mem::zeroed();
                    GetCursorPos(&mut p);
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        p.x - offset.x,
                        p.y - offset.y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                0
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                s.dragging = None;
                drop(s);
                if msg == WM_LBUTTONUP {
                    ReleaseCapture();
                }
                0
            }
            WM_RBUTTONUP => {
                drop(s);
                menu(hwnd);
                0
            }
            TRAY => {
                match l as u32 {
                    WM_RBUTTONUP => {
                        drop(s);
                        menu(hwnd);
                    }
                    WM_LBUTTONDBLCLK => open_command(&s),
                    _ => {}
                }
                0
            }
            REVEAL => {
                s.hidden = false;
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                if !s.locked {
                    SetTimer(hwnd, BLINK, 4600, None);
                }
                0
            }
            WM_TIMER if w == BLINK => {
                s.blink = !s.blink;
                InvalidateRect(hwnd, null(), 0);
                SetTimer(hwnd, BLINK, if s.blink { 130 } else { 4600 }, None);
                0
            }
            WM_TIMER if w == VERIFY => {
                let elapsed = s.started.elapsed().as_millis();
                if let Some(r) = &mut s.request {
                    r.observe(&Windows, elapsed);
                }
                if let Some(r) = &s.request
                    && r.status != Status::Dispatched
                {
                    KillTimer(hwnd, VERIFY);
                    let req_id = r.id;
                    let final_reply = r.reply.clone();
                    let speak_now = s.speak_pending_request;
                    s.speak_pending_request = false;
                    reply(&s, &format!("#{req_id} · {final_reply}"));
                    if speak_now {
                        speak_if_enabled(&s, &final_reply);
                    }
                }
                0
            }
            WM_TIMER if w == STUCK_KEY => {
                let held = hotkey::async_chord_held(s.settings.ptt_shortcut);
                match s.hold.on_tick(GetTickCount64(), held) {
                    HoldAction::Finalize => finalize_dictation(&mut s, false),
                    HoldAction::TimedOut => finalize_dictation(&mut s, true),
                    _ => {}
                }
                0
            }
            HOTKEY_MSG => {
                let vk = (w & 0xffff) as u32;
                let down = (w >> 16) != 0;
                let mods = hotkey::async_modifiers();
                let (action, _) = s.hold.on_key(vk, down, mods, GetTickCount64());
                match action {
                    HoldAction::StartListening => start_dictation(&mut s),
                    HoldAction::Discard => discard_dictation(&mut s),
                    HoldAction::Finalize => finalize_dictation(&mut s, false),
                    HoldAction::TimedOut => finalize_dictation(&mut s, true),
                    HoldAction::None => {
                        if down
                            && !s.listening
                            && vk == s.settings.voice_shortcut.vk
                            && hotkey::mods_match(s.settings.voice_shortcut, mods)
                        {
                            start_voice_command(&mut s);
                        } else if down
                            && !s.listening
                            && vk == VK_ESCAPE as u32
                            && (s.voice_capture.is_some()
                                || s.tts.state.is_speaking()
                                || s.gemini_cancel.is_some())
                        {
                            s.tts.stop_now();
                            cancel_gemini(&mut s);
                            cancel_voice_command(&mut s);
                            reply(&s, "Voice interrupted.");
                        }
                    }
                }
                0
            }
            WAKE_DETECTED => {
                let trailing = Box::from_raw(l as *mut String);
                if !s.listening
                    && !s.settings.mic_muted
                    && s.settings.wake_enabled
                    && s.voice_capture.is_none()
                    && !s.tts.state.is_speaking()
                {
                    s.tts.stop_now();
                    reveal_no_activate(&mut s);
                    if !trailing.trim().is_empty() {
                        handle_voice_transcript(&mut s, &trailing);
                    } else {
                        start_voice_command(&mut s);
                    }
                }
                0
            }
            VOICE_DONE => {
                let result = Box::from_raw(l as *mut Result<String, String>);
                if (w as u64) == s.voice_gen {
                    s.voice_capture = None;
                    sync_audio_and_ui(&s);
                    match *result {
                        Ok(text) => {
                            if text.trim().is_empty() {
                                reply(&s, "Didn't hear a voice command.");
                            } else {
                                handle_voice_transcript(&mut s, &text);
                            }
                        }
                        Err(err) => {
                            reply(&s, &format!("Voice: {err}"));
                            open_command(&s);
                        }
                    }
                }
                0
            }
            TTS_DONE => {
                InvalidateRect(hwnd, null(), 0);
                0
            }
            WAKE_ERROR => {
                s.settings.wake_enabled = false;
                let _ = s.settings.save();
                sync_audio_and_ui(&s);
                refresh_settings_controls(&s);
                reply(
                    &s,
                    "Wake detector stopped because the microphone could not be opened.",
                );
                0
            }
            GEMINI_DONE => {
                let job = Box::from_raw(l as *mut GeminiJob);
                if (w as u64) == s.gemini_gen {
                    s.gemini_cancel = None;
                    match job.result {
                        Ok(answer) => {
                            s.gemini_budget.record_success(&job.query, &answer);
                            let line = format!("Chat · {answer}");
                            reply(&s, &line);
                            if job.spoken {
                                speak_if_enabled(&s, &answer);
                            }
                        }
                        Err(err) => {
                            if err != GeminiError::Cancelled {
                                s.gemini_budget.record_failure(Instant::now(), &err);
                                let msg = err.user_message();
                                reply(&s, &msg);
                                if job.spoken {
                                    speak_if_enabled(&s, &msg);
                                }
                            }
                        }
                    }
                }
                0
            }
            TRANSCRIPT_DONE => {
                let job = Box::from_raw(l as *mut TranscriptJob);
                let timed_out = w != 0;
                match job.result {
                    Ok(text) => {
                        let current = insertion::capture_target();
                        match insertion::decide_insertion(&job.target, &current, &text) {
                            InsertionPlan::EmptySpeech => {
                                reply(&s, "Dictation: no speech detected.");
                            }
                            InsertionPlan::InsertDirectly => {
                                if insertion::insert_unicode_text(&text).is_err() {
                                    show_preview(
                                        &mut s,
                                        PreviewReason::UncertainDestination,
                                        &text,
                                        job.target,
                                    );
                                } else {
                                    reply(
                                        &s,
                                        if timed_out {
                                            "Dictation timed out and inserted."
                                        } else {
                                            "Dictation inserted."
                                        },
                                    );
                                }
                            }
                            InsertionPlan::Preview(reason) => {
                                show_preview(&mut s, reason, &text, job.target);
                            }
                        }
                    }
                    Err(err) => {
                        reply(&s, &format!("Dictation: {err}"));
                        open_command(&s);
                    }
                }
                0
            }
            WM_WTSSESSION_CHANGE => {
                if w == WTS_SESSION_LOCK as usize {
                    s.locked = true;
                    KillTimer(hwnd, BLINK);
                    if s.listening {
                        s.hold.reset();
                        discard_dictation(&mut s);
                    }
                } else if w == WTS_SESSION_UNLOCK as usize {
                    s.locked = false;
                    if !s.hidden {
                        SetTimer(hwnd, BLINK, 4600, None);
                    }
                }
                0
            }
            WM_DESTROY => {
                hotkey::uninstall_ll_hook();
                s.hold.reset();
                s.tts.stop_now();
                cancel_gemini(&mut s);
                s.gemini_budget.clear_history();
                cancel_voice_command(&mut s);
                s.wake.sync_state(false, true, false);
                if let Some(rec) = s.recorder.take() {
                    rec.discard();
                }
                cancel(&mut s);
                KillTimer(hwnd, BLINK);
                KillTimer(hwnd, STUCK_KEY);
                WTSUnRegisterSessionNotification(hwnd);
                tray(hwnd, NIM_DELETE, "");
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}
