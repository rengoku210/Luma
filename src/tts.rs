use crate::platform::wide;
use std::{
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Media::Speech::{
            ISpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SPRS_DONE, SPVOICESTATUS,
            SpVoice,
        },
        System::Com::{
            CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
        },
    },
    core::PCWSTR,
};

const MAX_SPOKEN_CHARS: usize = 240;

#[derive(Clone)]
pub struct TtsState {
    pub speaking: Arc<AtomicBool>,
    last_done: Arc<MutexEpoch>,
}

struct MutexEpoch {
    epoch: Instant,
    finished_ms: AtomicU64,
}

impl TtsState {
    fn new() -> Self {
        Self {
            speaking: Arc::new(AtomicBool::new(false)),
            last_done: Arc::new(MutexEpoch {
                epoch: Instant::now(),
                finished_ms: AtomicU64::new(0),
            }),
        }
    }

    pub fn is_speaking(&self) -> bool {
        self.speaking.load(Ordering::Acquire)
    }

    pub fn recently_spoke(&self, guard_ms: u64) -> bool {
        if self.is_speaking() {
            return true;
        }
        let finished = self.last_done.finished_ms.load(Ordering::Acquire);
        if finished == 0 {
            return false;
        }
        let now = self.last_done.epoch.elapsed().as_millis() as u64 + 1;
        now.saturating_sub(finished) <= guard_ms
    }

    fn mark_finished(&self) {
        self.speaking.store(false, Ordering::Release);
        let now = self.last_done.epoch.elapsed().as_millis() as u64 + 1;
        self.last_done.finished_ms.store(now, Ordering::Release);
    }
}

enum Cmd {
    Speak { epoch: u64, text: String },
    Stop,
    Shutdown,
}

pub struct TtsHandle {
    tx: mpsc::Sender<Cmd>,
    epoch: Arc<AtomicU64>,
    pub state: TtsState,
    worker: Option<JoinHandle<()>>,
}

impl TtsHandle {
    pub fn spawn(notify_hwnd: isize, done_msg: u32) -> Self {
        let (tx, rx) = mpsc::channel();
        let epoch = Arc::new(AtomicU64::new(0));
        let state = TtsState::new();
        let epoch_w = Arc::clone(&epoch);
        let state_w = state.clone();
        let worker = thread::spawn(move || {
            tts_worker(rx, epoch_w, state_w, notify_hwnd, done_msg);
        });
        Self {
            tx,
            epoch,
            state,
            worker: Some(worker),
        }
    }

    pub fn speak(&self, raw: &str) {
        let text = summarize_spoken_text(raw);
        if text.is_empty() {
            return;
        }
        let epoch = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.tx.send(Cmd::Speak { epoch, text });
    }

    pub fn stop_now(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.state.mark_finished();
        let _ = self.tx.send(Cmd::Stop);
    }
}

impl Drop for TtsHandle {
    fn drop(&mut self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self.tx.send(Cmd::Shutdown);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

pub fn summarize_spoken_text(raw: &str) -> String {
    let cleaned = raw
        .trim()
        .trim_start_matches(|c: char| c == '#' || c.is_ascii_digit() || c == '·' || c == ' ')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.len() <= MAX_SPOKEN_CHARS {
        return cleaned;
    }
    let slice = &cleaned[..MAX_SPOKEN_CHARS];
    let cut = slice.rfind(' ').unwrap_or(MAX_SPOKEN_CHARS);
    format!("{}…", &slice[..cut])
}

fn tts_worker(
    rx: mpsc::Receiver<Cmd>,
    epoch: Arc<AtomicU64>,
    state: TtsState,
    notify_hwnd: isize,
    done_msg: u32,
) {
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let voice: Option<ISpVoice> = CoCreateInstance(&SpVoice, None, CLSCTX_ALL).ok();
        let speak_flags = (SPF_ASYNC.0 | SPF_IS_NOT_XML.0 | SPF_PURGEBEFORESPEAK.0) as u32;
        let purge_flags = (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32;
        let empty = wide("");

        let mut pending: Option<Cmd> = None;
        while let Some(cmd) = pending.take().or_else(|| rx.recv().ok()) {
            match cmd {
                Cmd::Shutdown => {
                    if let Some(v) = &voice {
                        let _ = v.Speak(PCWSTR(empty.as_ptr()), purge_flags, None);
                    }
                    state.mark_finished();
                    break;
                }
                Cmd::Stop => {
                    if let Some(v) = &voice {
                        let _ = v.Speak(PCWSTR(empty.as_ptr()), purge_flags, None);
                    }
                    let was_speaking = state.is_speaking();
                    state.mark_finished();
                    if was_speaking && notify_hwnd != 0 && done_msg != 0 {
                        windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                            notify_hwnd as _,
                            done_msg,
                            0,
                            0,
                        );
                    }
                }
                Cmd::Speak {
                    epoch: my_epoch,
                    text,
                } => {
                    if epoch.load(Ordering::Acquire) != my_epoch {
                        state.mark_finished();
                        continue;
                    }
                    let Some(v) = &voice else {
                        state.mark_finished();
                        if notify_hwnd != 0 && done_msg != 0 {
                            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                                notify_hwnd as _,
                                done_msg,
                                0,
                                0,
                            );
                        }
                        continue;
                    };
                    state.speaking.store(true, Ordering::Release);
                    let wtext = wide(&text);
                    if v.Speak(PCWSTR(wtext.as_ptr()), speak_flags, None).is_ok() {
                        'wait: loop {
                            if epoch.load(Ordering::Acquire) != my_epoch {
                                let _ = v.Speak(PCWSTR(empty.as_ptr()), purge_flags, None);
                                break;
                            }
                            let _ = v.WaitUntilDone(35);
                            let mut status: SPVOICESTATUS = std::mem::zeroed();
                            if v.GetStatus(&mut status, null_mut()).is_err()
                                || status.dwRunningState == SPRS_DONE.0 as u32
                            {
                                break;
                            }
                            if let Ok(next) = rx.try_recv() {
                                let _ = v.Speak(PCWSTR(empty.as_ptr()), purge_flags, None);
                                pending = Some(next);
                                break 'wait;
                            }
                            thread::sleep(Duration::from_millis(5));
                        }
                    }
                    state.mark_finished();
                    if notify_hwnd != 0 && done_msg != 0 {
                        windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                            notify_hwnd as _,
                            done_msg,
                            1,
                            0,
                        );
                    }
                }
            }
        }
        drop(voice);
        if com.is_ok() {
            CoUninitialize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_reply_concisely() {
        assert_eq!(summarize_spoken_text("#12 · It's 14:30."), "It's 14:30.");
        let long = "hello ".repeat(60);
        let short = summarize_spoken_text(&long);
        assert!(short.len() <= MAX_SPOKEN_CHARS + 4);
        assert!(short.ends_with('…'));
    }

    #[test]
    fn spvoice_speaks_and_interrupts_cleanly() {
        let tts = TtsHandle::spawn(0, 0);
        tts.speak("This is a longer local speech verification test phrase.");
        thread::sleep(Duration::from_millis(120));
        tts.stop_now();
        thread::sleep(Duration::from_millis(120));
        assert!(!tts.state.is_speaking());
    }
}
