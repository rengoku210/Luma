use crate::settings::CustomApp;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum App {
    Notepad,
    Brave,
}

impl App {
    pub fn name(self) -> &'static str {
        match self {
            Self::Notepad => "Notepad",
            Self::Brave => "Brave",
        }
    }
    pub fn exe(self) -> &'static str {
        match self {
            Self::Notepad => "notepad.exe",
            Self::Brave => "brave.exe",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    Time,
    Launch(App),
    YouTube,
    Custom { alias: String, path: PathBuf },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceInput {
    Intent(Intent),
    StopSpeaking,
    MuteMic,
    Conversation(String),
}

fn normalize_phrase(input: &str) -> String {
    input
        .trim()
        .trim_end_matches(['?', '.', '!'])
        .replace('’', "'")
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn has_unsafe_command_chars(text: &str) -> bool {
    text.contains([';', '|', '&', '/', '\\', '.'])
}

#[cfg(test)]
pub fn parse(input: &str) -> Result<Intent, &'static str> {
    parse_with_custom(input, &[])
        .map_err(|_| "Try: What time is it? Open Notepad. Open Brave. Open YouTube in Brave.")
}

pub fn parse_with_custom(input: &str, custom_apps: &[CustomApp]) -> Result<Intent, String> {
    let words = normalize_phrase(input);
    match words.as_str() {
        "time" | "what time is it" | "what's the time" | "what is the time" => Ok(Intent::Time),
        "open notepad" | "launch notepad" => Ok(Intent::Launch(App::Notepad)),
        "open brave" | "launch brave" | "open brave browser" => Ok(Intent::Launch(App::Brave)),
        "open youtube"
        | "open youtube in brave"
        | "open brave and open youtube"
        | "open brave and youtube" => Ok(Intent::YouTube),
        _ => parse_custom_app(&words, custom_apps),
    }
}

fn parse_custom_app(words: &str, custom_apps: &[CustomApp]) -> Result<Intent, String> {
    let target = words
        .strip_prefix("open ")
        .or_else(|| words.strip_prefix("launch "))
        .or_else(|| words.strip_prefix("start "));
    let Some(target) = target.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(
            "Try: What time is it? Open Notepad. Open Brave. Open YouTube in Brave.".into(),
        );
    };
    if has_unsafe_command_chars(target) {
        return Err("Only known apps or saved Settings aliases can be opened.".into());
    }
    if let Some(found) = custom_apps.iter().find(|a| a.alias == target) {
        return Ok(Intent::Custom {
            alias: found.alias.clone(),
            path: found.path.clone(),
        });
    }
    let mut matches: Vec<String> = Vec::new();
    for builtin in ["notepad", "brave", "youtube"] {
        if builtin.starts_with(target) {
            matches.push(builtin.to_string());
        }
    }
    for app in custom_apps {
        if app.alias.starts_with(target) || app.alias.split_whitespace().any(|w| w == target) {
            matches.push(app.alias.clone());
        }
    }
    if matches.len() > 1 {
        let shown = matches
            .into_iter()
            .take(3)
            .collect::<Vec<_>>()
            .join(", or ");
        return Err(format!(
            "Multiple apps match '{target}'. Did you mean Open {shown}?"
        ));
    }
    if let Some(single) = matches.first() {
        return match single.as_str() {
            "notepad" => Ok(Intent::Launch(App::Notepad)),
            "brave" => Ok(Intent::Launch(App::Brave)),
            "youtube" => Ok(Intent::YouTube),
            _ => {
                let app = custom_apps.iter().find(|a| &a.alias == single).unwrap();
                Ok(Intent::Custom {
                    alias: app.alias.clone(),
                    path: app.path.clone(),
                })
            }
        };
    }
    Err(format!(
        "I don't know '{target}'. Add it in Settings -> Custom Apps, or say Open Notepad / Open Brave."
    ))
}

pub fn parse_chat_prompt(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in ["ask ", "chat ", "hey futaba ", "futaba "] {
        if lower.starts_with(prefix) {
            let rest = trimmed[prefix.len()..].trim();
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
    }
    None
}

pub fn parse_voice(input: &str, custom_apps: &[CustomApp]) -> Result<VoiceInput, String> {
    let words = normalize_phrase(input);
    if words.is_empty() {
        return Err("Didn't catch a command.".into());
    }
    if matches!(
        words.as_str(),
        "stop" | "stop talking" | "be quiet" | "quiet" | "shut up" | "cancel" | "cancel speech"
    ) {
        return Ok(VoiceInput::StopSpeaking);
    }
    if matches!(words.as_str(), "mute" | "mute mic" | "mute microphone") {
        return Ok(VoiceInput::MuteMic);
    }
    if words.starts_with("open ") || words.starts_with("launch ") || words.starts_with("start ") {
        return parse_with_custom(&words, custom_apps).map(VoiceInput::Intent);
    }
    if let Ok(intent) = parse_with_custom(&words, custom_apps) {
        return Ok(VoiceInput::Intent(intent));
    }
    Ok(VoiceInput::Conversation(input.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aliases_are_explicit() {
        for text in [
            "Open YouTube in Brave",
            "open Brave and open YouTube",
            " OPEN   YOUTUBE! ",
        ] {
            assert_eq!(parse(text), Ok(Intent::YouTube));
        }
        assert_eq!(parse("What time is it?"), Ok(Intent::Time));
        assert_eq!(parse("What’s the time?"), Ok(Intent::Time));
        for text in [
            "open chrome",
            "open brave; calc",
            "open notepad.exe",
            "open youtube.com/evil",
            "close brave",
        ] {
            assert!(parse(text).is_err());
        }

        let custom = vec![
            CustomApp {
                alias: "code".into(),
                path: PathBuf::from(r"C:\Apps\Code.exe"),
            },
            CustomApp {
                alias: "code insiders".into(),
                path: PathBuf::from(r"C:\Apps\CodeInsiders.exe"),
            },
            CustomApp {
                alias: "discord".into(),
                path: PathBuf::from(r"C:\Apps\Discord.exe"),
            },
        ];
        assert_eq!(
            parse_with_custom("Open Discord", &custom),
            Ok(Intent::Custom {
                alias: "discord".into(),
                path: PathBuf::from(r"C:\Apps\Discord.exe"),
            })
        );
        let ambig = parse_with_custom("open code", &custom);
        assert_eq!(
            ambig,
            Ok(Intent::Custom {
                alias: "code".into(),
                path: PathBuf::from(r"C:\Apps\Code.exe"),
            })
        );
        let partial_ambig = parse_with_custom(
            "open code",
            &[
                CustomApp {
                    alias: "code main".into(),
                    path: PathBuf::from(r"C:\Apps\Code.exe"),
                },
                CustomApp {
                    alias: "code insiders".into(),
                    path: PathBuf::from(r"C:\Apps\CodeInsiders.exe"),
                },
            ],
        );
        assert!(partial_ambig.unwrap_err().contains("Did you mean"));
        assert!(parse_with_custom("open calc; whoami", &custom).is_err());
        assert_eq!(
            parse_voice("tell me about rust", &custom),
            Ok(VoiceInput::Conversation("tell me about rust".into()))
        );
        assert_eq!(
            parse_voice("mute microphone", &custom),
            Ok(VoiceInput::MuteMic)
        );
        assert_eq!(
            parse_voice("be quiet", &custom),
            Ok(VoiceInput::StopSpeaking)
        );
        assert_eq!(
            parse_chat_prompt("ask what is rust"),
            Some("what is rust".into())
        );
        assert_eq!(parse_chat_prompt("open chrome"), None);
    }
}
