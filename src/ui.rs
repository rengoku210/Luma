use crate::{
    intent::{self, App},
    platform::{self, Windows, wide},
    request::{Request, Status},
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
    System::{LibraryLoader::GetModuleHandleW, RemoteDesktop::*, Threading::*},
    UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};

const TRAY: u32 = WM_APP + 1;
const REVEAL: u32 = WM_APP + 2;
const BLINK: usize = 1;
const VERIFY: usize = 2;
const COMMAND: usize = 10;
const HIDE: usize = 11;
const NOTEPAD: usize = 12;
const BRAVE: usize = 13;
const QUIT: usize = 14;
const SEND: usize = 20;
const CANCEL: usize = 21;
const SCALE: i32 = 3;
const SIZE: i32 = 48 * SCALE;

struct State {
    pet: HWND,
    command: HWND,
    edit: HWND,
    response: HWND,
    blink: bool,
    hidden: bool,
    locked: bool,
    dragging: Option<POINT>,
    request: Option<Request>,
    started: Instant,
    next_id: u64,
    taskbar_message: u32,
}
impl State {
    fn new() -> Self {
        Self {
            pet: null_mut(),
            command: null_mut(),
            edit: null_mut(),
            response: null_mut(),
            blink: false,
            hidden: false,
            locked: false,
            dragging: None,
            request: None,
            started: Instant::now(),
            next_id: 1,
            taskbar_message: 0,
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
        let storage = Box::new(RefCell::new(State::new()));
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
        state.taskbar_message = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        tray(state.pet, NIM_ADD);
        WTSRegisterSessionNotification(state.pet, NOTIFY_FOR_THIS_SESSION);
        ShowWindow(state.pet, SW_SHOWNOACTIVATE);
        SetTimer(state.pet, BLINK, 4600, None);
        let command = state.command;
        let edit = state.edit;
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
            if IsWindowVisible(command) != 0 && IsDialogMessageW(command, &msg) != 0 {
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if IsWindow(command) != 0 {
            DestroyWindow(command);
        }
        drop(Box::from_raw(pointer));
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
unsafe fn tray(hwnd: HWND, operation: u32) {
    unsafe {
        let mut data: NOTIFYICONDATAW = std::mem::zeroed();
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = TRAY;
        data.hIcon = LoadIconW(null_mut(), IDI_INFORMATION);
        let tip = wide("Luma · right-click for commands");
        data.szTip[..tip.len()].copy_from_slice(&tip);
        Shell_NotifyIconW(operation, &data);
    }
}
unsafe fn open_command(s: &State) {
    unsafe {
        ShowWindow(
            s.command,
            if IsIconic(s.command) != 0 {
                SW_RESTORE
            } else {
                SW_SHOW
            },
        );
        SetForegroundWindow(s.command);
        SetFocus(s.edit);
        SendMessageW(s.edit, 0x00b1, 0, -1); // EM_SETSEL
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
            let blink = state(hwnd).is_some_and(|s| s.blink);
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let frame = sprite::frame(blink);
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
            tray(hwnd, NIM_ADD);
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
            WM_WTSSESSION_CHANGE => {
                if w == WTS_SESSION_LOCK as usize {
                    s.locked = true;
                    KillTimer(hwnd, BLINK);
                } else if w == WTS_SESSION_UNLOCK as usize {
                    s.locked = false;
                    if !s.hidden {
                        SetTimer(hwnd, BLINK, 4600, None);
                    }
                }
                0
            }
            WM_DESTROY => {
                cancel(&mut s);
                KillTimer(hwnd, BLINK);
                WTSUnRegisterSessionNotification(hwnd);
                tray(hwnd, NIM_DELETE);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}
