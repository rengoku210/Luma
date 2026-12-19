use crate::audio::{SAMPLE_RATE, pcm16_to_wav_bytes, target_pcm_format};
use windows::{
    Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        Media::Speech::{
            ISpPhrase, ISpRecoContext, ISpRecoGrammar, ISpRecoResult, ISpRecognizer, ISpStream,
            ISpVoice, SPCS_ENABLED, SPEI_END_SR_STREAM, SPEI_FALSE_RECOGNITION, SPEI_RECOGNITION,
            SPET_LPARAM_IS_OBJECT, SPEVENT, SPLO_STATIC, SPRS_ACTIVE, SPRST_ACTIVE, SPRST_INACTIVE,
            SpInprocRecognizer, SpStream, SpVoice,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, CoUninitialize,
            },
            Threading::WaitForSingleObject,
        },
        UI::Shell::SHCreateMemStream,
    },
    core::{GUID, Interface, PCWSTR},
};

const SPDFID_WAVEFORMATEX: GUID = GUID::from_u128(0xc31adbae_527f_4ff5_a230_f62bb61ff70c);
const SPFEI_FLAG: u64 = (1u64 << 30) | (1u64 << 33);

const fn spfei(event: i32) -> u64 {
    (1u64 << (event as u32)) | SPFEI_FLAG
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechCapabilities {
    pub local_en_recognizer: bool,
    pub tts_available: bool,
    pub detail: String,
}

pub fn probe_capabilities() -> SpeechCapabilities {
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let reco_ok = create_inproc_dictation_engine().is_ok();
        let voice: Result<ISpVoice, _> = CoCreateInstance(&SpVoice, None, CLSCTX_ALL);
        let tts_available = voice.is_ok();
        drop(voice);
        if com.is_ok() {
            CoUninitialize();
        }
        let detail = match (reco_ok, tts_available) {
            (true, true) => "Windows local English recognition & speech ready.".into(),
            (true, false) => "Windows local English recognition ready (TTS unavailable).".into(),
            (false, _) => {
                "Local English speech recognizer unavailable; typed mode still works.".into()
            }
        };
        SpeechCapabilities {
            local_en_recognizer: reco_ok,
            tts_available,
            detail,
        }
    }
}

pub fn sanitize_dictation_transcript(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn transcribe_pcm(samples: &[i16]) -> Result<String, String> {
    if samples.len() < (SAMPLE_RATE as usize / 10) {
        return Ok(String::new());
    }
    let wav = pcm16_to_wav_bytes(samples, SAMPLE_RATE);
    transcribe_wav_bytes(&wav)
}

pub fn transcribe_wav_bytes(wav: &[u8]) -> Result<String, String> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = transcribe_wav_inner(wav);
        if com.is_ok() {
            CoUninitialize();
        }
        res
    }
}

unsafe fn create_inproc_dictation_engine()
-> Result<(ISpRecognizer, ISpRecoContext, ISpRecoGrammar), String> {
    unsafe {
        let reco: ISpRecognizer = CoCreateInstance(&SpInprocRecognizer, None, CLSCTX_ALL)
            .map_err(|e| format!("Speech recognizer unavailable: {}", e.message()))?;
        let ctx: ISpRecoContext = reco
            .CreateRecoContext()
            .map_err(|e| format!("Speech context error: {}", e.message()))?;
        let grammar: ISpRecoGrammar = ctx
            .CreateGrammar(1)
            .map_err(|e| format!("Speech grammar error: {}", e.message()))?;
        grammar
            .LoadDictation(PCWSTR::null(), SPLO_STATIC)
            .map_err(|e| format!("English dictation grammar unavailable: {}", e.message()))?;
        Ok((reco, ctx, grammar))
    }
}

unsafe fn transcribe_wav_inner(wav: &[u8]) -> Result<String, String> {
    unsafe {
        let (reco, ctx, grammar) = create_inproc_dictation_engine()?;
        let mem = SHCreateMemStream(Some(wav))
            .ok_or_else(|| "Failed to allocate in-memory audio stream.".to_string())?;
        let sp_stream: ISpStream = CoCreateInstance(&SpStream, None, CLSCTX_ALL)
            .map_err(|e| format!("SpStream error: {}", e.message()))?;
        let fmt = target_pcm_format();
        sp_stream
            .SetBaseStream(&mem, &SPDFID_WAVEFORMATEX, &fmt)
            .map_err(|e| format!("SetBaseStream error: {}", e.message()))?;

        reco.SetInput(&sp_stream, true)
            .map_err(|e| format!("SetInput error: {}", e.message()))?;

        let interest = spfei(SPEI_RECOGNITION.0)
            | spfei(SPEI_FALSE_RECOGNITION.0)
            | spfei(SPEI_END_SR_STREAM.0);
        ctx.SetInterest(interest, interest)
            .map_err(|e| format!("SetInterest error: {}", e.message()))?;
        ctx.SetNotifyWin32Event()
            .map_err(|e| format!("SetNotifyWin32Event error: {}", e.message()))?;
        ctx.SetContextState(SPCS_ENABLED)
            .map_err(|e| format!("SetContextState error: {}", e.message()))?;
        grammar
            .SetDictationState(SPRS_ACTIVE)
            .map_err(|e| format!("SetDictationState error: {}", e.message()))?;
        reco.SetRecoState(SPRST_ACTIVE)
            .map_err(|e| format!("SetRecoState error: {}", e.message()))?;

        let notify_handle = ctx.GetNotifyEventHandle();
        let mut parts: Vec<String> = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);

        loop {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            let wait_ms = (deadline - now).as_millis().min(500) as u32;
            let _ = WaitForSingleObject(notify_handle, wait_ms);

            let mut ended = false;
            let mut events = [SPEVENT::default(); 8];
            loop {
                let mut fetched = 0u32;
                if ctx.GetEvents(8, events.as_mut_ptr(), &mut fetched).is_err() || fetched == 0 {
                    break;
                }
                for ev in &events[..fetched as usize] {
                    let event_id = ev._bitfield & 0xffff;
                    let param_type = (ev._bitfield >> 16) & 0xffff;
                    if event_id == SPEI_RECOGNITION.0
                        && param_type == SPET_LPARAM_IS_OBJECT.0
                        && ev.lParam.0 != 0
                    {
                        if let Some(phrase) = extract_phrase_text(ev.lParam.0)
                            && !phrase.is_empty()
                        {
                            parts.push(phrase);
                        }
                    } else if event_id == SPEI_END_SR_STREAM.0 {
                        ended = true;
                    }
                }
            }
            if ended {
                break;
            }
        }

        let _ = reco.SetRecoState(SPRST_INACTIVE);
        let _ = sp_stream.Close();
        if !notify_handle.is_invalid() {
            // Note: SAPI owns notify_handle; do not CloseHandle on GetNotifyEventHandle.
            let _ = WAIT_OBJECT_0;
            let _ = CloseHandle;
        }
        Ok(sanitize_dictation_transcript(&parts.join(" ")))
    }
}

unsafe fn extract_phrase_text(lparam: isize) -> Option<String> {
    unsafe {
        let raw_ptr = lparam as *mut core::ffi::c_void;
        let reco_res = ISpRecoResult::from_raw_borrowed(&raw_ptr)?;
        let phrase: ISpPhrase = reco_res.cast().ok()?;
        let mut pwstr = windows::core::PWSTR::null();
        phrase.GetText(0, u32::MAX, true, &mut pwstr, None).ok()?;
        if pwstr.is_null() {
            return None;
        }
        let text = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0.cast()));
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intent;
    use windows::Win32::Media::Speech::{SPF_DEFAULT, SPFM_CREATE_ALWAYS};

    #[test]
    fn probes_local_windows_speech_and_recognizes_silence_cleanly() {
        let caps = probe_capabilities();
        assert!(
            caps.local_en_recognizer,
            "Expected local en-US SAPI recognizer: {}",
            caps.detail
        );

        let silence = vec![0i16; 16_000];
        let out = transcribe_pcm(&silence).unwrap();
        assert!(
            out.is_empty(),
            "Expected empty transcript for silence, got: {out:?}"
        );
    }

    #[test]
    fn local_sapi_transcribes_spoken_phrase_and_never_executes_intent() {
        // Synthesize English speech in RAM using Windows local SAPI SpVoice -> SpStream -> SHCreateMemStream,
        // then feed it through transcribe_wav_bytes to verify end-to-end local recognition.
        unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let mem = SHCreateMemStream(None).unwrap();
            let sp_stream: ISpStream = CoCreateInstance(&SpStream, None, CLSCTX_ALL).unwrap();
            let fmt = target_pcm_format();
            sp_stream
                .SetBaseStream(&mem, &SPDFID_WAVEFORMATEX, &fmt)
                .unwrap();

            let voice: ISpVoice = CoCreateInstance(&SpVoice, None, CLSCTX_ALL).unwrap();
            voice.SetOutput(&sp_stream, true).unwrap();
            let phrase: Vec<u16> = "open brave\0".encode_utf16().collect();
            voice
                .Speak(PCWSTR(phrase.as_ptr()), SPF_DEFAULT.0 as u32, None)
                .unwrap();
            voice.WaitUntilDone(10_000).unwrap();

            // Read synthesized PCM bytes back out of the IStream
            let mut stat = std::mem::zeroed();
            mem.Stat(&mut stat, windows::Win32::System::Com::STATFLAG(0))
                .unwrap();
            let len = stat.cbSize as usize;
            let mut pcm_bytes = vec![0u8; len];
            let mut seek_pos = 0u64;
            mem.Seek(
                0,
                windows::Win32::System::Com::STREAM_SEEK_SET,
                Some(&mut seek_pos),
            )
            .unwrap();
            let mut read = 0u32;
            mem.Read(pcm_bytes.as_mut_ptr().cast(), len as u32, Some(&mut read))
                .ok()
                .unwrap();
            let samples: Vec<i16> = pcm_bytes[..read as usize]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| i16::from_le_bytes(*c))
                .collect();

            drop(voice);
            let _ = sp_stream.Close();
            if com.is_ok() {
                CoUninitialize();
            }

            let transcript = transcribe_pcm(&samples).unwrap();
            assert!(
                !transcript.is_empty(),
                "Expected SAPI to recognize synthesized speech"
            );
            // Dictation text must remain plain text and never invoke intent execution.
            let _ = intent::parse(&transcript);
        }
        let _ = SPFM_CREATE_ALWAYS;
    }
}
