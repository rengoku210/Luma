use crate::intent::{App, Intent};
use std::path::PathBuf;

pub const YOUTUBE: &str = "https://www.youtube.com/";
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Requested,
    Dispatched,
    Confirmed,
    Unverified,
    Failed,
    Cancelled { dispatched: bool },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub handle: usize,
    pub pid: u32,
}

pub trait Adapter {
    fn time(&self) -> String;
    fn resolve(&self, app: App) -> Option<PathBuf>;
    fn resolve_custom(&self, path: &std::path::Path) -> Option<PathBuf> {
        (path.is_absolute()
            && path.is_file()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe")))
        .then(|| path.to_path_buf())
    }
    fn windows(&self, path: &std::path::Path) -> Vec<Window>;
    fn launch(&mut self, path: &std::path::Path, args: &[&str]) -> Result<(), String>;
}

pub struct Request {
    pub id: u64,
    pub status: Status,
    pub reply: String,
    intent: Intent,
    path: Option<PathBuf>,
    baseline: Vec<Window>,
}
impl Request {
    pub fn new(id: u64, intent: Intent) -> Self {
        Self {
            id,
            intent,
            status: Status::Requested,
            reply: String::new(),
            path: None,
            baseline: vec![],
        }
    }
    pub fn start(&mut self, adapter: &mut impl Adapter) {
        if self.status != Status::Requested {
            return;
        }
        if self.intent == Intent::Time {
            self.reply = format!("It's {}.", adapter.time());
            self.status = Status::Confirmed;
            return;
        }
        let (name, path): (String, Option<PathBuf>) = match &self.intent {
            Intent::Launch(app) => (app.name().into(), adapter.resolve(*app)),
            Intent::YouTube => (App::Brave.name().into(), adapter.resolve(App::Brave)),
            Intent::Custom { alias, path } => (alias.clone(), adapter.resolve_custom(path)),
            Intent::Time => unreachable!(),
        };
        let Some(path) = path else {
            self.status = Status::Failed;
            self.reply = match &self.intent {
                Intent::YouTube => {
                    "I couldn't find Brave. Choose Brave's executable from the tray menu before opening YouTube."
                        .into()
                }
                Intent::Custom { alias, .. } => format!(
                    "Saved executable for '{alias}' is missing. Pick it again in Settings."
                ),
                _ => format!(
                    "I couldn't find {name}. Choose its executable from the tray menu."
                ),
            };
            return;
        };
        self.baseline = adapter.windows(&path);
        let args: &[&str] = if self.intent == Intent::YouTube {
            &[YOUTUBE]
        } else {
            &[]
        };
        match adapter.launch(&path, args) {
            Ok(()) => {
                self.status = Status::Dispatched;
                self.reply = format!("Sent the request to {name}. Checking for a window…");
                self.path = Some(path);
            }
            Err(error) => {
                self.status = Status::Failed;
                self.reply = format!("I couldn't start {name}: {error}");
            }
        }
    }
    // The caller supplies monotonic elapsed time. Checking never redispatches.
    pub fn observe(&mut self, adapter: &impl Adapter, elapsed_ms: u128) {
        if self.status != Status::Dispatched {
            return;
        }
        let windows = adapter.windows(self.path.as_ref().unwrap());
        let new_window = windows.iter().any(|w| !self.baseline.contains(w));
        let launch_name = match &self.intent {
            Intent::Launch(app) => Some(app.name().to_string()),
            Intent::Custom { alias, .. } => Some(alias.clone()),
            _ => None,
        };
        if let Some(name) = &launch_name
            && new_window
        {
            self.status = Status::Confirmed;
            self.reply = format!("A new {name} window appeared.");
            return;
        }
        if elapsed_ms < 5000 {
            return;
        }
        if self.intent == Intent::YouTube {
            self.status = Status::Unverified;
            self.reply = if windows.is_empty() {
                "I sent YouTube to Brave, but I couldn't see a Brave window.".into()
            } else {
                "I sent YouTube to Brave. I couldn't verify the tab.".into()
            };
        } else if let Some(name) = launch_name {
            if windows.iter().any(|w| self.baseline.contains(w)) {
                self.status = Status::Confirmed;
                self.reply = format!("{name} is already running; I can see its existing window.");
            } else {
                self.status = Status::Unverified;
                self.reply = format!("I sent the request to {name}. I couldn't confirm a window.");
            }
        }
    }
    pub fn cancel(&mut self) {
        match self.status {
            Status::Requested | Status::Dispatched => {
                let dispatched = self.status == Status::Dispatched;
                self.status = Status::Cancelled { dispatched };
                self.reply = if dispatched {
                    "Stopped checking. The request was already sent; I won't close the app."
                } else {
                    "Cancelled before sending."
                }
                .into();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fake {
        missing: bool,
        fail: bool,
        windows: Vec<Window>,
        calls: Vec<Vec<String>>,
    }
    impl Adapter for Fake {
        fn time(&self) -> String {
            "09:07".into()
        }
        fn resolve(&self, _: App) -> Option<PathBuf> {
            (!self.missing).then(|| PathBuf::from("trusted.exe"))
        }
        fn windows(&self, _: &std::path::Path) -> Vec<Window> {
            self.windows.clone()
        }
        fn launch(&mut self, _: &std::path::Path, args: &[&str]) -> Result<(), String> {
            self.calls
                .push(args.iter().map(|s| s.to_string()).collect());
            if self.fail {
                Err("access denied".into())
            } else {
                Ok(())
            }
        }
    }
    fn fake() -> Fake {
        Fake {
            missing: false,
            fail: false,
            windows: vec![],
            calls: vec![],
        }
    }
    fn window() -> Window {
        Window { handle: 42, pid: 8 }
    }
    #[test]
    fn local_clock() {
        let mut r = Request::new(1, Intent::Time);
        let mut f = fake();
        r.start(&mut f);
        assert_eq!(r.reply, "It's 09:07.");
        assert!(f.calls.is_empty());
    }
    #[test]
    fn youtube_never_claims_page_success() {
        for existing in [false, true] {
            let mut f = fake();
            if existing {
                f.windows.push(window());
            }
            let mut r = Request::new(2, Intent::YouTube);
            r.start(&mut f);
            f.windows.push(Window { handle: 43, pid: 8 });
            r.observe(&f, 100);
            assert_eq!(r.status, Status::Dispatched);
            r.observe(&f, 5000);
            r.observe(&f, 9000);
            r.start(&mut f);
            assert_eq!(r.status, Status::Unverified);
            assert_eq!(f.calls, vec![vec![YOUTUBE.to_string()]]);
            assert!(r.reply.contains("couldn't verify the tab"));
        }
    }
    #[test]
    fn new_window_and_duplicate_events() {
        let mut f = fake();
        let mut r = Request::new(1, Intent::Launch(App::Notepad));
        r.start(&mut f);
        f.windows.push(window());
        r.observe(&f, 200);
        r.observe(&f, 300);
        assert_eq!(r.status, Status::Confirmed);
        assert_eq!(f.calls.len(), 1);
    }
    #[test]
    fn existing_window_is_not_new_window() {
        let mut f = fake();
        f.windows.push(window());
        let mut r = Request::new(1, Intent::Launch(App::Brave));
        r.start(&mut f);
        r.observe(&f, 5000);
        assert!(r.reply.contains("already running"));
    }
    #[test]
    fn missing_and_os_error() {
        for missing in [true, false] {
            let mut f = fake();
            f.missing = missing;
            f.fail = true;
            let mut r = Request::new(1, Intent::YouTube);
            r.start(&mut f);
            assert_eq!(r.status, Status::Failed);
            assert_eq!(f.calls.len(), usize::from(!missing));
        }
    }
    #[test]
    fn slow_or_rapid_exit_is_unverified_no_retry() {
        let mut f = fake();
        let mut r = Request::new(1, Intent::Launch(App::Brave));
        r.start(&mut f);
        r.observe(&f, 4999);
        assert_eq!(r.status, Status::Dispatched);
        r.observe(&f, 5000);
        f.windows.push(window());
        r.observe(&f, 6000);
        r.start(&mut f);
        assert_eq!(r.status, Status::Unverified);
        assert_eq!(f.calls.len(), 1);
    }
    #[test]
    fn cancellation_before_and_after_dispatch() {
        for dispatch in [false, true] {
            let mut f = fake();
            let mut r = Request::new(7, Intent::YouTube);
            if dispatch {
                r.start(&mut f);
            }
            r.cancel();
            f.windows.push(window());
            r.start(&mut f);
            r.observe(&f, 5000);
            assert_eq!(
                r.status,
                Status::Cancelled {
                    dispatched: dispatch
                }
            );
            assert_eq!(f.calls.len(), usize::from(dispatch));
        }
    }
    #[test]
    fn youtube_without_visible_brave_window_stays_unverified_and_honest() {
        let mut f = fake();
        let mut r = Request::new(9, Intent::YouTube);
        r.start(&mut f);
        r.observe(&f, 5000);
        assert_eq!(r.status, Status::Unverified);
        assert!(r.reply.contains("couldn't see a Brave window"));
    }
}
