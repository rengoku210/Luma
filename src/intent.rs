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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Time,
    Launch(App),
    YouTube,
}

pub fn parse(input: &str) -> Result<Intent, &'static str> {
    let normalized = input
        .trim()
        .trim_end_matches(['?', '.', '!'])
        .replace('’', "'")
        .to_ascii_lowercase();
    let words = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    match words.as_str() {
        "time" | "what time is it" | "what's the time" | "what is the time" => Ok(Intent::Time),
        "open notepad" | "launch notepad" => Ok(Intent::Launch(App::Notepad)),
        "open brave" | "launch brave" | "open brave browser" => Ok(Intent::Launch(App::Brave)),
        "open youtube"
        | "open youtube in brave"
        | "open brave and open youtube"
        | "open brave and youtube" => Ok(Intent::YouTube),
        _ => Err("Try: What time is it? Open Notepad. Open Brave. Open YouTube in Brave."),
    }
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
    }
}
