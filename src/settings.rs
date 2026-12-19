use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomApp {
    pub alias: String,
    pub path: PathBuf,
}

pub fn normalize_alias(raw: &str) -> String {
    raw.split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_'))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

pub fn is_valid_exe_path(path: &Path) -> bool {
    path.is_absolute()
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub vk: u32,
}

impl Default for Shortcut {
    fn default() -> Self {
        Self {
            ctrl: true,
            alt: true,
            shift: false,
            vk: 0x20, // VK_SPACE
        }
    }
}

impl Shortcut {
    pub fn format(self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.alt {
            parts.push("Alt".to_string());
        }
        if self.shift {
            parts.push("Shift".to_string());
        }
        parts.push(vk_name(self.vk));
        parts.join("+")
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let mut s = Self {
            ctrl: false,
            alt: false,
            shift: false,
            vk: 0,
        };
        for raw in text.split('+').map(str::trim).filter(|p| !p.is_empty()) {
            match raw.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => s.ctrl = true,
                "alt" | "menu" => s.alt = true,
                "shift" => s.shift = true,
                key => {
                    if s.vk != 0 {
                        return Err("Shortcut can only have one main key.".into());
                    }
                    s.vk = parse_vk(key)?;
                }
            }
        }
        if s.vk == 0 {
            return Err("Choose a main key for the shortcut.".into());
        }
        Ok(s)
    }

    pub fn validate_policy(self) -> Result<(), &'static str> {
        if self.vk == 0 {
            return Err("Shortcut needs a main key.");
        }
        if self.vk == 0x1b {
            return Err("Esc is reserved to discard dictation.");
        }
        if matches!(self.vk, 0x5b | 0x5c) {
            return Err("Windows key shortcuts are reserved by the OS.");
        }
        if self.ctrl && self.alt && self.vk == 0x2e {
            return Err("Ctrl+Alt+Delete is reserved by Windows.");
        }
        if self.alt && !self.ctrl && !self.shift && self.vk == 0x09 {
            return Err("Alt+Tab is reserved by Windows.");
        }
        if self.alt && !self.ctrl && !self.shift && self.vk == 0x73 {
            return Err("Alt+F4 closes windows.");
        }
        let is_fn_or_nav = (0x70..=0x87).contains(&self.vk) || matches!(self.vk, 0x13 | 0x91);
        if !self.ctrl && !self.alt && !is_fn_or_nav {
            return Err("Add Ctrl or Alt, or use a function key like F9.");
        }
        if (self.ctrl ^ self.alt)
            && !self.shift
            && [0x43, 0x56, 0x58, 0x5A, 0x41, 0x53].contains(&self.vk)
        {
            return Err("Conflicts with standard editing shortcut.");
        }
        Ok(())
    }
}

pub fn parse_vk(name: &str) -> Result<u32, String> {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "space" => Ok(0x20),
        "pause" => Ok(0x13),
        "scroll" | "scrolllock" => Ok(0x91),
        "capslock" => Ok(0x14),
        "insert" => Ok(0x2d),
        "home" => Ok(0x24),
        "end" => Ok(0x23),
        "pageup" => Ok(0x21),
        "pagedown" => Ok(0x22),
        "tab" => Ok(0x09),
        "delete" | "del" => Ok(0x2e),
        _ if lower.starts_with('f') && lower.len() <= 3 => {
            let n: u32 = lower[1..]
                .parse()
                .map_err(|_| format!("Unknown key: {name}"))?;
            if (1..=24).contains(&n) {
                Ok(0x6f + n)
            } else {
                Err(format!("Unknown function key: {name}"))
            }
        }
        _ if lower.len() == 1 => {
            let b = lower.as_bytes()[0];
            if b.is_ascii_alphanumeric() {
                Ok(b.to_ascii_uppercase() as u32)
            } else {
                Err(format!("Unsupported key: {name}"))
            }
        }
        _ => Err(format!("Unsupported key: {name}")),
    }
}

pub fn vk_name(vk: u32) -> String {
    match vk {
        0x20 => "Space".into(),
        0x13 => "Pause".into(),
        0x91 => "ScrollLock".into(),
        0x14 => "CapsLock".into(),
        0x2d => "Insert".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        0x09 => "Tab".into(),
        0x2e => "Delete".into(),
        0x70..=0x87 => format!("F{}", vk - 0x6f),
        0x30..=0x39 | 0x41..=0x5a => ((vk as u8) as char).to_string(),
        _ => format!("Key(0x{vk:02X})"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub ptt_shortcut: Shortcut,
    pub voice_shortcut: Shortcut,
    pub wake_enabled: bool,
    pub mic_muted: bool,
    pub tts_enabled: bool,
    pub gemini_model: String,
    pub cloud_disclosed: bool,
    pub reduced_motion: bool,
    pub music_reactions: bool,
    pub privacy_mode: bool,
    pub custom_apps: Vec<CustomApp>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ptt_shortcut: Shortcut::default(),
            voice_shortcut: Shortcut {
                ctrl: true,
                alt: true,
                shift: false,
                vk: 0x56, // Ctrl+Alt+V
            },
            wake_enabled: false,
            mic_muted: false,
            tts_enabled: true,
            gemini_model: "models/gemini-live-1".into(),
            cloud_disclosed: false,
            reduced_motion: false,
            music_reactions: true,
            privacy_mode: false,
            custom_apps: Vec::new(),
        }
    }
}

impl Settings {
    pub fn upsert_custom_app(
        &mut self,
        raw_alias: &str,
        path: PathBuf,
    ) -> Result<String, &'static str> {
        let alias = normalize_alias(raw_alias);
        if alias.is_empty() {
            return Err("Enter a short app name such as calculator or discord.");
        }
        if matches!(alias.as_str(), "notepad" | "brave" | "youtube" | "time") {
            return Err("Built-in command names can use the tray executable picker.");
        }
        if !is_valid_exe_path(&path) || !path.is_file() {
            return Err("Choose an existing .exe file.");
        }
        if let Some(existing) = self.custom_apps.iter_mut().find(|a| a.alias == alias) {
            existing.path = path;
        } else {
            self.custom_apps.push(CustomApp {
                alias: alias.clone(),
                path,
            });
        }
        Ok(alias)
    }

    pub fn remove_custom_app(&mut self, raw_alias: &str) -> bool {
        let alias = normalize_alias(raw_alias);
        let before = self.custom_apps.len();
        self.custom_apps.retain(|a| a.alias != alias);
        self.custom_apps.len() != before
    }
    pub fn file_path() -> Option<PathBuf> {
        crate::platform::settings_dir().map(|d| d.join("settings.cfg"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::file_path() else {
            return Self::default();
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        Self::parse_str(&text)
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::file_path().ok_or("LOCALAPPDATA is unavailable")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, self.serialize()).map_err(|e| e.to_string())
    }

    pub fn parse_str(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let k = k.trim();
            let v = v.trim();
            match k {
                "ptt_shortcut" => {
                    if let Ok(sc) = Shortcut::parse(v)
                        && sc.validate_policy().is_ok()
                    {
                        s.ptt_shortcut = sc;
                    }
                }
                "voice_shortcut" => {
                    if let Ok(sc) = Shortcut::parse(v)
                        && sc.validate_policy().is_ok()
                    {
                        s.voice_shortcut = sc;
                    }
                }
                "wake_enabled" => s.wake_enabled = v == "true",
                "mic_muted" => s.mic_muted = v == "true",
                "tts_enabled" => s.tts_enabled = v == "true",
                "gemini_model" if !v.is_empty() => s.gemini_model = v.into(),
                "cloud_disclosed" => s.cloud_disclosed = v == "true",
                "reduced_motion" => s.reduced_motion = v == "true",
                "music_reactions" => s.music_reactions = v == "true",
                "privacy_mode" => s.privacy_mode = v == "true",
                "custom_app" => {
                    if let Some((raw_alias, raw_path)) = v.split_once('|') {
                        let alias = normalize_alias(raw_alias);
                        let path = PathBuf::from(raw_path.trim());
                        if !alias.is_empty()
                            && is_valid_exe_path(&path)
                            && !s.custom_apps.iter().any(|a| a.alias == alias)
                        {
                            s.custom_apps.push(CustomApp { alias, path });
                        }
                    }
                }
                _ => {}
            }
        }
        s
    }

    pub fn serialize(&self) -> String {
        let mut out = format!(
            "ptt_shortcut = {}\nvoice_shortcut = {}\nwake_enabled = {}\nmic_muted = {}\ntts_enabled = {}\ngemini_model = {}\ncloud_disclosed = {}\nreduced_motion = {}\nmusic_reactions = {}\nprivacy_mode = {}\n",
            self.ptt_shortcut.format(),
            self.voice_shortcut.format(),
            self.wake_enabled,
            self.mic_muted,
            self.tts_enabled,
            self.gemini_model,
            self.cloud_disclosed,
            self.reduced_motion,
            self.music_reactions,
            self.privacy_mode
        );
        for app in &self.custom_apps {
            let safe_path = app.path.to_string_lossy().replace(['\r', '\n', '|'], "");
            out.push_str(&format!("custom_app = {}|{}\n", app.alias, safe_path));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_parse_roundtrip_and_policy() {
        let sc = Shortcut::parse("ctrl + shift + f9").unwrap();
        assert_eq!(sc.format(), "Ctrl+Shift+F9");
        assert!(sc.validate_policy().is_ok());

        assert!(Shortcut::parse("A").unwrap().validate_policy().is_err());
        assert!(
            Shortcut::parse("Ctrl+C")
                .unwrap()
                .validate_policy()
                .is_err()
        );
        assert!(
            Shortcut::parse("Ctrl+Alt+Delete")
                .unwrap()
                .validate_policy()
                .is_err()
        );
        assert!(Shortcut::parse("Esc").is_err());
        assert!(Shortcut::parse("F9").unwrap().validate_policy().is_ok());
    }

    #[test]
    fn settings_roundtrip() {
        let s = Settings {
            ptt_shortcut: Shortcut::parse("Ctrl+Shift+Space").unwrap(),
            voice_shortcut: Shortcut::parse("Ctrl+Alt+V").unwrap(),
            wake_enabled: true,
            tts_enabled: false,
            reduced_motion: true,
            custom_apps: vec![CustomApp {
                alias: "code".into(),
                path: PathBuf::from(r"C:\Program Files\Code\Code.exe"),
            }],
            ..Default::default()
        };
        let parsed = Settings::parse_str(&s.serialize());
        assert_eq!(parsed, s);
    }
}
