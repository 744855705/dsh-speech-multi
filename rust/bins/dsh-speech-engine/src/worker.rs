//! `dsh-speech-engine worker --payload <json>` isolated sherpa-onnx recognizer.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{json, Value};
use speech_audio::chunking::ChunkingPolicy;
use speech_audio::detect::{detect_regions, DetectionOptions};
use speech_audio::hotwords::phrases_for;
use speech_audio::wav::decode_wave;
use speech_sherpa::config::{FamilyOptions, ModelPaths};
use speech_sherpa::{decode_recording, DecodeRequest, OfflineRecognizer, SherpaApi};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChunkingPayload {
    block_seconds: f64,
    min_block_seconds: f64,
    hard_cap_seconds: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DetectionPayload {
    threshold: f64,
    min_silence_seconds: f64,
    min_speech_seconds: f64,
    max_speech_seconds: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorkerPayload {
    model_id: String,
    family: String,
    root: String,
    threads: u32,
    max_audio_bytes: u64,
    chunking: ChunkingPayload,
    #[serde(default)]
    hotwords: Option<Vec<String>>,
    #[serde(default)]
    vad_directory: Option<String>,
    detection: DetectionPayload,
}

fn validate_payload(payload: &WorkerPayload) -> Result<(), String> {
    if payload.model_id.is_empty() {
        return Err(String::from("modelId must not be empty"));
    }
    if payload.family.is_empty() {
        return Err(String::from("family must not be empty"));
    }
    if payload.root.is_empty() {
        return Err(String::from("root must not be empty"));
    }
    if payload.threads == 0 {
        return Err(String::from("threads must be positive"));
    }
    if payload.max_audio_bytes == 0 {
        return Err(String::from("maxAudioBytes must be positive"));
    }
    if !payload.chunking.block_seconds.is_finite() || payload.chunking.block_seconds <= 0.0 {
        return Err(String::from("chunking.blockSeconds must be positive"));
    }
    if !payload.chunking.min_block_seconds.is_finite() || payload.chunking.min_block_seconds < 0.0 {
        return Err(String::from(
            "chunking.minBlockSeconds must be non-negative",
        ));
    }
    if !payload.chunking.hard_cap_seconds.is_finite() || payload.chunking.hard_cap_seconds <= 0.0 {
        return Err(String::from("chunking.hardCapSeconds must be positive"));
    }
    if let Some(hotwords) = &payload.hotwords {
        if hotwords.iter().any(|term| term.is_empty()) {
            return Err(String::from("hotwords must not contain empty strings"));
        }
    }
    if let Some(vad) = &payload.vad_directory {
        if vad.is_empty() {
            return Err(String::from("vadDirectory must not be empty"));
        }
    }
    if !payload.detection.threshold.is_finite()
        || !(0.0..=1.0).contains(&payload.detection.threshold)
    {
        return Err(String::from("detection.threshold must be between 0 and 1"));
    }
    for (name, value) in [
        (
            "detection.minSilenceSeconds",
            payload.detection.min_silence_seconds,
        ),
        (
            "detection.minSpeechSeconds",
            payload.detection.min_speech_seconds,
        ),
        (
            "detection.maxSpeechSeconds",
            payload.detection.max_speech_seconds,
        ),
    ] {
        if !value.is_finite() || value < 0.0 {
            return Err(format!("{name} must be a non-negative number"));
        }
    }
    if payload.detection.max_speech_seconds <= 0.0 {
        return Err(String::from("detection.maxSpeechSeconds must be positive"));
    }
    Ok(())
}

fn validate_token(token: &str) -> Result<(), String> {
    if token.len() == 64
        && token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(String::from(
            "DSH_SPEECH_TOKEN must be 64 lowercase hex characters",
        ))
    }
}

fn build_recognizer(payload: &WorkerPayload) -> Result<OfflineRecognizer, String> {
    let strategy = speech_sherpa::strategy_for_id(&payload.family)
        .ok_or_else(|| format!("unknown family: {}", payload.family))?;
    let threads = i32::try_from(payload.threads).map_err(|_| String::from("threads overflow"))?;
    let options = FamilyOptions {
        threads,
        audio_seconds: payload.chunking.hard_cap_seconds,
        hotwords: payload.hotwords.clone().unwrap_or_default(),
    };
    let spec = strategy.engine(&ModelPaths::new(&payload.root), &options);
    let api = Arc::new(SherpaApi::load(None).map_err(|error| error.to_string())?);
    OfflineRecognizer::create(api, &spec).map_err(|error| error.to_string())
}

fn decode_audio(
    recognizer: &OfflineRecognizer,
    payload: &WorkerPayload,
    audio: &[u8],
) -> Result<Value, String> {
    let wave = decode_wave(audio).map_err(|error| error.to_string())?;
    let threads = i32::try_from(payload.threads).map_err(|_| String::from("threads overflow"))?;
    let detection = DetectionOptions {
        threshold: payload.detection.threshold as f32,
        min_silence_seconds: payload.detection.min_silence_seconds,
        min_speech_seconds: payload.detection.min_speech_seconds,
        max_speech_seconds: payload.detection.max_speech_seconds,
        threads,
    };
    let vad_directory = payload.vad_directory.as_deref().map(Path::new);
    let segments = detect_regions(
        &wave.samples,
        wave.sample_rate as usize,
        vad_directory,
        None,
        &detection,
    );
    let policy = ChunkingPolicy {
        block_seconds: payload.chunking.block_seconds,
        min_block_seconds: payload.chunking.min_block_seconds,
        hard_cap_seconds: payload.chunking.hard_cap_seconds,
    };
    let hotwords = payload.hotwords.clone().unwrap_or_default();
    let phrases = if payload.family == "xasr" && !hotwords.is_empty() {
        Some(phrases_for(&hotwords))
    } else {
        None
    };
    let request = DecodeRequest {
        model_id: &payload.model_id,
        policy: &policy,
        samples: &wave.samples,
        sample_rate: wave.sample_rate as usize,
        hotwords: phrases.as_deref(),
        segments: &segments,
    };
    let result = decode_recording(recognizer, &request).map_err(|error| error.to_string())?;
    Ok(json!({
        "text": result.text,
        "blocks": result.blocks,
        "audioSeconds": result.audio_seconds,
        "speechSeconds": result.speech_seconds,
        "inferenceSeconds": result.inference_seconds,
    }))
}

type Handler = Arc<dyn Fn(Vec<u8>, Arc<AtomicBool>) -> Result<Value, String> + Send + Sync>;

/// Run the worker process until killed.
pub async fn run_worker(payload_text: &str) -> Result<(), String> {
    let payload: WorkerPayload = serde_json::from_str(payload_text)
        .map_err(|error| format!("invalid worker payload: {error}"))?;
    validate_payload(&payload)?;
    let token = std::env::var("DSH_SPEECH_TOKEN")
        .map_err(|_| String::from("DSH_SPEECH_TOKEN is missing"))?;
    validate_token(&token)?;
    std::env::remove_var("DSH_SPEECH_TOKEN");

    let thread_payload = payload.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let (job_tx, job_rx) = std::sync::mpsc::channel::<(
        Vec<u8>,
        Arc<AtomicBool>,
        std::sync::mpsc::Sender<Result<Value, String>>,
    )>();
    std::thread::spawn(move || match build_recognizer(&thread_payload) {
        Ok(recognizer) => {
            let _ = ready_tx.send(Ok(()));
            while let Ok((audio, cancelled, reply)) = job_rx.recv() {
                if cancelled.load(Ordering::SeqCst) {
                    let _ = reply.send(Err(String::from("speech-multi request cancelled")));
                    continue;
                }
                let result = decode_audio(&recognizer, &thread_payload, &audio);
                let _ = reply.send(result);
            }
        }
        Err(error) => {
            let _ = ready_tx.send(Err(error));
        }
    });
    let ready = ready_rx
        .recv()
        .map_err(|_| String::from("speech-multi worker recognizer thread stopped"))?;
    ready?;
    let job_tx = Arc::new(Mutex::new(job_tx));
    let max_audio_bytes = payload.max_audio_bytes;
    let handler: Handler = Arc::new(move |audio: Vec<u8>, cancelled: Arc<AtomicBool>| {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        {
            let sender = job_tx
                .lock()
                .map_err(|_| String::from("speech-multi worker recognizer lock poisoned"))?;
            sender
                .send((audio, cancelled, reply_tx))
                .map_err(|_| String::from("speech-multi worker recognizer stopped"))?;
        }
        reply_rx
            .recv()
            .map_err(|_| String::from("speech-multi worker recognizer stopped"))?
    });
    let (listener, port) = bind_worker_port().await?;
    println!("{{\"port\":{port}}}");
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    let token = Arc::new(token);
    let closed = Arc::new(AtomicBool::new(false));
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(pair) => pair,
            Err(error) => return Err(format!("speech-multi worker accept failed: {error}")),
        };
        if closed.load(Ordering::SeqCst) {
            continue;
        }
        let token = Arc::clone(&token);
        let handler = Arc::clone(&handler);
        tokio::spawn(async move {
            let _ = handle_connection(stream, &token, max_audio_bytes, &handler).await;
        });
    }
}

async fn bind_worker_port() -> Result<(TcpListener, u16), String> {
    for _ in 0..8 {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|error| format!("speech-multi worker could not bind loopback: {error}"))?;
        let port = listener
            .local_addr()
            .map_err(|error| format!("speech-multi worker could not inspect port: {error}"))?
            .port();
        if port >= 30_000 {
            return Ok((listener, port));
        }
    }
    Err(String::from(
        "speech-multi worker could not obtain a loopback port at or above 30000",
    ))
}

fn timing_safe_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for index in 0..left.len() {
        difference |= left[index] ^ right[index];
    }
    difference == 0
}

async fn write_reply(
    stream: &mut tokio::net::TcpStream,
    status: u16,
    reason: &str,
    payload: &Value,
) {
    let body = payload.to_string();
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    let _ = stream.write_all(body.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn handle_connection(
    mut stream: tokio::net::TcpStream,
    token: &str,
    max_audio_bytes: u64,
    handler: &Handler,
) -> Result<(), String> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            header_end = position + 4;
            break;
        }
        if buffer.len() > 64 * 1024 {
            write_reply(
                &mut stream,
                400,
                "Bad Request",
                &json!({ "error": "Invalid request" }),
            )
            .await;
            return Ok(());
        }
        let count = stream.read(&mut chunk).await.unwrap_or(0);
        if count == 0 {
            return Ok(());
        }
        buffer.extend_from_slice(&chunk[..count]);
    }
    let headers_text = String::from_utf8_lossy(&buffer[..header_end - 4]).into_owned();
    let mut lines = headers_text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let expected = format!("Bearer {token}");
    let authorization = headers
        .get("authorization")
        .map(String::as_str)
        .unwrap_or("");
    if !timing_safe_eq(authorization.as_bytes(), expected.as_bytes()) {
        write_reply(
            &mut stream,
            401,
            "Unauthorized",
            &json!({ "error": "Unauthorized" }),
        )
        .await;
        return Ok(());
    }
    if method != "POST" || path != "/transcribe" {
        write_reply(
            &mut stream,
            404,
            "Not Found",
            &json!({ "error": "Unknown endpoint" }),
        )
        .await;
        return Ok(());
    }
    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<u64>().ok());
    let Some(content_length) = content_length else {
        write_reply(
            &mut stream,
            413,
            "Payload Too Large",
            &json!({ "error": "Invalid speech audio size", "code": "invalid-input" }),
        )
        .await;
        return Ok(());
    };
    if content_length < 46 || content_length > max_audio_bytes {
        write_reply(
            &mut stream,
            413,
            "Payload Too Large",
            &json!({ "error": "Invalid speech audio size", "code": "invalid-input" }),
        )
        .await;
        return Ok(());
    }
    let mut body = buffer[header_end..].to_vec();
    while (body.len() as u64) < content_length {
        let count = stream.read(&mut chunk).await.unwrap_or(0);
        if count == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..count]);
    }
    if (body.len() as u64) < content_length {
        write_reply(
            &mut stream,
            400,
            "Bad Request",
            &json!({ "error": "Incomplete speech audio payload", "code": "invalid-input" }),
        )
        .await;
        return Ok(());
    }
    body.truncate(content_length as usize);
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancelled_for_job = Arc::clone(&cancelled);
    let handler = Arc::clone(handler);
    let mut job = tokio::task::spawn_blocking(move || handler(body, cancelled_for_job));
    let mut disconnected = false;
    let mut probe = [0u8; 64];
    let result = loop {
        tokio::select! {
            joined = &mut job => break joined,
            read = stream.read(&mut probe), if !disconnected => match read {
                Ok(0) | Err(_) => {
                    disconnected = true;
                    cancelled.store(true, Ordering::SeqCst);
                }
                Ok(_) => {}
            },
        }
    }
    .map_err(|error| error.to_string())?;
    match result {
        Ok(reply) => write_reply(&mut stream, 200, "OK", &reply).await,
        Err(error) => {
            write_reply(
                &mut stream,
                400,
                "Bad Request",
                &json!({ "error": error, "code": "invalid-input" }),
            )
            .await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_validation_accepts_64_lowercase_hex() {
        assert!(validate_token(&"a".repeat(64)).is_ok());
        assert!(validate_token(&"A".repeat(64)).is_err());
        assert!(validate_token("abc").is_err());
    }

    #[test]
    fn payload_validation_rejects_empty_roots() {
        let payload = WorkerPayload {
            model_id: String::from("m"),
            family: String::from("xasr"),
            root: String::new(),
            threads: 2,
            max_audio_bytes: 1024,
            chunking: ChunkingPayload {
                block_seconds: 10.0,
                min_block_seconds: 1.0,
                hard_cap_seconds: 20.0,
            },
            hotwords: None,
            vad_directory: None,
            detection: DetectionPayload {
                threshold: 0.5,
                min_silence_seconds: 0.8,
                min_speech_seconds: 0.1,
                max_speech_seconds: 29.0,
            },
        };
        assert!(validate_payload(&payload).is_err());
    }
}
