use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::GetLastError;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts, WinHttpWebSocketCompleteUpgrade, WinHttpWebSocketQueryCloseStatus,
    WinHttpWebSocketReceive, WinHttpWebSocketSend, WinHttpWebSocketShutdown,
    ERROR_WINHTTP_CANNOT_CONNECT, ERROR_WINHTTP_CONNECTION_ERROR, ERROR_WINHTTP_NAME_NOT_RESOLVED,
    ERROR_WINHTTP_TIMEOUT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WINHTTP_WEB_SOCKET_BINARY_FRAGMENT_BUFFER_TYPE,
    WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE, WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE,
    WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE,
};

const HOST: &str = "generativelanguage.googleapis.com";
const PATH: &str =
    "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
const MAX_SAMPLES: usize = 16_000;
const END_WAIT: Duration = Duration::from_secs(6);

const MSG_OFFLINE: &str = "No internet";
const MSG_KEY: &str = "The key was not accepted";
const MSG_LIMIT: &str = "Free limit reached, try again soon";
const MSG_GOOGLE: &str = "Could not reach Google";

const ACTIVITY_START: &str = r#"{"realtimeInput":{"activityStart":{}}}"#;
const ACTIVITY_END: &str = r#"{"realtimeInput":{"activityEnd":{}}}"#;

pub enum Said {
    Partial(String),
    Final(String),
    Failed(&'static str),
}

/// Runs on its own thread until the text is final or something fails.
/// `audio`: chunks of 16 kHz mono samples. The sender being dropped means the user let go of the key.
pub fn run(
    key: String,
    words: Vec<String>,
    cleanup: bool,
    audio: Receiver<Vec<i16>>,
    out: Sender<Said>,
) {
    let conn = match open_ws(&key) {
        Ok(conn) => conn,
        Err(msg) => {
            let _ = out.send(Said::Failed(msg));
            return;
        }
    };
    if let Err(msg) = start_session(&conn.ws, &setup_message(&words, cleanup)) {
        let _ = out.send(Said::Failed(msg));
        return;
    }

    let shared = Shared::new();
    let out_rx = out.clone();
    thread::scope(|scope| {
        let ws = &conn.ws;
        let shared = &shared;
        scope.spawn(move || recv_loop(ws, cleanup, &out_rx, shared));
        scope.spawn(move || send_loop(ws, audio, shared));
    });
}

struct Handle(*mut c_void);

// WinHTTP allows one send and one receive at the same time on one WebSocket handle.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Handle {
    fn from_raw(raw: *mut c_void) -> Result<Self, &'static str> {
        if raw.is_null() {
            Err(error_text(unsafe { GetLastError().0 }))
        } else {
            Ok(Self(raw))
        }
    }

    fn raw(&self) -> *mut c_void {
        self.0
    }

    fn ws(&self) -> *const c_void {
        self.0 as *const c_void
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

// Fields drop in order: WebSocket, connection, session.
struct Conn {
    ws: Handle,
    _connect: Handle,
    _session: Handle,
}

fn open_ws(key: &str) -> Result<Conn, &'static str> {
    let agent = wide("dictate");
    let session_raw = unsafe {
        WinHttpOpen(
            PCWSTR::from_raw(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    let session = Handle::from_raw(session_raw)?;

    unsafe { WinHttpSetTimeouts(session.raw(), 5000, 5000, 5000, 8000) }
        .map_err(|e| error_text(win32_error(&e)))?;

    let host = wide(HOST);
    let connect_raw =
        unsafe { WinHttpConnect(session.raw(), PCWSTR::from_raw(host.as_ptr()), 443, 0) };
    let connect = Handle::from_raw(connect_raw)?;

    let verb = wide("GET");
    let path = wide(PATH);
    let request_raw = unsafe {
        WinHttpOpenRequest(
            connect.raw(),
            PCWSTR::from_raw(verb.as_ptr()),
            PCWSTR::from_raw(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    let request = Handle::from_raw(request_raw)?;

    unsafe {
        WinHttpSetOption(
            Some(request.raw() as *const c_void),
            WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
            None,
        )
    }
    .map_err(|e| error_text(win32_error(&e)))?;

    let clean_key: String = key.chars().filter(|c| *c != '\r' && *c != '\n').collect();
    let header = format!("x-goog-api-key: {clean_key}\r\n");
    let header_wide: Vec<u16> = header.encode_utf16().collect();
    unsafe { WinHttpAddRequestHeaders(request.raw(), &header_wide, WINHTTP_ADDREQ_FLAG_ADD) }
        .map_err(|e| error_text(win32_error(&e)))?;

    unsafe { WinHttpSendRequest(request.raw(), None, None, 0, 0, 0) }
        .map_err(|e| error_text(win32_error(&e)))?;
    unsafe { WinHttpReceiveResponse(request.raw(), std::ptr::null_mut()) }
        .map_err(|e| error_text(win32_error(&e)))?;

    let status = query_status(request.raw()).map_err(error_text)?;
    if status != 101 {
        return Err(http_text(status));
    }

    let ws_raw = unsafe { WinHttpWebSocketCompleteUpgrade(request.raw(), None) };
    if ws_raw.is_null() {
        return Err(error_text(unsafe { GetLastError().0 }));
    }
    let ws = Handle(ws_raw);
    drop(request);
    Ok(Conn {
        ws,
        _connect: connect,
        _session: session,
    })
}

fn query_status(request: *mut c_void) -> Result<u32, u32> {
    let mut status = 0u32;
    let mut len = std::mem::size_of::<u32>() as u32;
    let res = unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut len,
            std::ptr::null_mut(),
        )
    };
    match res {
        Ok(()) => Ok(status),
        Err(e) => Err(win32_error(&e)),
    }
}

fn start_session(ws: &Handle, setup: &str) -> Result<(), &'static str> {
    send_text(ws, setup).map_err(error_text)?;
    loop {
        match read_frame(ws.ws()) {
            Ok(Frame::Message(bytes)) => {
                if let Ok(json) = std::str::from_utf8(&bytes) {
                    if has(json, "setupComplete") {
                        break;
                    }
                }
            }
            Ok(Frame::Close(status)) => return Err(close_text(status)),
            Err(code) => {
                return Err(if code == ERROR_WINHTTP_TIMEOUT {
                    MSG_GOOGLE
                } else {
                    error_text(code)
                });
            }
        }
    }
    send_text(ws, ACTIVITY_START).map_err(error_text)
}

struct Shared {
    stop: AtomicBool,
    activity_end_sent: AtomicBool,
    activity_end_at: Mutex<Option<Instant>>,
}

impl Shared {
    fn new() -> Self {
        Self {
            stop: AtomicBool::new(false),
            activity_end_sent: AtomicBool::new(false),
            activity_end_at: Mutex::new(None),
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    fn mark_end_time(&self) {
        *self
            .activity_end_at
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }

    fn end_expired(&self) -> bool {
        if !self.activity_end_sent.load(Ordering::SeqCst) {
            return false;
        }
        match *self
            .activity_end_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            Some(at) => at.elapsed() >= END_WAIT,
            None => false,
        }
    }
}

enum Frame {
    Message(Vec<u8>),
    Close(u16),
}

fn read_frame(ws: *const c_void) -> Result<Frame, u32> {
    let mut message = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let mut read = 0u32;
        let mut kind = WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE;
        let rc = unsafe {
            WinHttpWebSocketReceive(
                ws,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut read,
                &mut kind,
            )
        };
        if rc != 0 {
            return Err(rc);
        }
        let n = (read as usize).min(buf.len());
        if kind == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE {
            return Ok(Frame::Close(close_status(ws)));
        }
        message.extend_from_slice(&buf[..n]);
        if kind != WINHTTP_WEB_SOCKET_BINARY_FRAGMENT_BUFFER_TYPE
            && kind != WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE
        {
            return Ok(Frame::Message(message));
        }
    }
}

fn close_status(ws: *const c_void) -> u16 {
    let mut status = 0u16;
    let mut used = 0u32;
    let rc = unsafe { WinHttpWebSocketQueryCloseStatus(ws, &mut status, None, 0, &mut used) };
    if rc == 0 {
        status
    } else {
        0
    }
}

fn send_text(ws: &Handle, text: &str) -> Result<(), u32> {
    let rc = unsafe {
        WinHttpWebSocketSend(
            ws.ws(),
            windows::Win32::Networking::WinHttp::WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
            Some(text.as_bytes()),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(rc)
    }
}

fn send_loop(ws: &Handle, audio: Receiver<Vec<i16>>, shared: &Shared) {
    let mut pending: Vec<i16> = Vec::new();
    let mut audio_ended = false;

    loop {
        if shared.stopped() {
            return;
        }

        if !audio_ended && pending.len() < MAX_SAMPLES {
            if pending.is_empty() {
                match audio.recv() {
                    Ok(chunk) => pending.extend(chunk),
                    Err(_) => audio_ended = true,
                }
            }
            while !audio_ended && !shared.stopped() && pending.len() < MAX_SAMPLES {
                match audio.try_recv() {
                    Ok(chunk) => pending.extend(chunk),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        audio_ended = true;
                        break;
                    }
                }
            }
        }

        if shared.stopped() {
            return;
        }

        if pending.is_empty() {
            if audio_ended {
                // Set before sending so a fast reply cannot beat the flag.
                shared.activity_end_sent.store(true, Ordering::SeqCst);
                if send_text(ws, ACTIVITY_END).is_err() {
                    shared.activity_end_sent.store(false, Ordering::SeqCst);
                    fail_sender(ws, shared);
                    return;
                }
                shared.mark_end_time();
                return;
            }
            continue;
        }

        let n = pending.len().min(MAX_SAMPLES);
        let message = audio_message(&pending[..n]);
        if send_text(ws, &message).is_err() {
            fail_sender(ws, shared);
            return;
        }
        pending.drain(..n);
    }
}

fn fail_sender(ws: &Handle, shared: &Shared) {
    shared.stop();
    unsafe {
        let _ = WinHttpWebSocketShutdown(ws.ws(), 1000, None, 0);
    }
}

fn recv_loop(ws: &Handle, cleanup: bool, out: &Sender<Said>, shared: &Shared) {
    let ws_ptr = ws.ws();
    let mut finished = String::new();
    let mut last_partial = String::new();

    loop {
        if shared.stopped() {
            end_with(out, shared, &finished, &last_partial, MSG_GOOGLE);
            return;
        }
        match read_frame(ws_ptr) {
            Ok(Frame::Message(bytes)) => {
                let Ok(json) = std::str::from_utf8(&bytes) else {
                    continue;
                };
                if let Some(piece) = text_of(json, "interimInputTranscription") {
                    if !piece.is_empty() {
                        last_partial = piece.clone();
                    }
                    let _ = out.send(Said::Partial(piece));
                }
                if let Some(piece) = text_of(json, "inputTranscription") {
                    apply_final(&mut finished, &piece, cleanup);
                }
                let complete =
                    has(json, "generationComplete") || has(json, "turnComplete");
                if complete && shared.activity_end_sent.load(Ordering::SeqCst) {
                    let text = best_text(&finished, &last_partial);
                    shared.stop();
                    let _ = out.send(Said::Final(text));
                    return;
                }
            }
            Ok(Frame::Close(status)) => {
                let msg = if shared.stopped() && !close_is_specific(status) {
                    MSG_GOOGLE
                } else {
                    close_text(status)
                };
                end_with(out, shared, &finished, &last_partial, msg);
                return;
            }
            Err(code) => {
                if code == ERROR_WINHTTP_TIMEOUT {
                    if shared.stopped() {
                        end_with(out, shared, &finished, &last_partial, MSG_GOOGLE);
                        return;
                    }
                    if shared.end_expired() {
                        end_with(out, shared, &finished, &last_partial, MSG_GOOGLE);
                        return;
                    }
                    continue;
                }
                end_with(
                    out,
                    shared,
                    &finished,
                    &last_partial,
                    error_text(code),
                );
                return;
            }
        }
    }
}

fn end_with(
    out: &Sender<Said>,
    shared: &Shared,
    finished: &str,
    last_partial: &str,
    msg: &'static str,
) {
    shared.stop();
    let text = best_text(finished, last_partial);
    if text.is_empty() {
        let _ = out.send(Said::Failed(msg));
    } else {
        let _ = out.send(Said::Final(text));
    }
}

/// The clean text, if it can be trusted. Given silence, the clean-up model invents whole letters.
/// Live words always come first when somebody really spoke, and cleaning up never adds much.
fn best_text(finished: &str, heard: &str) -> String {
    let invented = finished.chars().count() > 2 * heard.chars().count() + 40;
    if finished.is_empty() || heard.is_empty() || invented {
        heard.to_string()
    } else {
        finished.to_string()
    }
}

fn close_is_specific(status: u16) -> bool {
    matches!(status, 1007 | 1008 | 1011 | 1013)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn win32_error(err: &windows::core::Error) -> u32 {
    (err.code().0 as u32) & 0xFFFF
}

fn error_text(code: u32) -> &'static str {
    match code {
        ERROR_WINHTTP_NAME_NOT_RESOLVED
        | ERROR_WINHTTP_CANNOT_CONNECT
        | ERROR_WINHTTP_CONNECTION_ERROR => MSG_OFFLINE,
        _ => MSG_GOOGLE,
    }
}

fn http_text(status: u32) -> &'static str {
    match status {
        400 | 401 | 403 => MSG_KEY,
        429 => MSG_LIMIT,
        _ => MSG_GOOGLE,
    }
}

fn close_text(status: u16) -> &'static str {
    match status {
        1007 | 1008 => MSG_KEY,
        1011 | 1013 => MSG_LIMIT,
        _ => MSG_GOOGLE,
    }
}

fn setup_message(words: &[String], cleanup: bool) -> String {
    let mode = if cleanup { "SMART" } else { "VERBATIM" };
    let mut vocab = String::new();
    for (i, word) in words.iter().enumerate() {
        if i > 0 {
            vocab.push(',');
        }
        vocab.push('"');
        vocab.push_str(&json_escape(word));
        vocab.push('"');
    }

    let mut out = String::from(
        r#"{"setup":{"model":"models/gemini-transcribe-live-1","generationConfig":{"responseModalities":["TEXT"]},"realtimeInputConfig":{"automaticActivityDetection":{"disabled":true}},"inputAudioTranscription":{"customVocabulary":"#,
    );
    out.push('[');
    out.push_str(&vocab);
    out.push_str("],\"mode\":\"");
    out.push_str(mode);
    out.push_str("\"}}}");
    out
}

fn audio_message(samples: &[i16]) -> String {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    let mut out = String::from("{\"realtimeInput\":{\"audio\":{\"data\":\"");
    out.push_str(&base64(&bytes));
    out.push_str("\",\"mimeType\":\"audio/pcm;rate=16000\"}}}");
    out
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as u32;
        let b = chunk.get(1).copied().unwrap_or(0) as u32;
        let c = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (a << 16) | (b << 8) | c;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn has(json: &str, name: &str) -> bool {
    find_key(json, name).is_some()
}

fn find_key(json: &str, name: &str) -> Option<usize> {
    let bytes = json.as_bytes();
    let mut needle = Vec::with_capacity(name.len() + 2);
    needle.push(b'"');
    needle.extend_from_slice(name.as_bytes());
    needle.push(b'"');
    let needle = String::from_utf8(needle).ok()?;

    let mut from = 0usize;
    while from < json.len() {
        let pos = json[from..].find(&needle)?;
        let start = from + pos;
        if !is_escaped(bytes, start) {
            let mut i = start + needle.len();
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
                i += 1;
            }
            if bytes.get(i) == Some(&b':') {
                return Some(i + 1);
            }
        }
        from = start + 1;
    }
    None
}

fn is_escaped(bytes: &[u8], quote: usize) -> bool {
    let mut slashes = 0usize;
    let mut i = quote;
    while i > 0 && bytes[i - 1] == b'\\' {
        slashes += 1;
        i -= 1;
    }
    slashes % 2 == 1
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

fn matching_brace(json: &str, open: usize) -> Option<usize> {
    let bytes = json.as_bytes();
    if bytes.get(open) != Some(&b'{') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_string = false;
    let mut i = open;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_string = false;
            }
            i += 1;
        } else {
            match b {
                b'"' => {
                    in_string = true;
                    i += 1;
                }
                b'{' => {
                    depth += 1;
                    i += 1;
                }
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }
    }
    None
}

fn text_of(json: &str, name: &str) -> Option<String> {
    let value_start = find_key(json, name)?;
    let bytes = json.as_bytes();
    let open = skip_ws(bytes, value_start);
    let close = matching_brace(json, open)?;
    let object = &json[open + 1..close];
    let text_start = find_key(object, "text")?;
    let quote = skip_ws(object.as_bytes(), text_start);
    parse_json_string(object, quote)
}

fn parse_json_string(json: &str, start: usize) -> Option<String> {
    let bytes = json.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some(out),
            b'\\' => {
                i += 1;
                let esc = *bytes.get(i)?;
                match esc {
                    b'"' => {
                        out.push('"');
                        i += 1;
                    }
                    b'\\' => {
                        out.push('\\');
                        i += 1;
                    }
                    b'/' => {
                        out.push('/');
                        i += 1;
                    }
                    b'b' => {
                        out.push('\u{0008}');
                        i += 1;
                    }
                    b'f' => {
                        out.push('\u{000C}');
                        i += 1;
                    }
                    b'n' => {
                        out.push('\n');
                        i += 1;
                    }
                    b'r' => {
                        out.push('\r');
                        i += 1;
                    }
                    b't' => {
                        out.push('\t');
                        i += 1;
                    }
                    b'u' => {
                        let code = hex4(bytes, i + 1)?;
                        i += 5;
                        if (0xD800..=0xDBFF).contains(&code) {
                            let pair = bytes
                                .get(i..i + 2)
                                .is_some_and(|s| s == b"\\u")
                                .then(|| hex4(bytes, i + 2))
                                .flatten();
                            match pair {
                                Some(low) if (0xDC00..=0xDFFF).contains(&low) => {
                                    let n = 0x10000
                                        + (((code as u32) - 0xD800) << 10)
                                        + ((low as u32) - 0xDC00);
                                    out.push(char::from_u32(n).unwrap_or('\u{FFFD}'));
                                    i += 6;
                                }
                                _ => out.push('\u{FFFD}'),
                            }
                        } else {
                            out.push(
                                char::from_u32(code as u32).unwrap_or('\u{FFFD}'),
                            );
                        }
                    }
                    _ => return None,
                }
            }
            b if b < 0x20 => return None,
            _ => {
                let ch = json[i..].chars().next()?;
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    None
}

fn hex4(bytes: &[u8], start: usize) -> Option<u16> {
    let mut value = 0u16;
    for &b in bytes.get(start..start + 4)? {
        let digit = match b {
            b'0'..=b'9' => (b - b'0') as u16,
            b'a'..=b'f' => (b - b'a' + 10) as u16,
            b'A'..=b'F' => (b - b'A' + 10) as u16,
            _ => return None,
        };
        value = (value << 4) | digit;
    }
    Some(value)
}

fn apply_final(finished: &mut String, piece: &str, cleanup: bool) {
    if cleanup {
        *finished = piece.to_string();
        return;
    }
    if finished.is_empty() {
        finished.push_str(piece);
        return;
    }
    if !finished.ends_with(' ') && !piece.is_empty() && !piece.starts_with(' ') {
        finished.push(' ');
    }
    finished.push_str(piece);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_json() {
        assert_eq!(
            json_escape("a\"b\\c\n\r\t\u{08}\u{0C}\u{01}"),
            "a\\\"b\\\\c\\n\\r\\t\\b\\f\\u0001"
        );
    }

    #[test]
    fn base64_sizes() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
    }

    #[test]
    fn interim_text() {
        let json = r#"{ "serverContent": { "interimInputTranscription": { "text": "Running 5 minutes" } } }"#;
        assert_eq!(
            text_of(json, "interimInputTranscription").as_deref(),
            Some("Running 5 minutes")
        );
        assert!(!has(json, "inputTranscription"));
    }

    #[test]
    fn final_text() {
        let json = r#"{ "serverContent": { "inputTranscription": { "text": "Running five minutes late.", "languageCode": "en" } }, "usageMetadata": { "totalTokenCount": 12 } }"#;
        assert_eq!(
            text_of(json, "inputTranscription").as_deref(),
            Some("Running five minutes late.")
        );
    }

    #[test]
    fn missing_text_is_none() {
        let json = r#"{ "serverContent": { "inputTranscription": { "languageCode": "en" } } }"#;
        assert_eq!(text_of(json, "inputTranscription"), None);
    }

    #[test]
    fn json_escapes() {
        let json = r#"{ "inputTranscription": { "text": "a\nb\tc\"d\\e\/f\u0416\ud83d\ude00" } }"#;
        assert_eq!(
            text_of(json, "inputTranscription").as_deref(),
            Some("a\nb\tc\"d\\e/f\u{0416}\u{1F600}")
        );
    }

    #[test]
    fn text_that_looks_like_json() {
        let json = r#"{ "inputTranscription": { "text": "say \"inputTranscription\": {\"text\": \"x\"}" } }"#;
        assert_eq!(
            text_of(json, "inputTranscription").as_deref(),
            Some("say \"inputTranscription\": {\"text\": \"x\"}")
        );
        assert_eq!(
            text_of(json, "interimInputTranscription"),
            None
        );
    }

    #[test]
    fn escaped_key_is_not_a_key() {
        let json = r#"{ "text": "not \"inputTranscription\": 1" }"#;
        assert!(!has(json, "inputTranscription"));
        let spaced = r#"{ "generationComplete" : true }"#;
        assert!(has(spaced, "generationComplete"));
    }

    #[test]
    fn replace_and_append() {
        let mut text = String::new();
        apply_final(&mut text, "hello", true);
        apply_final(&mut text, "world", true);
        assert_eq!(text, "world");

        let mut text = String::new();
        apply_final(&mut text, "hello", false);
        apply_final(&mut text, "world", false);
        apply_final(&mut text, " there", false);
        apply_final(&mut text, "again", false);
        assert_eq!(text, "hello world there again");
    }

    #[test]
    fn setup_messages() {
        let words = vec!["Alex".to_string()];
        assert_eq!(
            setup_message(&words, true),
            r#"{"setup":{"model":"models/gemini-transcribe-live-1","generationConfig":{"responseModalities":["TEXT"]},"realtimeInputConfig":{"automaticActivityDetection":{"disabled":true}},"inputAudioTranscription":{"customVocabulary":["Alex"],"mode":"SMART"}}}"#
        );
        assert_eq!(
            setup_message(&words, false),
            r#"{"setup":{"model":"models/gemini-transcribe-live-1","generationConfig":{"responseModalities":["TEXT"]},"realtimeInputConfig":{"automaticActivityDetection":{"disabled":true}},"inputAudioTranscription":{"customVocabulary":["Alex"],"mode":"VERBATIM"}}}"#
        );
    }

    #[test]
    fn setup_escapes_words() {
        let words = vec!["A\"B".to_string()];
        assert!(setup_message(&words, true).contains(r#""customVocabulary":["A\"B"]"#));
    }

    #[test]
    fn audio_message_pcm() {
        let msg = audio_message(&[1, -1]);
        assert_eq!(
            msg,
            "{\"realtimeInput\":{\"audio\":{\"data\":\"AQD//w==\",\"mimeType\":\"audio/pcm;rate=16000\"}}}"
        );
    }

    fn load_wav(path: &str) -> Vec<i16> {
        let bytes = std::fs::read(path).expect("read wav");
        assert!(bytes.len() >= 12);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        let mut i = 12usize;
        while i + 8 <= bytes.len() {
            let id = &bytes[i..i + 4];
            let size = u32::from_le_bytes([
                bytes[i + 4],
                bytes[i + 5],
                bytes[i + 6],
                bytes[i + 7],
            ]) as usize;
            let start = i + 8;
            if id == b"data" {
                let end = (start + size).min(bytes.len());
                let mut samples = Vec::with_capacity((end - start) / 2);
                for chunk in bytes[start..end].chunks_exact(2) {
                    samples.push(i16::from_le_bytes([chunk[0], chunk[1]]));
                }
                return samples;
            }
            i = start + size + (size & 1);
        }
        panic!("no data chunk");
    }

    #[test]
    #[ignore]
    fn live() {
        let key = std::env::var("DICTATE_KEY").expect("DICTATE_KEY");
        let path = std::env::var("DICTATE_WAV").expect("DICTATE_WAV");
        let samples = load_wav(&path);
        let (audio_tx, audio_rx) = std::sync::mpsc::channel::<Vec<i16>>();
        let (out_tx, out_rx) = std::sync::mpsc::channel::<Said>();
        let start = Instant::now();

        let worker = std::thread::spawn(move || {
            run(
                key,
                vec!["Alex".to_string()],
                true,
                audio_rx,
                out_tx,
            );
        });
        let feeder = std::thread::spawn(move || {
            for chunk in samples.chunks(800) {
                if audio_tx.send(chunk.to_vec()).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });

        for said in out_rx {
            let ms = start.elapsed().as_millis();
            match said {
                Said::Partial(text) => println!("{ms} ms partial: {text}"),
                Said::Final(text) => println!("{ms} ms final: {text}"),
                Said::Failed(msg) => println!("{ms} ms failed: {msg}"),
            }
        }
        let _ = feeder.join();
        let _ = worker.join();
    }

    #[test]
    fn invented_text_is_never_typed() {
        let letter = "I am writing to express my strong interest in the open position at your company.";
        assert_eq!(best_text(letter, ""), "");
        assert_eq!(best_text(letter, "Umm"), "Umm");
        assert_eq!(best_text("Yes.", "Yes"), "Yes.");
        assert_eq!(best_text("Let's meet at four.", "Um, let's meet at 3. Actually, make it 4."), "Let's meet at four.");
        assert_eq!(best_text("", "as heard"), "as heard");
    }
}
