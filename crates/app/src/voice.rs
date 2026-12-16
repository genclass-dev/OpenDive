// Voice: turning a recording into text through an OpenAI-compatible transcription endpoint,
// and speaking the agent's words with the system voice.
// Invariants: the audio goes only to the transcription service the settings name (or, when
// they name none, to the provider's own service, else OpenAI, else Groq, whichever has a key);
// a key is sent only in the Authorization header of that request and is never logged or
// returned; the spoken text is handed to the system voice on standard input, never on a
// command line.

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use opendive_model::Service;
use opendive_runtime::Config;
use parking_lot::Mutex;

#[cfg(test)]
use opendive_runtime::voice::NO_SERVICE;
pub use opendive_runtime::voice::{default_model, Target};

/// Decide where recordings go. `key_of` finds the saved or environment key of a service.
pub fn resolve(cfg: &Config, key_of: &dyn Fn(Service) -> Option<String>) -> Result<Target, String> {
    opendive_runtime::voice::resolve(cfg, key_of, &|s| crate::uiconfig::label(s).to_string())
}

/// The file name the endpoint sees. Services pick the decoder by extension.
pub fn file_name(mime: &str) -> &'static str {
    let base = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "audio/webm" | "video/webm" => "speech.webm",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" | "video/mp4" | "audio/aac" => "speech.mp4",
        "audio/ogg" | "application/ogg" => "speech.ogg",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "speech.wav",
        "audio/mpeg" | "audio/mp3" => "speech.mp3",
        "audio/flac" | "audio/x-flac" => "speech.flac",
        _ => "speech.webm",
    }
}

/// The largest recording sent, in bytes. Both documented services refuse more than 25 MB.
pub const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;

/// Build the multipart request for `{base_url}/audio/transcriptions`.
pub fn request(
    client: &reqwest::Client,
    target: &Target,
    audio: Vec<u8>,
    mime: &str,
) -> Result<reqwest::RequestBuilder, String> {
    if audio.is_empty() {
        return Err("Nothing was recorded.".into());
    }
    if audio.len() > MAX_AUDIO_BYTES {
        return Err("That recording is too long to transcribe.".into());
    }
    let base_mime = mime.split(';').next().unwrap_or("").trim();
    let mut part = reqwest::multipart::Part::bytes(audio).file_name(file_name(mime));
    if !base_mime.is_empty() {
        part = part
            .mime_str(base_mime)
            .map_err(|_| "The recording has an unknown format.".to_string())?;
    }
    let form = reqwest::multipart::Form::new()
        .text("model", target.model.clone())
        .text("response_format", "json")
        .part("file", part);
    let url = format!(
        "{}/audio/transcriptions",
        target.base_url.trim_end_matches('/')
    );
    let mut req = client
        .post(url)
        .timeout(Duration::from_secs(60))
        .multipart(form);
    if !target.key.is_empty() {
        req = req.bearer_auth(&target.key);
    }
    Ok(req)
}

/// Send a recording and return the text.
pub async fn transcribe(
    client: &reqwest::Client,
    target: &Target,
    audio: Vec<u8>,
    mime: &str,
) -> Result<String, String> {
    let name = crate::uiconfig::label(target.service);
    let response = request(client, target, audio, mime)?
        .send()
        .await
        .map_err(|e| format!("Could not reach {name}: {}", plain_reqwest(&e)))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| format!("{name} did not finish its answer: {}", plain_reqwest(&e)))?;
    if !status.is_success() {
        return Err(format!(
            "{name} refused the recording ({}): {}",
            status.as_u16(),
            error_text(&body)
        ));
    }
    parse_text(&body).ok_or_else(|| format!("{name} answered without any text."))
}

/// The transcript in a transcription response (`{"text": "..."}`).
pub fn parse_text(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let text = value.get("text")?.as_str()?.trim();
    Some(text.to_string())
}

/// The human part of an error body, cut to one line.
fn error_text(body: &str) -> String {
    let message = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.get("error"))
                .or_else(|| v.get("message"))
                .and_then(|m| m.as_str().map(str::to_string))
        })
        .unwrap_or_else(|| body.to_string());
    let line: String = message.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = line.chars().take(160).collect();
    if short.is_empty() {
        "no reason given".into()
    } else {
        short
    }
}

fn plain_reqwest(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "it took too long"
    } else if e.is_connect() {
        "no connection"
    } else {
        "the request failed"
    }
}

/// Speaks with the system voice. One utterance at a time; a new one or `stop` cuts the last.
#[derive(Default)]
pub struct Speaker {
    child: Mutex<Option<Child>>,
}

impl Speaker {
    /// Say `text` aloud. Returns at once; failures are silent (speech is a convenience).
    pub fn say(&self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.stop();
        let Some(mut command) = speak_command() else {
            return;
        };
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let Ok(mut child) = command.spawn() else {
            return;
        };
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            // Closing the pipe (the drop at the end of this block) starts the speech.
            let _ = stdin.write_all(text.as_bytes());
        }
        *self.child.lock() = Some(child);
    }

    /// Stop speaking now.
    pub fn stop(&self) {
        if let Some(mut child) = self.child.lock().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The command that reads text on standard input and speaks it.
#[cfg(target_os = "macos")]
fn speak_command() -> Option<Command> {
    let mut c = Command::new("/usr/bin/say");
    // "-f -" reads the text to speak from standard input.
    c.args(["-f", "-"]);
    Some(c)
}

#[cfg(windows)]
fn speak_command() -> Option<Command> {
    use std::os::windows::process::CommandExt;
    /// CREATE_NO_WINDOW: no console window flashes up.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut c = Command::new("powershell.exe");
    c.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        // Standard input is read as UTF-8 whatever the console's code page is.
        "Add-Type -AssemblyName System.Speech; $r = New-Object System.IO.StreamReader([Console]::OpenStandardInput(), [System.Text.Encoding]::UTF8); $v = New-Object System.Speech.Synthesis.SpeechSynthesizer; $v.Speak($r.ReadToEnd())",
    ]);
    c.creation_flags(CREATE_NO_WINDOW);
    Some(c)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn speak_command() -> Option<Command> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendive_model::ProviderConfig;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn cfg(service: Service) -> Config {
        Config {
            provider: ProviderConfig::preset(service),
            ..Config::default()
        }
    }

    fn keys(have: &'static [Service]) -> impl Fn(Service) -> Option<String> {
        move |s| have.contains(&s).then(|| format!("key-for-{}", s.name()))
    }

    #[test]
    fn the_providers_own_service_is_used_when_it_transcribes() {
        let t = resolve(
            &cfg(Service::Groq),
            &keys(&[Service::Groq, Service::OpenAi]),
        )
        .unwrap();
        assert_eq!(t.service, Service::Groq);
        assert_eq!(t.model, "whisper-large-v3-turbo");
        assert_eq!(t.base_url, "https://api.groq.com/openai/v1");
        assert_eq!(t.key, "key-for-groq");
    }

    #[test]
    fn falls_back_to_openai_then_groq_by_available_key() {
        let anthropic = cfg(Service::Anthropic);
        assert_eq!(
            resolve(
                &anthropic,
                &keys(&[Service::Anthropic, Service::OpenAi, Service::Groq])
            )
            .unwrap()
            .service,
            Service::OpenAi
        );
        assert_eq!(
            resolve(&anthropic, &keys(&[Service::Anthropic, Service::Groq]))
                .unwrap()
                .service,
            Service::Groq
        );
        assert_eq!(
            resolve(&anthropic, &keys(&[Service::Anthropic])).unwrap_err(),
            NO_SERVICE
        );
        assert_eq!(
            resolve(&cfg(Service::Ollama), &keys(&[])).unwrap_err(),
            NO_SERVICE
        );
    }

    #[test]
    fn a_named_service_wins_and_needs_its_key() {
        let mut c = cfg(Service::Anthropic);
        c.voice.service = "openai".into();
        let err = resolve(&c, &keys(&[Service::Groq])).unwrap_err();
        assert!(err.contains("OpenAI"), "{err}");
        c.voice.model = "my-model".into();
        let t = resolve(&c, &keys(&[Service::OpenAi])).unwrap();
        assert_eq!((t.service, t.model.as_str()), (Service::OpenAi, "my-model"));
    }

    #[test]
    fn a_local_server_works_once_a_model_is_typed() {
        let mut c = cfg(Service::LlamaCpp);
        c.voice.model = "whisper-local".into();
        let t = resolve(&c, &keys(&[])).unwrap();
        assert_eq!(t.base_url, "http://127.0.0.1:8080/v1");
        assert!(t.key.is_empty());
        c.voice.enabled = false;
        assert!(resolve(&c, &keys(&[])).unwrap_err().contains("turned off"));
    }

    #[test]
    fn debug_never_shows_the_key() {
        let t = Target {
            service: Service::OpenAi,
            base_url: "x".into(),
            model: "m".into(),
            key: "secret-value".into(),
        };
        assert!(!format!("{t:?}").contains("secret-value"));
    }

    #[test]
    fn file_names_follow_the_recording_format() {
        assert_eq!(file_name("audio/webm;codecs=opus"), "speech.webm");
        assert_eq!(file_name("audio/mp4"), "speech.mp4");
        assert_eq!(file_name("audio/ogg; codecs=opus"), "speech.ogg");
        assert_eq!(file_name(""), "speech.webm");
    }

    #[test]
    fn responses_are_read_and_errors_are_one_plain_line() {
        assert_eq!(
            parse_text(r#"{"text":" open the mail app ","languages":["en"]}"#).as_deref(),
            Some("open the mail app")
        );
        assert_eq!(parse_text("not json"), None);
        assert_eq!(
            error_text(r#"{"error":{"message":"Invalid\n  file format."}}"#),
            "Invalid file format."
        );
        assert_eq!(error_text(""), "no reason given");
    }

    /// A one-request HTTP server: returns what it received and answers with `reply`.
    async fn fake_server(
        status: &'static str,
        reply: &'static str,
    ) -> (String, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                received.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&received).to_string();
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let length = text[..head_end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if received.len() >= head_end + 4 + length {
                        break;
                    }
                }
            }
            let response = format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}", reply.len());
            socket.write_all(response.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
            received
        });
        (format!("http://{addr}/v1"), handle)
    }

    #[tokio::test]
    async fn the_request_is_a_multipart_post_with_model_file_and_bearer_key() {
        let (base_url, server) = fake_server("200 OK", r#"{"text":"turn on dark mode"}"#).await;
        let target = Target {
            service: Service::OpenAi,
            base_url,
            model: "gpt-transcribe".into(),
            key: "test-key-123".into(),
        };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let text = transcribe(
            &client,
            &target,
            b"RIFFfake-audio-bytes".to_vec(),
            "audio/webm;codecs=opus",
        )
        .await
        .unwrap();
        assert_eq!(text, "turn on dark mode");

        let received = String::from_utf8_lossy(&server.await.unwrap()).to_string();
        let lower = received.to_ascii_lowercase();
        assert!(
            received.starts_with("POST /v1/audio/transcriptions HTTP/1.1"),
            "{received}"
        );
        assert!(
            lower.contains("authorization: bearer test-key-123"),
            "{received}"
        );
        assert!(
            lower.contains("content-type: multipart/form-data; boundary="),
            "{received}"
        );
        assert!(
            received.contains("name=\"model\"") && received.contains("gpt-transcribe"),
            "{received}"
        );
        assert!(
            received.contains("name=\"file\"; filename=\"speech.webm\""),
            "{received}"
        );
        assert!(lower.contains("content-type: audio/webm"), "{received}");
        assert!(received.contains("RIFFfake-audio-bytes"), "{received}");
    }

    #[tokio::test]
    async fn a_refusal_is_reported_with_the_services_reason_and_no_key() {
        let (base_url, server) = fake_server(
            "401 Unauthorized",
            r#"{"error":{"message":"Incorrect API key provided."}}"#,
        )
        .await;
        let target = Target {
            service: Service::Groq,
            base_url,
            model: "whisper-large-v3-turbo".into(),
            key: "test-key-456".into(),
        };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let err = transcribe(&client, &target, vec![1, 2, 3], "audio/mp4")
            .await
            .unwrap_err();
        assert!(
            err.contains("Groq") && err.contains("401") && err.contains("Incorrect API key"),
            "{err}"
        );
        assert!(!err.contains("test-key-456"));
        let received = String::from_utf8_lossy(&server.await.unwrap()).to_string();
        assert!(received.contains("filename=\"speech.mp4\""), "{received}");
    }

    #[tokio::test]
    async fn empty_and_oversized_recordings_never_leave_the_computer() {
        let target = Target {
            service: Service::OpenAi,
            base_url: "http://127.0.0.1:9".into(),
            model: "m".into(),
            key: String::new(),
        };
        let client = reqwest::Client::new();
        assert!(request(&client, &target, Vec::new(), "audio/webm").is_err());
        assert!(request(&client, &target, vec![0; MAX_AUDIO_BYTES + 1], "audio/webm").is_err());
    }
}
