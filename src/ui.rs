use crate::{
    audio::{self, Recorder},
    hotkey::{self, HoldAction, HoldTracker},
    insertion::{self, InsertionPlan, PreviewReason, TargetSnapshot},
    intent::{self, App},
    platform::{self, Windows, wide},
    request::{Request, Status},
    settings::{Settings, Shortcut},
    speech::{self, SpeechCapabilities},
    sprite,
};
use std::{
    cell::{RefCell, RefMut},
    ptr::{null, null_mut},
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
const BLINK: usize = 1;
const VERIFY: usize = 2;
const STUCK_KEY: usize = 3;
const COMMAND: usize = 10;
const HIDE: usize = 11;
const NOTEPAD: usize = 12;
const BRAVE: usize = 13;
const QUIT: usize = 14;
const SETTINGS_MENU: usize = 15;
const SEND: usize = 20;
const CANCEL: usize = 21;
const PREVIEW_COPY: usize = 40;
const PREVIEW_INSERT: usize = 41;
const PREVIEW_DISCARD: usize = 42;
const SETTINGS_SAVE: usize = 50;
const SETTINGS_CANCEL: usize = 51;
const SCALE: i32 = 3;
const SIZE: i32 = 48 * SCALE;

struct TranscriptJob {
    target: TargetSnapshot,
    result: Result<String, String>,
}

struct State {
    pet: HWND,
    command: HWND,
    edit: HWND,
    response: HWND,
    preview: HWND,
    preview_reason: HWND,
    preview_edit: HWND,
    preview_insert_btn: HWND,
    settings_win: HWND,
    settings_shortcut_edit: HWND,
    settings_status: HWND,
    blink: bool,
    listening: bool,
    hidden: bool,
    locked: bool,
    dragging: Option<POINT>,
    request: Option<Request>,
    started: Instant,
    next_id: u64,
    taskbar_message: u32,
    settings: Settings,
    hold: HoldTracker,
    recorder: Option<Recorder>,
    captured_target: Option<TargetSnapshot>,
    pending_transcript: Option<TargetSnapshot>,
    speech_caps: SpeechCapabilities,
}
impl State {
    fn new(settings: Settings, speech_caps: SpeechCapabilities) -> Self {
        let hold = HoldTracker::new(settings.ptt_shortcut);
        Self {
            pet: null_mut(),
            command: null_mut(),
            edit: null_mut(),
            response: null_mut(),
            preview: null_mut(),
            preview_reason: null_mut(),
            preview_edit: null_mut(),
            preview_insert_btn: null_mut(),
            settings_win: null_mut(),
            settings_shortcut_edit: null_mut(),
            settings_status: null_mut(),
            blink: false,
            listening: false,
            hidden: false,
            locked: false,
            dragging: None,
            request: None,
            started: Instant::now(),
            next_id: 1,
            taskbar_message: 0,
            settings,
            hold,
            recorder: None,
            captured_target: None,
            pending_transcript: None,
            speech_caps,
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
        for hwnd in [label, state.edit, send, cancel, state.response] {
            SendMessageW(
                hwnd,
                WM_SETFONT,
                GetStockObject(DEFAULT_GUI_FONT) as usize,
                1,
            );
        }
        create_preview_window(instance, pointer, &mut state)?;
        create_settings_window(instance, pointer, &mut state)?;
        state.taskbar_message = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        tray(state.pet, NIM_ADD, "Luma · right-click for commands");
        WTSRegisterSessionNotification(state.pet, NOTIFY_FOR_THIS_SESSION);
        let _ =
            hotkey::install_ll_hook(state.pet as isize, HOTKEY_MSG, state.settings.ptt_shortcut);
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
            500,
            235,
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
                y: 14,
                w: 454,
                h: 22,
            },
            0,
        );
        let hk_lbl = child(
            state.settings_win,
            "STATIC",
            "Push-to-talk shortcut (hold to dictate, Esc discards):",
            0,
            ChildRect {
                x: 16,
                y: 44,
                w: 454,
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
                y: 68,
                w: 454,
                h: 28,
            },
            32,
        );
        let save_btn = child(
            state.settings_win,
            "BUTTON",
            "Save",
            WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            ChildRect {
                x: 16,
                y: 108,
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
                y: 108,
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
                y: 150,
                w: 454,
                h: 34,
            },
            0,
        );
        for hwnd in [
            speech_lbl,
            hk_lbl,
            state.settings_shortcut_edit,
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
unsafe fn cancel(s: &mut State) {
    unsafe {
        KillTimer(s.pet, VERIFY);
        if let Some(r) = &mut s.request {
            r.cancel();
        }
        if let Some(r) = &s.request {
            reply(s, &r.reply);
        }
    }
}
unsafe fn submit(s: &mut State) {
    unsafe {
        cancel(s);
        let mut text = [0u16; 513];
        let count = GetWindowTextW(s.edit, text.as_mut_ptr(), text.len() as i32);
        match intent::parse(&String::from_utf16_lossy(&text[..count as usize])) {
            Ok(intent) => {
                let mut request = Request::new(s.next_id, intent);
                s.next_id += 1;
                request.start(&mut Windows);
                s.started = Instant::now();
                reply(s, &format!("#{} · {}", request.id, request.reply));
                if request.status == Status::Dispatched {
                    SetTimer(s.pet, VERIFY, 250, None);
                }
                s.request = Some(request);
            }
            Err(error) => reply(s, error),
        }
    }
}
unsafe fn menu(hwnd: HWND) {
    unsafe {
        let hidden = state(hwnd).is_some_and(|s| s.hidden);
        let menu = CreatePopupMenu();
        for (id, label) in [
            (COMMAND, "Type a command…"),
            (HIDE, if hidden { "Show Luma" } else { "Hide Luma" }),
            (SETTINGS_MENU, "Settings…"),
            (NOTEPAD, "Choose Notepad executable…"),
            (BRAVE, "Choose Brave executable…"),
            (QUIT, "Quit Luma"),
        ] {
            AppendMenuW(menu, MF_STRING, id, wide(label).as_ptr());
        }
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
            SETTINGS_MENU => {
                SetWindowTextW(
                    s.settings_shortcut_edit,
                    wide(&s.settings.ptt_shortcut.format()).as_ptr(),
                );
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
                        CANCEL => cancel(&mut s),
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
        let target = insertion::capture_target();
        match Recorder::start() {
            Ok(rec) => {
                s.listening = true;
                s.recorder = Some(rec);
                s.captured_target = Some(target);
                hotkey::sync_hook_state(s.settings.ptt_shortcut, true);
                tray(s.pet, NIM_MODIFY, "Luma · listening… (Esc to discard)");
                InvalidateRect(s.pet, null(), 0);
                SetTimer(s.pet, STUCK_KEY, 250, None);
            }
            Err(err) => {
                s.hold.reset();
                s.listening = false;
                hotkey::sync_hook_state(s.settings.ptt_shortcut, false);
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
        hotkey::sync_hook_state(s.settings.ptt_shortcut, false);
        tray(s.pet, NIM_MODIFY, "Luma · right-click for commands");
        reply(s, "Dictation discarded.");
        InvalidateRect(s.pet, null(), 0);
    }
}
unsafe fn finalize_dictation(s: &mut State, timed_out: bool) {
    unsafe {
        KillTimer(s.pet, STUCK_KEY);
        s.listening = false;
        hotkey::sync_hook_state(s.settings.ptt_shortcut, false);
        tray(s.pet, NIM_MODIFY, "Luma · right-click for commands");
        InvalidateRect(s.pet, null(), 0);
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
                        SETTINGS_SAVE => {
                            let raw = read_control_text(s.settings_shortcut_edit);
                            match Shortcut::parse(&raw).and_then(|sc| {
                                hotkey::probe_system_hotkey_conflict(sc).map(|()| sc)
                            }) {
                                Ok(sc) => {
                                    s.settings.ptt_shortcut = sc;
                                    s.hold.set_shortcut(sc);
                                    hotkey::sync_hook_state(sc, s.listening);
                                    match s.settings.save() {
                                        Ok(()) => {
                                            SetWindowTextW(
                                                s.settings_shortcut_edit,
                                                wide(&sc.format()).as_ptr(),
                                            );
                                            SetWindowTextW(
                                                s.settings_status,
                                                wide(&format!("Saved shortcut: {}", sc.format()))
                                                    .as_ptr(),
                                            );
                                        }
                                        Err(e) => {
                                            SetWindowTextW(s.settings_status, wide(&e).as_ptr());
                                        }
                                    }
                                }
                                Err(e) => {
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
            let (blink, listening) = state(hwnd).map_or((false, false), |s| (s.blink, s.listening));
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let frame = sprite::frame_for(blink, listening);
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
                    reply(&s, &format!("#{} · {}", r.id, r.reply));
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
                    HoldAction::None => {}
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
