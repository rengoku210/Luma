use crate::platform::wide;
use std::{
    collections::VecDeque,
    ffi::c_void,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::Networking::WinHttp::{
        INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_RECEIVE_TIMEOUT, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
        WINHTTP_WEB_SOCKET_BINARY_FRAGMENT_BUFFER_TYPE,
        WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE, WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE,
        WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS, WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE,
        WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE, WinHttpCloseHandle, WinHttpConnect,
        WinHttpOpen, WinHttpOpenRequest, WinHttpReceiveResponse, WinHttpSendRequest,
        WinHttpSetOption, WinHttpWebSocketClose, WinHttpWebSocketCompleteUpgrade,
        WinHttpWebSocketReceive, WinHttpWebSocketSend,
    },
    core::PCWSTR,
};

pub const DEFAULT_MODEL: &str = "models/gemini-live-1";
const HOST: &str = "generativelanguage.googleapis.com";
const WS_PATH_PREFIX: &str =
    "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key=";
const MAX_OUTPUT_TOKENS: u32 = 120;
const MAX_QUERY_CHARS: usize = 500;
const MAX_HISTORY_TURNS: usize = 4;
const MAX_REPLY_CHARS: usize = 280;
const MAX_FRAME_BYTES: usize = 256 * 1024;
const TURN_TIMEOUT_MS: u64 = 12_000;
const MIN_REQUEST_GAP_MS: u64 = 1_200;
const MAX_REQUESTS_PER_HOUR: usize = 30;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    pub user: String,
    pub model: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GeminiError {
    NoKey,
    OfflineOrNetwork(String),
    QuotaOrRateLimit(String),
    Auth(String),
    Timeout,
    Cancelled,
    Protocol(String),
}

impl GeminiError {
    pub fn user_message(&self) -> String {
        match self {
            Self::NoKey => {
                "No Gemini API key configured. Add one in Settings (Credential Manager) or set GEMINI_API_KEY."
                    .into()
            }
            Self::OfflineOrNetwork(msg) => {
                format!("Gemini Live unavailable offline or due to network error ({msg}). Local commands still work.")
            }
            Self::QuotaOrRateLimit(msg) => {
                format!("Gemini Live rate limit reached ({msg}). Local commands still work.")
            }
            Self::Auth(msg) => {
                format!("Gemini Live rejected credentials ({msg}). Check your API key in Settings.")
            }
            Self::Timeout => "Gemini Live timed out waiting for a reply. Local commands still work.".into(),
            Self::Cancelled => "Gemini request cancelled.".into(),
            Self::Protocol(msg) => format!("Gemini Live error ({msg}). Local commands still work."),
        }
    }
}

pub struct SessionBudget {
    recent_requests: VecDeque<Instant>,
    last_request: Option<Instant>,
    failures: u32,
    backoff_until: Option<Instant>,
    history: VecDeque<Turn>,
}

impl SessionBudget {
    pub fn new() -> Self {
        Self {
            recent_requests: VecDeque::new(),
            last_request: None,
            failures: 0,
            backoff_until: None,
            history: VecDeque::new(),
        }
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    pub fn snapshot_history(&self) -> Vec<Turn> {
        self.history.iter().cloned().collect()
    }

    pub fn check_can_send(&mut self, now: Instant) -> Result<(), String> {
        if let Some(until) = self.backoff_until {
            if now < until {
                let secs = (until - now).as_secs().max(1);
                return Err(format!(
                    "Gemini Live is backing off for {secs}s after an error or quota limit. Local commands still work."
                ));
            }
            self.backoff_until = None;
        }
        if let Some(last) = self.last_request
            && now.duration_since(last) < Duration::from_millis(MIN_REQUEST_GAP_MS)
        {
            return Err("Wait a moment before sending another Gemini request.".into());
        }
        let hour = Duration::from_secs(3600);
        while let Some(&front) = self.recent_requests.front() {
            if now.duration_since(front) > hour {
                self.recent_requests.pop_front();
            } else {
                break;
            }
        }
        if self.recent_requests.len() >= MAX_REQUESTS_PER_HOUR {
            return Err(
                "Hourly Gemini Live safety cap reached (30 turns/hr). Local commands still work."
                    .into(),
            );
        }
        self.last_request = Some(now);
        self.recent_requests.push_back(now);
        Ok(())
    }

    pub fn record_success(&mut self, user: &str, reply: &str) {
        self.failures = 0;
        self.backoff_until = None;
        if !user.trim().is_empty() && !reply.trim().is_empty() {
            if self.history.len() == MAX_HISTORY_TURNS {
                self.history.pop_front();
            }
            self.history.push_back(Turn {
                user: clamp_chars(user, MAX_QUERY_CHARS),
                model: clamp_chars(reply, MAX_REPLY_CHARS),
            });
        }
    }

    pub fn record_failure(&mut self, now: Instant, err: &GeminiError) {
        match err {
            GeminiError::QuotaOrRateLimit(_) | GeminiError::Auth(_) => {
                self.failures = self.failures.saturating_add(1);
                let secs = match self.failures {
                    1 => 30,
                    2 => 60,
                    3 => 180,
                    _ => 600,
                };
                self.backoff_until = Some(now + Duration::from_secs(secs));
            }
            GeminiError::OfflineOrNetwork(_) | GeminiError::Timeout => {
                self.failures = self.failures.saturating_add(1);
                let secs = (10u64 * u64::from(self.failures.min(6))).min(60);
                self.backoff_until = Some(now + Duration::from_secs(secs));
            }
            _ => {}
        }
    }
}

pub fn normalize_model_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DEFAULT_MODEL.into();
    }
    if trimmed.starts_with("models/") {
        trimmed.into()
    } else {
        format!("models/{trimmed}")
    }
}

fn clamp_chars(s: &str, max: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    trimmed.chars().take(max).collect()
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn build_setup_json(model: &str) -> String {
    let model = normalize_model_name(model);
    let sys = "You are Futaba (Luma), a concise desktop assistant. Reply conversationally in 1-2 brief plain sentences (under 35 words). Never claim you opened apps, ran OS commands, edited files, or interacted with the system.";
    format!(
        "{{\"setup\":{{\"model\":{},\"generationConfig\":{{\"responseModalities\":[\"TEXT\"],\"maxOutputTokens\":{MAX_OUTPUT_TOKENS},\"temperature\":0.6}},\"systemInstruction\":{{\"parts\":[{{\"text\":{}}}]}}}}}}",
        json_escape(&model),
        json_escape(sys)
    )
}

pub fn build_client_content_json(history: &[Turn], user_text: &str) -> String {
    let mut turns = String::new();
    for (i, t) in history.iter().enumerate() {
        if i > 0 {
            turns.push(',');
        }
        turns.push_str(&format!(
            "{{\"role\":\"user\",\"parts\":[{{\"text\":{}}}]}},{{\"role\":\"model\",\"parts\":[{{\"text\":{}}}]}}",
            json_escape(&t.user),
            json_escape(&t.model)
        ));
    }
    if !turns.is_empty() {
        turns.push(',');
    }
    turns.push_str(&format!(
        "{{\"role\":\"user\",\"parts\":[{{\"text\":{}}}]}}",
        json_escape(&clamp_chars(user_text, MAX_QUERY_CHARS))
    ));
    format!("{{\"clientContent\":{{\"turns\":[{turns}],\"turnComplete\":true}}}}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerEvent {
    SetupComplete,
    TextDelta(String),
    TurnComplete,
    Error(String),
    Other,
}

pub fn parse_server_event(json: &str) -> ServerEvent {
    if json.contains("\"setupComplete\"") {
        return ServerEvent::SetupComplete;
    }
    if json.contains("\"error\"")
        && let Some(msg) = extract_json_string_field(json, "message")
    {
        return ServerEvent::Error(msg);
    }
    let has_turn_complete = json.contains("\"turnComplete\":true")
        || json.contains("\"turnComplete\": true")
        || json.contains("\"generationComplete\":true")
        || json.contains("\"generationComplete\": true");
    let texts = extract_all_text_fields(json);
    if !texts.is_empty() {
        return ServerEvent::TextDelta(texts.join(""));
    }
    if has_turn_complete {
        return ServerEvent::TurnComplete;
    }
    ServerEvent::Other
}

pub fn response_marks_turn_complete(json: &str) -> bool {
    json.contains("\"turnComplete\":true") || json.contains("\"turnComplete\": true")
}

fn extract_json_string_field(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut rest = json;
    while let Some(pos) = rest.find(&needle) {
        rest = &rest[pos + needle.len()..];
        let after_colon = rest.trim_start();
        let Some(after_colon) = after_colon.strip_prefix(':') else {
            continue;
        };
        let trimmed = after_colon.trim_start();
        if let Some(quoted) = trimmed.strip_prefix('"') {
            return decode_json_string(quoted).map(|(s, _)| s);
        }
    }
    None
}

fn extract_all_text_fields(json: &str) -> Vec<String> {
    let mut out = Vec::new();
    let needle = "\"text\"";
    let mut rest = json;
    while let Some(pos) = rest.find(needle) {
        rest = &rest[pos + needle.len()..];
        let after = rest.trim_start();
        let Some(after_colon) = after.strip_prefix(':') else {
            continue;
        };
        let val = after_colon.trim_start();
        if let Some(quoted) = val.strip_prefix('"')
            && let Some((decoded, tail)) = decode_json_string(quoted)
        {
            if !decoded.is_empty() {
                out.push(decoded);
            }
            rest = tail;
        }
    }
    out
}

fn decode_json_string(mut s: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    while let Some(ch) = s.chars().next() {
        s = &s[ch.len_utf8()..];
        match ch {
            '"' => return Some((out, s)),
            '\\' => {
                let esc = s.chars().next()?;
                s = &s[esc.len_utf8()..];
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let hex = s.get(..4)?;
                        s = &s[4..];
                        if let Ok(code) = u16::from_str_radix(hex, 16) {
                            if (0xD800..=0xDBFF).contains(&code)
                                && s.starts_with("\\u")
                                && let Some(low_hex) = s.get(2..6)
                                && let Ok(low) = u16::from_str_radix(low_hex, 16)
                                && (0xDC00..=0xDFFF).contains(&low)
                            {
                                s = &s[6..];
                                let cp = 0x10000
                                    + (((u32::from(code) - 0xD800) << 10)
                                        | (u32::from(low) - 0xDC00));
                                if let Some(c) = char::from_u32(cp) {
                                    out.push(c);
                                }
                                continue;
                            }
                            if let Some(c) = char::from_u32(u32::from(code)) {
                                out.push(c);
                            }
                        }
                    }
                    other => out.push(other),
                }
            }
            c => out.push(c),
        }
    }
    None
}

struct WinHttpGuard(*mut c_void);
impl Drop for WinHttpGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

pub fn ask_turn(
    api_key: &str,
    model: &str,
    history: &[Turn],
    user_text: &str,
    cancel: &Arc<AtomicBool>,
) -> Result<String, GeminiError> {
    if api_key.trim().is_empty() {
        return Err(GeminiError::NoKey);
    }
    if cancel.load(Ordering::Acquire) {
        return Err(GeminiError::Cancelled);
    }

    unsafe {
        let agent = wide("Luma/0.1");
        let session = WinHttpGuard(WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err(GeminiError::OfflineOrNetwork("WinHttpOpen failed".into()));
        }

        let host_w = wide(HOST);
        let conn = WinHttpGuard(WinHttpConnect(
            session.0,
            PCWSTR(host_w.as_ptr()),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ));
        if conn.0.is_null() {
            return Err(GeminiError::OfflineOrNetwork(
                "WinHttpConnect failed".into(),
            ));
        }

        let verb_w = wide("GET");
        let path_w = wide(&format!("{WS_PATH_PREFIX}{}", api_key.trim()));
        let req = WinHttpGuard(WinHttpOpenRequest(
            conn.0,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ));
        if req.0.is_null() {
            return Err(GeminiError::OfflineOrNetwork(
                "WinHttpOpenRequest failed".into(),
            ));
        }

        let timeout_ms: u32 = TURN_TIMEOUT_MS as u32;
        let _ = WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_RECEIVE_TIMEOUT,
            Some(&timeout_ms.to_le_bytes()),
        );

        WinHttpSetOption(Some(req.0), WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, None)
            .map_err(|_| GeminiError::Protocol("WebSocket upgrade option rejected".into()))?;

        WinHttpSendRequest(req.0, None, None, 0, 0, 0)
            .map_err(|e| classify_winhttp_error(e.message()))?;
        WinHttpReceiveResponse(req.0, null_mut())
            .map_err(|e| classify_winhttp_error(e.message()))?;

        let ws = WinHttpGuard(WinHttpWebSocketCompleteUpgrade(req.0, None));
        drop(req);
        if ws.0.is_null() {
            return Err(GeminiError::OfflineOrNetwork(
                "WebSocket handshake failed (check network or API key)".into(),
            ));
        }

        let setup_json = build_setup_json(model);
        send_ws_utf8(ws.0, &setup_json)?;

        let started = Instant::now();
        let mut sent_prompt = false;
        let mut reply_buf = String::new();

        while started.elapsed() < Duration::from_millis(TURN_TIMEOUT_MS) {
            if cancel.load(Ordering::Acquire) {
                let _ = WinHttpWebSocketClose(
                    ws.0,
                    WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS.0 as u16,
                    None,
                    0,
                );
                return Err(GeminiError::Cancelled);
            }
            let frame = recv_ws_frame(ws.0, cancel)?;
            let Some(msg) = frame else {
                break;
            };
            match parse_server_event(&msg) {
                ServerEvent::SetupComplete => {
                    if !sent_prompt {
                        let content = build_client_content_json(history, user_text);
                        send_ws_utf8(ws.0, &content)?;
                        sent_prompt = true;
                    }
                }
                ServerEvent::TextDelta(delta) => {
                    reply_buf.push_str(&delta);
                    if response_marks_turn_complete(&msg) {
                        break;
                    }
                }
                ServerEvent::TurnComplete => break,
                ServerEvent::Error(err_msg) => {
                    let _ = WinHttpWebSocketClose(
                        ws.0,
                        WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS.0 as u16,
                        None,
                        0,
                    );
                    return Err(classify_server_error(&err_msg));
                }
                ServerEvent::Other => {
                    if response_marks_turn_complete(&msg) {
                        break;
                    }
                }
            }
        }

        let _ = WinHttpWebSocketClose(
            ws.0,
            WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS.0 as u16,
            None,
            0,
        );

        let cleaned = clamp_chars(
            &reply_buf.split_whitespace().collect::<Vec<_>>().join(" "),
            MAX_REPLY_CHARS,
        );
        if !cleaned.is_empty() {
            Ok(cleaned)
        } else if started.elapsed() >= Duration::from_millis(TURN_TIMEOUT_MS) {
            Err(GeminiError::Timeout)
        } else {
            Err(GeminiError::Protocol("No text reply received".into()))
        }
    }
}

unsafe fn send_ws_utf8(ws: *mut c_void, text: &str) -> Result<(), GeminiError> {
    unsafe {
        let code = WinHttpWebSocketSend(
            ws,
            WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
            Some(text.as_bytes()),
        );
        if code != 0 {
            return Err(GeminiError::OfflineOrNetwork(format!(
                "WS send error {code}"
            )));
        }
        Ok(())
    }
}

unsafe fn recv_ws_frame(
    ws: *mut c_void,
    cancel: &Arc<AtomicBool>,
) -> Result<Option<String>, GeminiError> {
    unsafe {
        let mut msg = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(GeminiError::Cancelled);
            }
            let mut read = 0u32;
            let mut btype = WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE;
            let code = WinHttpWebSocketReceive(
                ws,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut read,
                &mut btype,
            );
            if code != 0 {
                if code == 12002 {
                    return Err(GeminiError::Timeout);
                }
                return Err(GeminiError::OfflineOrNetwork(format!(
                    "WS receive error {code}"
                )));
            }
            if btype == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE {
                return Ok(None);
            }
            if msg.len() + (read as usize) > MAX_FRAME_BYTES {
                return Err(GeminiError::Protocol("Server frame exceeded limit".into()));
            }
            msg.extend_from_slice(&chunk[..read as usize]);
            if btype == WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE
                || btype == WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE
            {
                return Ok(Some(String::from_utf8_lossy(&msg).into_owned()));
            }
            if btype != WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE
                && btype != WINHTTP_WEB_SOCKET_BINARY_FRAGMENT_BUFFER_TYPE
            {
                return Ok(None);
            }
        }
    }
}

fn classify_winhttp_error(raw: String) -> GeminiError {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") {
        GeminiError::Timeout
    } else {
        GeminiError::OfflineOrNetwork(raw)
    }
}

pub fn classify_server_error(msg: &str) -> GeminiError {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("quota") || lower.contains("resource_exhausted") || lower.contains("429") {
        GeminiError::QuotaOrRateLimit(msg.into())
    } else if lower.contains("api key")
        || lower.contains("unauthenticated")
        || lower.contains("permission")
        || lower.contains("403")
        || lower.contains("401")
    {
        GeminiError::Auth(msg.into())
    } else {
        GeminiError::Protocol(msg.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_parses_live_protocol_frames() {
        let setup = build_setup_json("gemini-live-1");
        assert!(setup.contains("\"models/gemini-live-1\""));
        assert!(setup.contains("\"TEXT\""));
        assert!(setup.contains("\"maxOutputTokens\":120"));

        let req = build_client_content_json(
            &[Turn {
                user: "hi".into(),
                model: "Hello!".into(),
            }],
            "What is \"Rust\"?\nFast.",
        );
        assert!(req.contains("What is \\\"Rust\\\"?\\nFast."));
        assert!(req.contains("\"turnComplete\":true"));

        assert_eq!(
            parse_server_event("{\"setupComplete\":{}}"),
            ServerEvent::SetupComplete
        );
        let turn_json = r#"{"serverContent":{"modelTurn":{"parts":[{"text":"Rust is fast\n\u266a"}]},"turnComplete":true}}"#;
        assert_eq!(
            parse_server_event(turn_json),
            ServerEvent::TextDelta("Rust is fast\n♪".into())
        );
        assert!(response_marks_turn_complete(turn_json));
        assert_eq!(
            parse_server_event(r#"{"error":{"message":"Quota exceeded"}}"#),
            ServerEvent::Error("Quota exceeded".into())
        );
    }

    #[test]
    fn budget_enforces_backoff_rate_and_context_cap() {
        let mut budget = SessionBudget::new();
        let t0 = Instant::now();
        assert!(budget.check_can_send(t0).is_ok());
        // Too soon after previous request
        assert!(
            budget
                .check_can_send(t0 + Duration::from_millis(100))
                .is_err()
        );

        // Quota error backs off for 30s
        let t1 = t0 + Duration::from_secs(2);
        budget.record_failure(t1, &GeminiError::QuotaOrRateLimit("429".into()));
        assert!(budget.check_can_send(t1 + Duration::from_secs(10)).is_err());
        assert!(budget.check_can_send(t1 + Duration::from_secs(31)).is_ok());

        for i in 0..6 {
            budget.record_success(&format!("q{i}"), &format!("a{i}"));
        }
        assert_eq!(budget.snapshot_history().len(), MAX_HISTORY_TURNS);
    }
}
