use windows::Win32::{
    Foundation::{CloseHandle as WinCloseHandle, HANDLE as WinHandle},
    Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
    },
    UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationValuePattern,
        UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_TextControlTypeId,
        UIA_ValuePatternId,
    },
};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HWND},
    System::{
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
    },
    UI::{
        Input::KeyboardAndMouse::{
            INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
            SendInput,
        },
        WindowsAndMessaging::{
            GUITHREADINFO, GWL_STYLE, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo,
            GetWindowLongW, GetWindowThreadProcessId, SendMessageW, SetForegroundWindow,
        },
    },
};

const ES_PASSWORD: i32 = 0x0020;
const ES_READONLY: i32 = 0x0800;
const EM_GETPASSWORDCHAR: u32 = 0x00D2;
const CF_UNICODETEXT: u32 = 13;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetSnapshot {
    pub fg_hwnd: usize,
    pub focus_hwnd: usize,
    pub pid: u32,
    pub is_elevated: bool,
    pub is_password: bool,
    pub is_editable: bool,
    pub uia_runtime_id: Option<Vec<i32>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewReason {
    ElevatedTarget,
    PasswordField,
    FocusChanged,
    UncertainDestination,
}

impl PreviewReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::ElevatedTarget => "Elevated window detected — won't type automatically.",
            Self::PasswordField => "Password field detected — never auto-typed.",
            Self::FocusChanged => "Focus moved while speaking — previewing safely.",
            Self::UncertainDestination => "Target editability is uncertain — previewing safely.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertionPlan {
    EmptySpeech,
    InsertDirectly,
    Preview(PreviewReason),
}

pub fn decide_insertion(
    captured: &TargetSnapshot,
    current: &TargetSnapshot,
    transcript: &str,
) -> InsertionPlan {
    if transcript.trim().is_empty() {
        return InsertionPlan::EmptySpeech;
    }
    if captured.is_elevated || current.is_elevated {
        return InsertionPlan::Preview(PreviewReason::ElevatedTarget);
    }
    if captured.is_password || current.is_password {
        return InsertionPlan::Preview(PreviewReason::PasswordField);
    }
    if captured.fg_hwnd == 0
        || current.fg_hwnd != captured.fg_hwnd
        || current.focus_hwnd != captured.focus_hwnd
        || current.pid != captured.pid
        || captured.uia_runtime_id != current.uia_runtime_id
    {
        return InsertionPlan::Preview(PreviewReason::FocusChanged);
    }
    if !captured.is_editable || !current.is_editable {
        return InsertionPlan::Preview(PreviewReason::UncertainDestination);
    }
    InsertionPlan::InsertDirectly
}

pub fn capture_target() -> TargetSnapshot {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return TargetSnapshot {
                fg_hwnd: 0,
                focus_hwnd: 0,
                pid: 0,
                is_elevated: false,
                is_password: false,
                is_editable: false,
                uia_runtime_id: None,
            };
        }
        let mut pid = 0u32;
        let tid = GetWindowThreadProcessId(fg, &mut pid);
        let mut gui: GUITHREADINFO = std::mem::zeroed();
        gui.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
        let ok_gui = GetGUIThreadInfo(tid, &mut gui) != 0;
        let focus = if ok_gui && !gui.hwndFocus.is_null() {
            gui.hwndFocus
        } else {
            fg
        };

        let is_elevated = is_process_elevated(pid);
        if is_elevated {
            return TargetSnapshot {
                fg_hwnd: fg as usize,
                focus_hwnd: focus as usize,
                pid,
                is_elevated: true,
                is_password: false,
                is_editable: false,
                uia_runtime_id: None,
            };
        }

        let (win32_pw, win32_edit) = inspect_win32_control(focus);
        let uia = inspect_uia_focus();

        let is_password = win32_pw || uia.is_password;
        let is_editable = !is_password && uia.is_enabled && (win32_edit || uia.is_editable);

        TargetSnapshot {
            fg_hwnd: fg as usize,
            focus_hwnd: focus as usize,
            pid,
            is_elevated: false,
            is_password,
            is_editable,
            uia_runtime_id: uia.runtime_id,
        }
    }
}

unsafe fn is_process_elevated(pid: u32) -> bool {
    unsafe {
        if pid == 0 {
            return true;
        }
        let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            // Access denied implies higher privilege / protected process; treat as elevated.
            return true;
        };
        let mut token = WinHandle::default();
        let ok_tok = OpenProcessToken(proc, TOKEN_QUERY, &mut token);
        let _ = WinCloseHandle(proc);
        if ok_tok.is_err() || token.is_invalid() {
            return true;
        }
        let mut elev: TOKEN_ELEVATION = std::mem::zeroed();
        let mut ret_len = 0u32;
        let ok_info = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        let _ = WinCloseHandle(token);
        if ok_info.is_err() {
            return true;
        }
        elev.TokenIsElevated != 0
    }
}

unsafe fn inspect_win32_control(hwnd: HWND) -> (bool, bool) {
    unsafe {
        if hwnd.is_null() {
            return (false, false);
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(hwnd, cls.as_mut_ptr(), cls.len() as i32);
        let class_name = String::from_utf16_lossy(&cls[..n.max(0) as usize]).to_ascii_lowercase();
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let is_edit_cls = class_name == "edit" || class_name.contains("richedit");
        if is_edit_cls {
            let pw_char = SendMessageW(hwnd, EM_GETPASSWORDCHAR, 0, 0) != 0;
            let is_pw = (style & ES_PASSWORD) != 0 || pw_char;
            let is_ro = (style & ES_READONLY) != 0;
            return (is_pw, !is_pw && !is_ro);
        }
        (false, false)
    }
}

struct UiaInfo {
    is_password: bool,
    is_enabled: bool,
    is_editable: bool,
    runtime_id: Option<Vec<i32>>,
}

unsafe fn inspect_uia_focus() -> UiaInfo {
    unsafe {
        let mut info = UiaInfo {
            is_password: false,
            is_enabled: true,
            is_editable: false,
            runtime_id: None,
        };
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(uia) =
            CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
        else {
            if com.is_ok() {
                CoUninitialize();
            }
            return info;
        };
        let Ok(el) = uia.GetFocusedElement() else {
            drop(uia);
            if com.is_ok() {
                CoUninitialize();
            }
            return info;
        };
        info.is_password = el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false);
        info.is_enabled = el.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
        info.runtime_id = read_runtime_id(&el);

        let ctype = el.CurrentControlType().ok();
        let mut ro = false;
        let has_val = if let Ok(vp) =
            el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
        {
            ro = vp.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(false);
            true
        } else {
            false
        };
        info.is_editable = !info.is_password
            && info.is_enabled
            && !ro
            && match ctype {
                Some(t) if t == UIA_EditControlTypeId => true,
                Some(t) if t == UIA_DocumentControlTypeId => true,
                Some(t) if t == UIA_TextControlTypeId && has_val => true,
                _ => false,
            };

        drop(el);
        drop(uia);
        if com.is_ok() {
            CoUninitialize();
        }
        info
    }
}

unsafe fn read_runtime_id(el: &IUIAutomationElement) -> Option<Vec<i32>> {
    unsafe {
        let sa = el.GetRuntimeId().ok()?;
        if sa.is_null() {
            return None;
        }
        let mut out = None;
        if let (Ok(lbound), Ok(ubound)) = (
            windows::Win32::System::Ole::SafeArrayGetLBound(sa, 1),
            windows::Win32::System::Ole::SafeArrayGetUBound(sa, 1),
        ) && ubound >= lbound
            && (ubound - lbound) < 64
        {
            let mut vec = Vec::with_capacity((ubound - lbound + 1) as usize);
            for i in lbound..=ubound {
                let mut val = 0i32;
                if windows::Win32::System::Ole::SafeArrayGetElement(
                    sa,
                    &i,
                    (&mut val as *mut i32).cast(),
                )
                .is_ok()
                {
                    vec.push(val);
                }
            }
            out = Some(vec);
        }
        let _ = windows::Win32::System::Ole::SafeArrayDestroy(sa);
        out
    }
}

pub fn insert_unicode_text(text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    let mut inputs: Vec<INPUT> = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    unsafe {
        let sent = SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
        if sent != inputs.len() as u32 {
            return Err("Could not send all characters to the target window.".into());
        }
    }
    Ok(())
}

pub fn try_insert_into_target(original: &TargetSnapshot, text: &str) -> Result<(), PreviewReason> {
    if original.fg_hwnd == 0 {
        return Err(PreviewReason::UncertainDestination);
    }
    unsafe {
        let fg = original.fg_hwnd as HWND;
        if windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(fg) == 0 {
            return Err(PreviewReason::FocusChanged);
        }
        SetForegroundWindow(fg);
    }
    std::thread::sleep(std::time::Duration::from_millis(60));
    let current = capture_target();
    match decide_insertion(original, &current, text) {
        InsertionPlan::InsertDirectly => {
            insert_unicode_text(text).map_err(|_| PreviewReason::UncertainDestination)
        }
        InsertionPlan::Preview(reason) => Err(reason),
        InsertionPlan::EmptySpeech => Ok(()),
    }
}

pub fn copy_to_clipboard(owner: HWND, text: &str) -> Result<(), String> {
    unsafe {
        if OpenClipboard(owner) == 0 {
            return Err("Clipboard is busy.".into());
        }
        EmptyClipboard();
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let bytes = wide.len() * 2;
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if hmem.is_null() {
            CloseClipboard();
            return Err("Out of memory copying text.".into());
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("Failed to lock clipboard memory.".into());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr.cast(), wide.len());
        GlobalUnlock(hmem);
        if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("Failed to set clipboard data.".into());
        }
        CloseClipboard();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn safe_target() -> TargetSnapshot {
        TargetSnapshot {
            fg_hwnd: 100,
            focus_hwnd: 200,
            pid: 42,
            is_elevated: false,
            is_password: false,
            is_editable: true,
            uia_runtime_id: Some(vec![42, 1, 2]),
        }
    }

    #[test]
    fn blocks_passwords_elevated_changed_focus_and_uncertain() {
        let base = safe_target();
        assert_eq!(
            decide_insertion(&base, &base, "hello world"),
            InsertionPlan::InsertDirectly
        );
        assert_eq!(
            decide_insertion(&base, &base, "   "),
            InsertionPlan::EmptySpeech
        );

        let mut pw = base.clone();
        pw.is_password = true;
        assert_eq!(
            decide_insertion(&base, &pw, "secret"),
            InsertionPlan::Preview(PreviewReason::PasswordField)
        );

        let mut elev = base.clone();
        elev.is_elevated = true;
        assert_eq!(
            decide_insertion(&base, &elev, "admin"),
            InsertionPlan::Preview(PreviewReason::ElevatedTarget)
        );

        let mut moved = base.clone();
        moved.focus_hwnd = 201;
        assert_eq!(
            decide_insertion(&base, &moved, "changed focus"),
            InsertionPlan::Preview(PreviewReason::FocusChanged)
        );

        let mut uncertain = base.clone();
        uncertain.is_editable = false;
        assert_eq!(
            decide_insertion(&base, &uncertain, "canvas"),
            InsertionPlan::Preview(PreviewReason::UncertainDestination)
        );
    }
}
