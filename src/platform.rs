use crate::{
    intent::App,
    request::{Adapter, Window},
};
use std::{
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Registry::*, SystemInformation::GetLocalTime, Threading::*},
    UI::{Controls::Dialogs::*, WindowsAndMessaging::*},
};

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
pub fn error_box(s: &str) {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(s).as_ptr(),
            wide("Luma").as_ptr(),
            MB_ICONERROR,
        );
    }
}
pub fn settings_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Luma"))
}
fn setting(app: App) -> Option<PathBuf> {
    settings_dir().map(|p| p.join(format!("{}.path", app.name())))
}
fn valid(path: PathBuf) -> Option<PathBuf> {
    (path.is_absolute()
        && path.is_file()
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe")))
    .then_some(path)
}

fn registered(app: App) -> Option<PathBuf> {
    let key = wide(&format!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{}",
        app.exe()
    ));
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [RRF_SUBKEY_WOW6464KEY, RRF_SUBKEY_WOW6432KEY] {
            let mut data = [0u16; 32768];
            let mut size = (data.len() * 2) as u32;
            let result = unsafe {
                RegGetValueW(
                    hive,
                    key.as_ptr(),
                    null(),
                    RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | view,
                    null_mut(),
                    data.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            if result == ERROR_SUCCESS {
                let end = data.iter().position(|c| *c == 0).unwrap_or(data.len());
                if let Some(p) = valid(PathBuf::from(
                    String::from_utf16_lossy(&data[..end]).trim_matches('"'),
                )) {
                    return Some(p);
                }
            }
        }
    }
    None
}
pub struct Windows;
impl Adapter for Windows {
    fn time(&self) -> String {
        unsafe {
            let mut t: SYSTEMTIME = std::mem::zeroed();
            GetLocalTime(&mut t);
            format!("{:02}:{:02}", t.wHour, t.wMinute)
        }
    }
    fn resolve(&self, app: App) -> Option<PathBuf> {
        if let Some(p) = setting(app)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| valid(PathBuf::from(s.trim())))
        {
            return Some(p);
        }
        if let Some(p) = registered(app) {
            return Some(p);
        }
        match app {
            App::Notepad => std::env::var_os("SystemRoot")
                .and_then(|p| valid(PathBuf::from(p).join("System32/notepad.exe")))
                .or_else(|| {
                    std::env::var_os("LOCALAPPDATA").and_then(|p| {
                        valid(PathBuf::from(p).join("Microsoft/WindowsApps/notepad.exe"))
                    })
                }),
            App::Brave => ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
                .iter()
                .filter_map(std::env::var_os)
                .find_map(|p| {
                    valid(
                        PathBuf::from(p).join("BraveSoftware/Brave-Browser/Application/brave.exe"),
                    )
                }),
        }
    }
    fn resolve_custom(&self, path: &Path) -> Option<PathBuf> {
        valid(path.to_path_buf())
    }
    fn windows(&self, path: &Path) -> Vec<Window> {
        let target = canonical(path);
        let mut scan = Scan {
            match_store_notepad: is_windows_notepad_stub(&target),
            path: target,
            windows: vec![],
        };
        unsafe {
            EnumWindows(Some(enum_window), &mut scan as *mut Scan as isize);
        }
        scan.windows
    }
    fn launch(&mut self, path: &Path, args: &[&str]) -> Result<(), String> {
        Command::new(path)
            .args(args)
            .spawn()
            .map(|_child| ())
            .map_err(|e| e.to_string())
    }
}
fn canonical(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .trim_start_matches("\\\\?\\")
        .to_lowercase()
}
fn is_windows_notepad_stub(canonical_path: &str) -> bool {
    let normalized = canonical_path.replace('/', "\\");
    normalized.ends_with("\\windows\\system32\\notepad.exe")
        || normalized.ends_with("\\microsoft\\windowsapps\\notepad.exe")
}
fn is_store_notepad_image(canonical_path: &str) -> bool {
    let normalized = canonical_path.replace('/', "\\");
    normalized.contains("\\windowsapps\\microsoft.windowsnotepad_")
        && normalized.ends_with("\\notepad\\notepad.exe")
}
fn matches_window_image(
    window_canonical: &str,
    target_canonical: &str,
    store_notepad: bool,
) -> bool {
    window_canonical == target_canonical
        || (store_notepad && is_store_notepad_image(window_canonical))
}
struct Scan {
    path: String,
    match_store_notepad: bool,
    windows: Vec<Window>,
}
unsafe extern "system" fn enum_window(hwnd: HWND, parameter: LPARAM) -> i32 {
    unsafe {
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return 1;
        }
        let mut name = [0u16; 32768];
        let mut len = name.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, name.as_mut_ptr(), &mut len);
        CloseHandle(process);
        if ok != 0 {
            let scan = &mut *(parameter as *mut Scan);
            let image = canonical(Path::new(&String::from_utf16_lossy(&name[..len as usize])));
            if matches_window_image(&image, &scan.path, scan.match_store_notepad) {
                scan.windows.push(Window {
                    handle: hwnd as usize,
                    pid,
                });
            }
        }
        1
    }
}
unsafe fn pick_executable(owner: HWND, title_text: &str) -> Result<Option<PathBuf>, String> {
    unsafe {
        let mut file = [0u16; 32768];
        let filter = wide("Windows executable (*.exe)\0*.exe\0\0");
        let title = wide(title_text);
        let mut dialog: OPENFILENAMEW = std::mem::zeroed();
        dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        dialog.hwndOwner = owner;
        dialog.lpstrFile = file.as_mut_ptr();
        dialog.nMaxFile = file.len() as u32;
        dialog.lpstrFilter = filter.as_ptr();
        dialog.lpstrTitle = title.as_ptr();
        dialog.Flags =
            OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_DONTADDTORECENT;
        if GetOpenFileNameW(&mut dialog) == 0 {
            let code = CommDlgExtendedError();
            return if code == 0 {
                Ok(None)
            } else {
                Err(format!("File picker error: {code}"))
            };
        }
        let end = file.iter().position(|c| *c == 0).unwrap_or(file.len());
        let path = valid(PathBuf::from(String::from_utf16_lossy(&file[..end])))
            .ok_or("Choose an absolute .exe path.")?;
        Ok(Some(path))
    }
}

pub fn choose_custom_executable(owner: HWND, alias: &str) -> Result<Option<PathBuf>, String> {
    unsafe {
        let title = if alias.trim().is_empty() {
            "Choose a Windows executable for this alias".to_string()
        } else {
            format!("Choose the executable for '{alias}'")
        };
        pick_executable(owner, &title)
    }
}

pub fn choose_executable(owner: HWND, app: App) -> Result<bool, String> {
    unsafe {
        let Some(path) = pick_executable(
            owner,
            &format!("Choose the executable to use for {}", app.name()),
        )?
        else {
            return Ok(false);
        };
        let message = wide(&format!(
            "Use this executable for {}?\n\n{}\n\nLuma will run this file when you request {}.",
            app.name(),
            path.display(),
            app.name()
        ));
        if MessageBoxW(
            owner,
            message.as_ptr(),
            wide("Luma · application choice").as_ptr(),
            MB_YESNO | MB_ICONQUESTION,
        ) != IDYES
        {
            return Ok(false);
        }
        let file = setting(app).ok_or("LOCALAPPDATA is unavailable")?;
        std::fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(file, path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_notepad_matches_only_for_windows_notepad_stub() {
        let store_exe = "c:\\program files\\windowsapps\\microsoft.windowsnotepad_11.2609.11.0_x64__8wekyb3d8bbwe\\notepad\\notepad.exe";
        let system_stub = "c:\\windows\\system32\\notepad.exe";
        assert!(matches_window_image(
            store_exe,
            system_stub,
            is_windows_notepad_stub(system_stub)
        ));

        let custom = "d:\\tools\\custom_notepad.exe";
        assert!(!matches_window_image(
            store_exe,
            custom,
            is_windows_notepad_stub(custom)
        ));
        assert!(matches_window_image(
            custom,
            custom,
            is_windows_notepad_stub(custom)
        ));
    }
}
