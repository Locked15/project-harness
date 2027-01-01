//! Blocking LiteLLM transport, for the voice worker only.
use super::{
    Advisory, DialogueAdapter, Error, Gateway, JSON, MP3, Models, Profile, Response, Role,
    chat_payload, speech_payload, wav,
};
use reqwest::{
    blocking::{Client as Http, RequestBuilder, multipart},
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue},
};
use serde_json::Value;
use std::io::{Cursor, Read};
use std::time::Duration;
use symphonia::core::{
    codecs::{CODEC_TYPE_MP3, DecoderOptions},
    errors::Error as DecodeError,
    io::MediaSourceStream,
    probe::Hint,
};

const MAX_JSON: usize = 256 * 1024;
const MAX_MP3: usize = 4 * 1024 * 1024;

pub struct Client {
    http: Http,
    endpoint: String,
    authorization: HeaderValue,
    models: Models,
}

#[cfg(unix)]
fn key_header(path: &std::path::Path) -> Result<HeaderValue, Error> {
    use std::{
        ffi::CString,
        fs::File,
        os::unix::{
            ffi::OsStrExt,
            fs::MetadataExt,
            io::{AsRawFd, FromRawFd},
        },
        path::Component,
    };
    use zeroize::Zeroizing;
    let mut components = path.components().peekable();
    if components.next() != Some(Component::RootDir) {
        return Err(Error::Credential);
    }
    // Resolve every component relative to an open directory, never following symlinks.
    let mut file = File::open("/").map_err(|_| Error::Credential)?;
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(Error::Credential);
        };
        let name = CString::new(name.as_bytes()).map_err(|_| Error::Credential)?;
        let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        if components.peek().is_some() {
            flags |= libc::O_DIRECTORY;
        }
        // SAFETY: file and the NUL-terminated name remain alive throughout openat.
        let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(Error::Credential);
        }
        // SAFETY: openat returned a new descriptor owned exclusively by this File.
        file = unsafe { File::from_raw_fd(fd) };
    }
    let metadata = file.metadata().map_err(|_| Error::Credential)?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if !metadata.is_file()
        || metadata.uid() != uid
        || metadata.mode() & 0o7777 != 0o600
        || metadata.nlink() != 1
        || metadata.len() > 4096
    {
        return Err(Error::Credential);
    }
    let mut token = Zeroizing::new(Vec::with_capacity(4104));
    token.extend_from_slice(b"Bearer ");
    file.take(4097)
        .read_to_end(&mut token)
        .map_err(|_| Error::Credential)?;
    if token.len() > 4103 {
        return Err(Error::Credential);
    }
    if token.last() == Some(&b'\n') {
        token.pop();
        if token.last() == Some(&b'\r') {
            token.pop();
        }
    }
    if token.len() <= 7 || !token[7..].iter().all(u8::is_ascii_graphic) {
        return Err(Error::Credential);
    }
    let mut header = HeaderValue::from_bytes(&token).map_err(|_| Error::Credential)?;
    header.set_sensitive(true);
    Ok(header)
}

#[cfg(unix)]
fn authorization(gateway: &Gateway) -> Result<HeaderValue, Error> {
    let home = std::env::home_dir().ok_or(Error::Credential)?;
    let relative = gateway
        .key_file
        .strip_prefix("~/")
        .ok_or(Error::Credential)?;
    key_header(&home.join(relative))
}

// No fallback to a file whose ACL we cannot verify.
#[cfg(not(unix))]
fn authorization(_: &Gateway) -> Result<HeaderValue, Error> {
    Err(Error::Credential)
}

fn read_body(
    status: u16,
    content_type: &str,
    expected: &'static str,
    body: impl Read,
) -> Result<Response, Error> {
    if !(200..300).contains(&status) {
        return Err(Error::Http(status));
    }
    let mime = content_type.split(';').next().unwrap_or("").trim();
    if !mime.eq_ignore_ascii_case(expected)
        && !(expected == MP3 && mime.eq_ignore_ascii_case("audio/mp3"))
    {
        return Err(Error::InvalidResponse);
    }
    let limit = if expected == MP3 { MAX_MP3 } else { MAX_JSON };
    let mut bytes = Vec::new();
    body.take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Transport)?;
    if bytes.is_empty() || bytes.len() > limit {
        return Err(Error::InvalidResponse);
    }
    Ok(Response {
        status,
        content_type: expected,
        body: bytes,
    })
}

fn speech_error(code: u16, response: impl Read) -> Error {
    // Do not surface the raw response: provider errors can contain private payloads.
    let mut diagnostic = Vec::new();
    if response.take(16384).read_to_end(&mut diagnostic).is_ok() {
        let body = String::from_utf8_lossy(&diagnostic).to_ascii_lowercase();
        if body.contains("unknown fish voice") || body.contains("unknown voice") {
            return Error::UnknownVoice;
        }
        if body.contains("voice") && (body.contains("required") || body.contains("missing")) {
            return Error::MissingVoice;
        }
    }
    Error::Http(code)
}

fn mp3_duration(bytes: &[u8]) -> Result<f64, Error> {
    // Limit probing to plausible MP3 payloads, including tagged MP3s.
    if !(bytes.starts_with(b"ID3") || matches!(bytes, [0xff,b,..] if b & 0xe0 == 0xe0)) {
        return Err(Error::InvalidResponse);
    }
    let stream = MediaSourceStream::new(Box::new(Cursor::new(bytes.to_vec())), Default::default());
    let mut hint = Hint::new();
    hint.with_extension("mp3");
    let mut reader = symphonia::default::get_probe()
        .format(&hint, stream, &Default::default(), &Default::default())
        .map_err(|_| Error::InvalidResponse)?
        .format;
    let track = reader.default_track().ok_or(Error::InvalidResponse)?;
    if track.codec_params.codec != CODEC_TYPE_MP3 {
        return Err(Error::InvalidResponse);
    }
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|_| Error::InvalidResponse)?;
    let mut duration = 0.0;
    let mut last_packet = None;
    loop {
        let packet = match reader.next_packet() {
            Ok(p) => p,
            Err(DecodeError::IoError(err)) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(_) => return Err(Error::InvalidResponse),
        };
        let audio = decoder
            .decode(&packet)
            .map_err(|_| Error::InvalidResponse)?;
        duration += audio.frames() as f64 / audio.spec().rate as f64;
        last_packet = Some(packet);
        if !duration.is_finite() || duration > 30.0 {
            return Err(Error::InvalidResponse);
        }
    }
    // Symphonia uses UnexpectedEof for both clean ends and truncated frames.
    // Permit an ID3v1 footer, but no partial frame after the last decoded one.
    let audio_end = if bytes.len() >= 128 && bytes[bytes.len() - 128..].starts_with(b"TAG") {
        &bytes[..bytes.len() - 128]
    } else {
        bytes
    };
    if duration < 0.05 || !audio_end.ends_with(&last_packet.ok_or(Error::InvalidResponse)?.data) {
        return Err(Error::InvalidResponse);
    }
    Ok(duration)
}

impl Client {
    pub(super) fn new(profile: Profile) -> Result<Self, Error> {
        let gateway = profile.gateway.ok_or(Error::InvalidProfile)?;
        gateway.validate()?;
        let authorization = authorization(&gateway)?;
        let http = Http::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| Error::Transport)?;
        Ok(Self {
            http,
            endpoint: gateway.origin.trim_end_matches('/').to_owned(),
            authorization,
            models: profile.models,
        })
    }

    fn post(&self, path: &'static str) -> RequestBuilder {
        self.http
            .post(format!("{}{path}", self.endpoint))
            .header(AUTHORIZATION, self.authorization.clone())
    }

    fn send(&self, request: RequestBuilder, expected: &'static str) -> Result<Response, Error> {
        let response = request.send().map_err(|e| {
            if e.is_timeout() {
                Error::Timeout
            } else {
                Error::Transport
            }
        })?;
        if expected == MP3 && matches!(response.status().as_u16(), 400 | 422) {
            let code = response.status().as_u16();
            return Err(speech_error(code, response));
        }
        let mime = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or("")
            .to_string();
        read_body(response.status().as_u16(), &mime, expected, response)
    }

    pub(super) fn transcribe(&self, pcm: &[i16], language: Option<&str>) -> Result<String, Error> {
        let file = multipart::Part::bytes(wav(pcm, language)?)
            .file_name("speech.wav")
            .mime_str("audio/wav")
            .map_err(|_| Error::InvalidInput)?;
        let mut form = multipart::Form::new()
            .part("file", file)
            .text("model", self.models.stt.clone())
            .text("response_format", "json");
        if let Some(lang) = language {
            form = form.text("language", lang.to_owned());
        }
        let request = self.post("/v1/audio/transcriptions").multipart(form);
        let text = self.send(request, JSON)?.text("/text")?;
        if text.len() > 4096 || text.chars().any(char::is_control) {
            return Err(Error::InvalidResponse);
        }
        Ok(text)
    }

    pub(super) fn complete(&self, body: &Value) -> Result<String, Error> {
        self.complete_with_timeout(body, Duration::from_secs(30))
    }

    pub(super) fn advise(&self, turn: &Advisory<'_>, timeout: Duration) -> Result<String, Error> {
        self.complete_with_timeout(&turn.payload(&self.models), timeout)
    }

    pub fn dialogue(&self, system: &str, data: Value, timeout: Duration) -> Result<String, Error> {
        let body = serde_json::json!({"model":self.models.for_role(Role::Character),"stream":false,"max_tokens":240,
            "messages":[{"role":"system","content":system},{"role":"user","content":data.to_string()}]});
        self.complete_with_timeout(&body, timeout)
    }

    pub fn player_draft(
        &self,
        system: &str,
        data: Value,
        timeout: Duration,
    ) -> Result<String, Error> {
        let body = serde_json::json!({"model":self.models.for_role(Role::PlayerCharacter),"stream":false,"max_tokens":96,
            "messages":[{"role":"system","content":system},{"role":"user","content":data.to_string()}]});
        self.complete_with_timeout(&body, timeout)
    }

    fn complete_with_timeout(&self, body: &Value, timeout: Duration) -> Result<String, Error> {
        let request = self
            .post("/v1/chat/completions")
            .json(body)
            .timeout(timeout);
        let response = self.send(request, JSON)?;
        let value: Value =
            serde_json::from_slice(&response.body).map_err(|_| Error::InvalidResponse)?;
        chat_text(&value)
    }

    pub(super) fn reply<A: DialogueAdapter>(
        &self,
        name: &str,
        question: &str,
        history: &[(&str, &str)],
        language: &str,
    ) -> Result<String, Error> {
        let body = chat_payload::<A>(&self.models, name, question, history, language)?;
        self.complete(&body)
    }

    pub(super) fn target_model(&self) -> &str {
        &self.models.target
    }

    pub(super) fn speech(&self, text: &str) -> Result<(Vec<u8>, f64), Error> {
        let body = speech_payload(&self.models, text)?;
        let request = self.post("/v1/audio/speech").json(&body);
        let clip = self.send(request, MP3)?.body;
        let duration = mp3_duration(&clip)?;
        Ok((clip, duration))
    }
}

fn chat_text(value: &Value) -> Result<String, Error> {
    let choice = &value["choices"][0];
    if !value["error"].is_null()
        || !choice["message"]["tool_calls"].is_null()
        || choice["finish_reason"] != "stop"
    {
        return Err(Error::InvalidResponse);
    }
    choice["message"]["content"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or(Error::InvalidResponse)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::silent_mp3;

    #[test]
    fn safe_voice_diagnostics() {
        assert_eq!(
            speech_error(400, b"Unknown Fish voice." as &[u8]),
            Error::UnknownVoice
        );
        assert_eq!(
            speech_error(422, b"Field required: voice" as &[u8]),
            Error::MissingVoice
        );
        assert_eq!(speech_error(400, b"private" as &[u8]), Error::Http(400));
    }

    #[test]
    fn validate_speech_before_publish() {
        let duration = mp3_duration(&silent_mp3()).unwrap();
        assert!((duration - 2.4).abs() < 0.0001);
        let mut partial = silent_mp3();
        partial.pop();
        assert_eq!(mp3_duration(&partial), Err(Error::InvalidResponse));
        let mut tagged = silent_mp3();
        tagged.extend(b"TAG");
        tagged.extend([0; 125]);
        assert!((mp3_duration(&tagged).unwrap() - 2.4).abs() < 0.0001);
        for bad in [
            br#"{"error":"private"}"#.as_slice(),
            b"ID3",
            b"RIFF",
            b"\xff\xfb\x94\xc0\0",
        ] {
            assert_eq!(mp3_duration(bad), Err(Error::InvalidResponse));
        }
        assert_eq!(
            mp3_duration(&silent_mp3().repeat(13)),
            Err(Error::InvalidResponse)
        );
    }

    #[test]
    fn response_limits_and_mime() {
        let bytes = b"{}";
        for status in [301, 302, 307, 401, 403, 429, 500] {
            assert!(
                matches!(read_body(status, JSON, MP3, bytes.as_slice()), Err(Error::Http(code)) if code==status)
            );
        }
        assert!(
            read_body(
                200,
                "application/json; charset=utf-8",
                JSON,
                bytes.as_slice()
            )
            .is_ok()
        );
        assert!(read_body(200, JSON, MP3, bytes.as_slice()).is_err());
        assert!(read_body(200, JSON, JSON, std::io::repeat(0)).is_err());
        assert!(read_body(200, MP3, MP3, std::io::repeat(0)).is_err());
        assert!(read_body(200, MP3, MP3, std::io::empty()).is_err());
    }

    #[test]
    fn completed_plain_chat_only() {
        use serde_json::json;
        let mut reply =
            json!({"choices":[{"message":{"content":" fixture "},"finish_reason":"stop"}]});
        assert_eq!(chat_text(&reply).unwrap(), "fixture");
        reply["choices"][0]["finish_reason"] = json!("length");
        assert!(chat_text(&reply).is_err());
        reply["choices"][0]["finish_reason"] = json!("stop");
        reply["choices"][0]["message"]["tool_calls"] = json!([{}]);
        assert!(chat_text(&reply).is_err());
        assert!(chat_text(&json!({"error":"private"})).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn synthetic_credential_requires_owner_only_regular_file() {
        use std::{
            fs,
            os::unix::fs::{PermissionsExt, symlink},
        };
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let dir = base.join("keys");
        fs::create_dir(&dir).unwrap();
        let file = dir.join("test");
        fs::write(&file, b"synthetic-token\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(key_header(&file).is_err());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let header = key_header(&file).unwrap();
        assert!(header.is_sensitive());
        assert_eq!(header, "Bearer synthetic-token");
        assert!(!format!("{header:?}").contains("synthetic-token"));
        symlink(&file, base.join("alias")).unwrap();
        symlink(&dir, base.join("linked-dir")).unwrap();
        assert!(key_header(&base.join("alias")).is_err());
        assert!(key_header(&base.join("linked-dir/test")).is_err());
        for malformed in [b"".as_slice(), b"one\ntwo", b"key data", &[b'a'; 4097]] {
            fs::write(&file, malformed).unwrap();
            assert!(key_header(&file).is_err());
        }
    }
}
