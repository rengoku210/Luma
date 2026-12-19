use crate::platform::wide;
use std::ptr::null_mut;
use windows::{
    Win32::{
        Foundation::ERROR_NOT_FOUND,
        Security::Credentials::{
            CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW,
            CredFree, CredReadW, CredWriteW,
        },
    },
    core::{PCWSTR, PWSTR},
};

const TARGET_NAME: &str = "Luma/GeminiApiKey";
const USER_NAME: &str = "gemini";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySource {
    CredManager,
    EnvVar,
    Missing,
}

impl KeySource {
    pub fn label(self) -> &'static str {
        match self {
            Self::CredManager => "API key: stored in Windows Credential Manager",
            Self::EnvVar => "API key: using GEMINI_API_KEY env var",
            Self::Missing => "API key: not configured (local mode only)",
        }
    }
}

pub fn load_api_key() -> Option<(String, KeySource)> {
    if let Some(k) = read_cred_manager(TARGET_NAME) {
        return Some((k, KeySource::CredManager));
    }
    if let Ok(env_k) = std::env::var("GEMINI_API_KEY") {
        let trimmed = env_k.trim().to_string();
        if !trimmed.is_empty() {
            return Some((trimmed, KeySource::EnvVar));
        }
    }
    None
}

pub fn key_source() -> KeySource {
    load_api_key().map_or(KeySource::Missing, |(_, src)| src)
}

pub fn save_api_key(raw_key: &str) -> Result<(), String> {
    let trimmed = raw_key.trim();
    if trimmed.is_empty() {
        return Err("Enter a non-empty Gemini API key before saving.".into());
    }
    if trimmed.len() > 512 || trimmed.chars().any(char::is_whitespace) {
        return Err("Invalid API key format.".into());
    }
    let mut target = wide(TARGET_NAME);
    let mut user = wide(USER_NAME);
    let mut blob = trimmed.as_bytes().to_vec();
    let cred = CREDENTIALW {
        Flags: CRED_FLAGS(0),
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_mut_ptr()),
        Comment: PWSTR::null(),
        LastWritten: unsafe { std::mem::zeroed() },
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: 0,
        Attributes: null_mut(),
        TargetAlias: PWSTR::null(),
        UserName: PWSTR(user.as_mut_ptr()),
    };
    let res = unsafe { CredWriteW(&cred, 0) };
    blob.fill(0);
    res.map_err(|e| format!("Could not save key to Credential Manager: {}", e.message()))
}

pub fn clear_api_key() -> Result<(), String> {
    let target = wide(TARGET_NAME);
    unsafe {
        match CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == windows::core::HRESULT::from_win32(ERROR_NOT_FOUND.0) => Ok(()),
            Err(e) => Err(format!("Could not remove stored key: {}", e.message())),
        }
    }
}

fn read_cred_manager(target_name: &str) -> Option<String> {
    let target = wide(target_name);
    let mut ptr: *mut CREDENTIALW = null_mut();
    unsafe {
        if CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut ptr).is_err()
            || ptr.is_null()
        {
            return None;
        }
        let cred = &*ptr;
        let out = if !cred.CredentialBlob.is_null() && cred.CredentialBlobSize > 0 {
            let slice =
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize);
            let s = String::from_utf8_lossy(slice).trim().to_string();
            (!s.is_empty()).then_some(s)
        } else {
            None
        };
        CredFree(ptr.cast());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_source_never_panics_and_rejects_bad_input() {
        let _ = key_source();
        assert!(save_api_key("").is_err());
        assert!(save_api_key("has spaces").is_err());
    }

    #[test]
    fn cred_manager_roundtrip_on_isolated_target() {
        let test_target = "Luma/TestDummyCred";
        let _ = unsafe { CredDeleteW(PCWSTR(wide(test_target).as_ptr()), CRED_TYPE_GENERIC, None) };
        let mut t = wide(test_target);
        let mut u = wide("test");
        let mut b = b"AIzaTestDummyKeyValue1234".to_vec();
        let cred = CREDENTIALW {
            Flags: CRED_FLAGS(0),
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(t.as_mut_ptr()),
            Comment: PWSTR::null(),
            LastWritten: unsafe { std::mem::zeroed() },
            CredentialBlobSize: b.len() as u32,
            CredentialBlob: b.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: null_mut(),
            TargetAlias: PWSTR::null(),
            UserName: PWSTR(u.as_mut_ptr()),
        };
        unsafe { CredWriteW(&cred, 0) }.unwrap();
        assert_eq!(
            read_cred_manager(test_target).as_deref(),
            Some("AIzaTestDummyKeyValue1234")
        );
        unsafe { CredDeleteW(PCWSTR(wide(test_target).as_ptr()), CRED_TYPE_GENERIC, None) }
            .unwrap();
        assert_eq!(read_cred_manager(test_target), None);
    }
}
