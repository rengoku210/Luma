use crate::{
    audio::{self, AudioError, SAMPLE_RATE, read_packet, rms_i16, wipe_pcm},
    speech,
    tts::TtsState,
};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

const RING_CAP: usize = (SAMPLE_RATE as usize) * 3; // 3.0s RAM-only pre-roll (~96 KiB)
const FRAME_SAMPLES: usize = (SAMPLE_RATE as usize) / 10; // 100ms RMS frames
const WAKE_COOLDOWN_MS: u64 = 1800;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicStatus {
    Off,
    Muted,
    WakeListening,
    Dictating,
    VoiceCommand,
}

impl MicStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Mic off",
            Self::Muted => "Mic muted (hard mute)",
            Self::WakeListening => "Wake active (\"Hey Futaba\")",
            Self::Dictating => "Dictating",
            Self::VoiceCommand => "Listening for command",
        }
    }
}

pub struct RingBuffer {
    data: VecDeque<i16>,
    cap: usize,
}

impl RingBuffer {
    pub fn new(cap: usize) -> Self {
        Self {
            data: VecDeque::with_capacity(cap),
            cap,
        }
    }

    pub fn push_slice(&mut self, samples: &[i16]) {
        for &s in samples {
            if self.data.len() == self.cap {
                self.data.pop_front();
            }
            self.data.push_back(s);
        }
    }

    pub fn snapshot(&self, max_samples: usize) -> Vec<i16> {
        let take = self.data.len().min(max_samples);
        let skip = self.data.len() - take;
        self.data.iter().skip(skip).copied().collect()
    }

    pub fn wipe(&mut self) {
        for s in self.data.iter_mut() {
            *s = 0;
        }
        self.data.clear();
    }
}

pub struct SpeechGate {
    noise_floor: f32,
    active_frames: u32,
    silent_frames: u32,
    cooldown_frames: u32,
}

impl SpeechGate {
    pub fn new() -> Self {
        Self {
            noise_floor: 180.0,
            active_frames: 0,
            silent_frames: 0,
            cooldown_frames: 0,
        }
    }

    pub fn reset(&mut self) {
        self.active_frames = 0;
        self.silent_frames = 0;
    }

    /// Feed one 100ms frame. Returns `Some(sample_count)` when a wake burst should be checked.
    pub fn push_frame(&mut self, frame: &[i16]) -> Option<usize> {
        if self.cooldown_frames > 0 {
            self.cooldown_frames -= 1;
        }
        let rms = rms_i16(frame);
        let threshold = (self.noise_floor * 2.5).max(420.0);
        if rms > threshold {
            self.active_frames += 1;
            self.silent_frames = 0;
            if self.active_frames >= 18 && self.cooldown_frames == 0 {
                self.cooldown_frames = (WAKE_COOLDOWN_MS / 100) as u32;
                let samples = ((self.active_frames + 4) as usize * FRAME_SAMPLES).min(RING_CAP);
                self.reset();
                return Some(samples);
            }
            return None;
        }

        // Adapt noise floor slowly during background quiet frames.
        self.noise_floor = (self.noise_floor * 0.92 + rms * 0.08).clamp(80.0, 900.0);
        if self.active_frames > 0 {
            self.silent_frames += 1;
            if self.silent_frames >= 3 {
                if self.active_frames >= 4 && self.cooldown_frames == 0 {
                    self.cooldown_frames = (WAKE_COOLDOWN_MS / 100) as u32;
                    let samples = ((self.active_frames + 6) as usize * FRAME_SAMPLES).min(RING_CAP);
                    self.reset();
                    return Some(samples);
                }
                self.reset();
            }
        }
        None
    }
}

/// Normalize speech transcript and detect the wake phrase `"Hey Futaba"`.
/// Returns `Some(trailing_command)` if matched (`""` when only the wake phrase was spoken).
pub fn match_wake_phrase(transcript: &str) -> Option<String> {
    let cleaned = transcript
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '\'' || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect::<String>();
    let tokens: Vec<&str> = cleaned.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }
    const WAKE_NAMES: &[&str] = &[
        "futaba", "futava", "futuba", "futabba", "futtana", "photoba",
    ];
    for i in 0..tokens.len() {
        if i + 1 < tokens.len()
            && matches!(tokens[i], "hey" | "hay" | "a" | "ok" | "hi")
            && WAKE_NAMES.contains(&tokens[i + 1])
        {
            return Some(tokens[i + 2..].join(" "));
        }
        // SAPI occasionally drops "hey" on close-mic utterances when stressed, or joins "heyfutaba".
        if WAKE_NAMES.contains(&tokens[i]) && tokens.len() >= 2 && i == 0 {
            return Some(tokens[1..].join(" "));
        }
    }
    None
}

pub fn strip_wake_prefix(transcript: &str) -> String {
    if let Some(rest) = match_wake_phrase(transcript) {
        return rest;
    }
    transcript.trim().to_string()
}

pub fn check_wake_pcm(samples: &[i16]) -> Option<String> {
    if samples.len() < (SAMPLE_RATE as usize / 3) {
        return None;
    }
    if rms_i16(samples) < 220.0 {
        return None;
    }
    let (rule_id, conf, after_sample) = speech::detect_wake_pcm(samples).ok()??;
    if rule_id != 1 || conf < 0.45 {
        return None;
    }
    let start = after_sample.min(samples.len());
    let trailing = if samples.len() - start >= (SAMPLE_RATE as usize / 2) {
        speech::transcribe_pcm(&samples[start..]).unwrap_or_default()
    } else {
        String::new()
    };
    Some(trailing)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WakeMode {
    Stopped = 0,
    Paused = 1,
    Active = 2,
}

pub struct WakeHandle {
    mode: Arc<AtomicU8>,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl WakeHandle {
    pub fn spawn(notify_hwnd: isize, wake_msg: u32, error_msg: u32, tts: TtsState) -> Self {
        let mode = Arc::new(AtomicU8::new(WakeMode::Stopped as u8));
        let shutdown = Arc::new(AtomicBool::new(false));
        let mode_w = Arc::clone(&mode);
        let shutdown_w = Arc::clone(&shutdown);
        let worker = thread::spawn(move || {
            wake_loop(notify_hwnd, wake_msg, error_msg, mode_w, shutdown_w, tts);
        });
        Self {
            mode,
            shutdown,
            worker: Some(worker),
        }
    }

    /// Enable wake monitoring only when user opted in, hard mute is off, and no foreground capture owns the mic.
    pub fn sync_state(&self, wake_enabled: bool, mic_muted: bool, busy: bool) {
        let target = if !wake_enabled || mic_muted {
            WakeMode::Stopped
        } else if busy {
            WakeMode::Paused
        } else {
            WakeMode::Active
        };
        self.mode.store(target as u8, Ordering::Release);
    }
}

impl Drop for WakeHandle {
    fn drop(&mut self) {
        self.mode.store(WakeMode::Stopped as u8, Ordering::Release);
        self.shutdown.store(true, Ordering::Release);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn post_ui(hwnd: isize, msg: u32, w: usize, l: isize) {
    if hwnd != 0 && msg != 0 {
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd as _, msg, w, l);
        }
    }
}

fn wake_loop(
    notify_hwnd: isize,
    wake_msg: u32,
    error_msg: u32,
    mode: Arc<AtomicU8>,
    shutdown: Arc<AtomicBool>,
    tts: TtsState,
) {
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut ring = RingBuffer::new(RING_CAP);
        let mut gate = SpeechGate::new();
        let mut accum: Vec<i16> = Vec::with_capacity(FRAME_SAMPLES * 2);

        while !shutdown.load(Ordering::Acquire) {
            if mode.load(Ordering::Acquire) != WakeMode::Active as u8 {
                ring.wipe();
                gate.reset();
                accum.clear();
                thread::sleep(Duration::from_millis(80));
                continue;
            }

            let Ok((client, capture)) = audio::open_capture_client() else {
                post_ui(notify_hwnd, error_msg, 0, 0);
                thread::sleep(Duration::from_millis(1200));
                continue;
            };
            if client.Start().is_err() {
                drop(capture);
                drop(client);
                thread::sleep(Duration::from_millis(800));
                continue;
            }

            while !shutdown.load(Ordering::Acquire)
                && mode.load(Ordering::Acquire) == WakeMode::Active as u8
            {
                let mut got_packet = false;
                let res = read_packet(&capture, &mut |slice| {
                    got_packet = true;
                    if tts.recently_spoke(480) {
                        ring.wipe();
                        gate.reset();
                        accum.clear();
                        return;
                    }
                    ring.push_slice(slice);
                    accum.extend_from_slice(slice);
                });
                match res {
                    Ok(true) => {
                        while accum.len() >= FRAME_SAMPLES {
                            let burst = gate.push_frame(&accum[..FRAME_SAMPLES]);
                            accum.drain(..FRAME_SAMPLES);
                            if let Some(count) = burst
                                && mode.load(Ordering::Acquire) == WakeMode::Active as u8
                                && !tts.recently_spoke(480)
                            {
                                let mut snap = ring.snapshot(count);
                                if let Some(trailing) = check_wake_pcm(&snap) {
                                    wipe_pcm(&mut snap);
                                    ring.wipe();
                                    gate.reset();
                                    let boxed = Box::into_raw(Box::new(trailing)) as isize;
                                    post_ui(notify_hwnd, wake_msg, 0, boxed);
                                    break;
                                }
                                wipe_pcm(&mut snap);
                            }
                        }
                    }
                    Ok(false) => thread::sleep(Duration::from_millis(35)),
                    Err(_) => break,
                }
                if !got_packet {
                    thread::sleep(Duration::from_millis(20));
                }
            }

            let _ = client.Stop();
            drop(capture);
            drop(client);
            ring.wipe();
            gate.reset();
            accum.clear();
        }

        if com.is_ok() {
            CoUninitialize();
        }
    }
}

pub struct VoiceCapture {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl VoiceCapture {
    /// Records one bounded spoken command (up to `max_ms`, auto-stopping after ~750ms trailing silence).
    pub fn start(
        max_ms: u64,
        on_done: impl FnOnce(Result<Vec<i16>, AudioError>) + Send + 'static,
    ) -> Result<Self, AudioError> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_w = Arc::clone(&stop);
        let (ready_tx, ready_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            capture_command_thread(stop_w, max_ms, ready_tx, on_done);
        });
        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(Self {
                stop,
                worker: Some(worker),
            }),
            Ok(Err(e)) => {
                stop.store(true, Ordering::Release);
                let _ = worker.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::Release);
                let _ = worker.join();
                Err(AudioError::Other("Timed out opening microphone.".into()))
            }
        }
    }

    pub fn cancel(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl Drop for VoiceCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn capture_command_thread(
    stop: Arc<AtomicBool>,
    max_ms: u64,
    ready: mpsc::Sender<Result<(), AudioError>>,
    on_done: impl FnOnce(Result<Vec<i16>, AudioError>),
) {
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED);
        let (client, capture) = match audio::open_capture_client() {
            Ok(pair) => {
                let _ = ready.send(Ok(()));
                pair
            }
            Err(e) => {
                let _ = ready.send(Err(e));
                if com.is_ok() {
                    CoUninitialize();
                }
                return;
            }
        };
        if let Err(e) = client.Start().map_err(audio::map_hr) {
            on_done(Err(e));
            if com.is_ok() {
                CoUninitialize();
            }
            return;
        }

        let started = Instant::now();
        let mut samples = Vec::with_capacity(SAMPLE_RATE as usize * 5);
        let mut frame = Vec::with_capacity(FRAME_SAMPLES * 2);
        let mut heard_speech = false;
        let mut silent_frames = 0u32;
        let mut err_out: Option<AudioError> = None;

        while !stop.load(Ordering::Acquire) && started.elapsed().as_millis() < max_ms as u128 {
            match read_packet(&capture, &mut |slice| {
                samples.extend_from_slice(slice);
                frame.extend_from_slice(slice);
            }) {
                Ok(true) => {
                    while frame.len() >= FRAME_SAMPLES {
                        let rms = rms_i16(&frame[..FRAME_SAMPLES]);
                        frame.drain(..FRAME_SAMPLES);
                        if rms > 360.0 {
                            heard_speech = true;
                            silent_frames = 0;
                        } else if heard_speech {
                            silent_frames += 1;
                        }
                    }
                    if heard_speech && silent_frames >= 7 {
                        break;
                    }
                }
                Ok(false) => thread::sleep(Duration::from_millis(15)),
                Err(e) => {
                    err_out = Some(e);
                    break;
                }
            }
        }

        let _ = client.Stop();
        drop(capture);
        drop(client);
        if com.is_ok() {
            CoUninitialize();
        }
        if stop.load(Ordering::Acquire) {
            wipe_pcm(&mut samples);
            return;
        }
        if let Some(e) = err_out {
            wipe_pcm(&mut samples);
            on_done(Err(e));
        } else {
            on_done(Ok(samples));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_phrase_matching_and_false_wake_rejection() {
        assert_eq!(match_wake_phrase("Hey Futaba"), Some(String::new()));
        assert_eq!(
            match_wake_phrase("Hey, Futaba! Open Notepad."),
            Some("open notepad".into())
        );
        assert_eq!(match_wake_phrase("hello world"), None);
        assert_eq!(match_wake_phrase("hey siri open notepad"), None);
        assert_eq!(match_wake_phrase("open notepad"), None);
    }

    #[test]
    fn ring_buffer_bounds_and_wipes_ram() {
        let mut ring = RingBuffer::new(4);
        ring.push_slice(&[10, 20, 30, 40, 50]);
        assert_eq!(ring.snapshot(10), vec![20, 30, 40, 50]);
        assert_eq!(ring.snapshot(2), vec![40, 50]);
        ring.wipe();
        assert!(ring.snapshot(10).is_empty());
    }

    #[test]
    fn speech_gate_ignores_silence_and_triggers_on_burst() {
        let mut gate = SpeechGate::new();
        let silence = vec![5i16; FRAME_SAMPLES];
        for _ in 0..30 {
            assert_eq!(gate.push_frame(&silence), None);
        }
        let burst = vec![2400i16; FRAME_SAMPLES];
        for _ in 0..6 {
            assert_eq!(gate.push_frame(&burst), None);
        }
        for _ in 0..2 {
            assert_eq!(gate.push_frame(&silence), None);
        }
        assert!(gate.push_frame(&silence).is_some());
    }

    #[test]
    fn real_sapi_wake_recognizes_hey_futaba_and_rejects_other_speech() {
        for wake_phrase in ["Hey Futaba", "Hey Futaba, what time is it"] {
            let pcm = speech::synth_test_pcm(wake_phrase);
            let res = check_wake_pcm(&pcm);
            eprintln!("WAKE SAMPLE '{wake_phrase}' -> {res:?}");
            assert!(res.is_some(), "Expected wake match for '{wake_phrase}'");
        }
        for distractor in ["Hello world", "Hey Siri", "Open Notepad"] {
            let pcm = speech::synth_test_pcm(distractor);
            let raw = speech::detect_wake_pcm(&pcm).unwrap();
            eprintln!("NON-WAKE SAMPLE '{distractor}' -> {raw:?}");
            assert!(
                check_wake_pcm(&pcm).is_none(),
                "False wake on '{distractor}' (heard {raw:?})"
            );
        }
    }
}
