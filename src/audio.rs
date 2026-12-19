use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use windows::Win32::{
    Foundation::{E_ACCESSDENIED, ERROR_NOT_FOUND},
    Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED,
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient,
        IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture, eConsole,
    },
    System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    },
};

pub const SAMPLE_RATE: u32 = 16_000;
const MAX_SAMPLES: usize = (SAMPLE_RATE as usize) * 65;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioError {
    PermissionDenied,
    NoDevice,
    DeviceInUse,
    DeviceUnplugged,
    Other(String),
}

impl AudioError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::PermissionDenied => "Microphone access was denied in Windows privacy settings.",
            Self::NoDevice => "No working microphone was found.",
            Self::DeviceInUse => "The microphone is exclusively in use by another app.",
            Self::DeviceUnplugged => "Microphone was disconnected during recording.",
            Self::Other(_) => "Microphone capture failed.",
        }
    }
}

pub struct Recorder {
    stop: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<i16>>>,
    error: Arc<Mutex<Option<AudioError>>>,
    worker: Option<JoinHandle<()>>,
}

impl Recorder {
    pub fn start() -> Result<Self, AudioError> {
        // Probe device availability synchronously before starting the background capture loop.
        let stop = Arc::new(AtomicBool::new(false));
        let samples = Arc::new(Mutex::new(Vec::with_capacity(SAMPLE_RATE as usize * 8)));
        let error = Arc::new(Mutex::new(None));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();

        let stop_t = Arc::clone(&stop);
        let samples_t = Arc::clone(&samples);
        let error_t = Arc::clone(&error);

        let worker = thread::spawn(move || {
            capture_thread(stop_t, samples_t, error_t, ready_tx);
        });

        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(Self {
                stop,
                samples,
                error,
                worker: Some(worker),
            }),
            Ok(Err(e)) => {
                stop.store(true, Ordering::Relaxed);
                let _ = worker.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                let _ = worker.join();
                Err(AudioError::Other("Timed out opening microphone.".into()))
            }
        }
    }

    pub fn stop_and_take(mut self) -> Result<Vec<i16>, AudioError> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        if let Some(err) = self.error.lock().unwrap().take() {
            let mut buf = self.samples.lock().unwrap();
            buf.fill(0);
            buf.clear();
            return Err(err);
        }
        let mut buf = self.samples.lock().unwrap();
        Ok(std::mem::take(&mut *buf))
    }

    pub fn discard(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        let mut buf = self.samples.lock().unwrap();
        buf.fill(0);
        buf.clear();
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        let mut buf = self.samples.lock().unwrap();
        buf.fill(0);
        buf.clear();
    }
}

pub fn wipe_pcm(buf: &mut Vec<i16>) {
    buf.fill(0);
    buf.clear();
    buf.shrink_to_fit();
}

pub fn pcm16_to_wav_bytes(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate * 2;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

pub fn target_pcm_format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

pub(crate) fn map_hr(err: windows::core::Error) -> AudioError {
    let code = err.code();
    if code == E_ACCESSDENIED {
        AudioError::PermissionDenied
    } else if code == windows::core::HRESULT::from_win32(ERROR_NOT_FOUND.0) {
        AudioError::NoDevice
    } else if code == AUDCLNT_E_DEVICE_IN_USE {
        AudioError::DeviceInUse
    } else if code == AUDCLNT_E_DEVICE_INVALIDATED {
        AudioError::DeviceUnplugged
    } else {
        AudioError::Other(err.message())
    }
}

fn capture_thread(
    stop: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<i16>>>,
    error: Arc<Mutex<Option<AudioError>>>,
    ready: std::sync::mpsc::Sender<Result<(), AudioError>>,
) {
    unsafe {
        let com_init = CoInitializeEx(None, COINIT_MULTITHREADED);
        let init_res = open_capture_client();
        let (client, capture) = match init_res {
            Ok(pair) => {
                let _ = ready.send(Ok(()));
                pair
            }
            Err(e) => {
                let _ = ready.send(Err(e));
                if com_init.is_ok() {
                    CoUninitialize();
                }
                return;
            }
        };

        if let Err(e) = client.Start().map_err(map_hr) {
            *error.lock().unwrap() = Some(e);
            if com_init.is_ok() {
                CoUninitialize();
            }
            return;
        }

        while !stop.load(Ordering::Relaxed) {
            match drain_packets(&capture, &samples) {
                Ok(true) => continue,
                Ok(false) => thread::sleep(Duration::from_millis(12)),
                Err(e) => {
                    *error.lock().unwrap() = Some(e);
                    break;
                }
            }
        }

        let _ = client.Stop();
        drop(capture);
        drop(client);
        if com_init.is_ok() {
            CoUninitialize();
        }
    }
}

pub(crate) fn rms_i16(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

pub(crate) unsafe fn open_capture_client() -> Result<(IAudioClient, IAudioCaptureClient), AudioError>
{
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(map_hr)?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .map_err(map_hr)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(map_hr)?;
        let mix = client.GetMixFormat().map_err(map_hr)?;
        CoTaskMemFree(Some(mix.cast()));

        let fmt = target_pcm_format();
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                10_000_000, // 1s buffer
                0,
                &fmt,
                None,
            )
            .map_err(map_hr)?;
        let capture: IAudioCaptureClient = client.GetService().map_err(map_hr)?;
        Ok((client, capture))
    }
}

pub(crate) unsafe fn read_packet(
    capture: &IAudioCaptureClient,
    on_samples: &mut impl FnMut(&[i16]),
) -> Result<bool, AudioError> {
    unsafe {
        let packet_frames = capture.GetNextPacketSize().map_err(map_hr)?;
        if packet_frames == 0 {
            return Ok(false);
        }
        let mut data = std::ptr::null_mut();
        let mut frames = 0u32;
        let mut flags = 0u32;
        capture
            .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
            .map_err(map_hr)?;
        if frames > 0 {
            if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                let silence = vec![0i16; frames as usize];
                on_samples(&silence);
            } else {
                let slice = std::slice::from_raw_parts(data as *const i16, frames as usize);
                on_samples(slice);
            }
        }
        capture.ReleaseBuffer(frames).map_err(map_hr)?;
        Ok(true)
    }
}

unsafe fn drain_packets(
    capture: &IAudioCaptureClient,
    samples: &Mutex<Vec<i16>>,
) -> Result<bool, AudioError> {
    unsafe {
        read_packet(capture, &mut |slice| {
            let mut out = samples.lock().unwrap();
            let remaining = MAX_SAMPLES.saturating_sub(out.len());
            let take = slice.len().min(remaining);
            if take > 0 {
                out.extend_from_slice(&slice[..take]);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_and_wipe() {
        let mut pcm = vec![100i16, -200, 300];
        let wav = pcm16_to_wav_bytes(&pcm, 16_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + 6);
        wipe_pcm(&mut pcm);
        assert!(pcm.is_empty());
    }

    #[test]
    #[ignore = "requires local Windows audio capture device"]
    fn real_microphone_captures_and_cleans_up() {
        let rec = Recorder::start().expect("expected available default microphone");
        std::thread::sleep(std::time::Duration::from_millis(350));
        let mut pcm = rec.stop_and_take().expect("capture should finish cleanly");
        assert!(!pcm.is_empty(), "expected non-empty WASAPI PCM frames");
        wipe_pcm(&mut pcm);
        assert!(pcm.is_empty());
    }
}
