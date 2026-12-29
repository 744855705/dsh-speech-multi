use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use speech_gpu::{
    audio_prompt, base64_decode, base64_encode, parse_transcript, transcribe_arguments,
    GpuFilePaths, GpuInferenceProtocol, LlamaServer, ServerOptions, CONTEXT_SHORT,
};
use speech_platform::ServerTuning;
use speech_protocol::CancellationToken;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

#[derive(Debug, Clone)]
struct Captured {
    method: String,
    path: String,
    body: Vec<u8>,
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn read_http_request(stream: &mut TcpStream) -> Option<Captured> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
            break position + 4;
        }
        let count = stream.read(&mut chunk).await.ok()?;
        if count == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..count]);
    };
    let header_text = String::from_utf8_lossy(&buffer[..header_end - 4]).into_owned();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let mut body = buffer[header_end..].to_vec();
    if let Some(length) = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
    {
        while body.len() < length {
            let count = stream.read(&mut chunk).await.ok()?;
            if count == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..count]);
        }
        body.truncate(length);
    } else {
        loop {
            if body.windows(5).any(|window| window == b"0\r\n\r\n") {
                break;
            }
            let count = stream.read(&mut chunk).await.ok()?;
            if count == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..count]);
        }
    }
    Some(Captured { method, path, body })
}

async fn start_fake_server(
    response_json: &'static str,
) -> (u16, Arc<tokio::sync::Mutex<Vec<Captured>>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind fake server");
    let port = listener.local_addr().expect("fake server addr").port();
    let captured = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let captured_clone = Arc::clone(&captured);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let captured = Arc::clone(&captured_clone);
            tokio::spawn(async move {
                if let Some(request) = read_http_request(&mut stream).await {
                    captured.lock().await.push(request);
                }
                let body = response_json;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (port, captured)
}

#[tokio::test]
async fn qwen3_completion_speaks_prompt_and_decodes_content() {
    let (port, captured) = start_fake_server(r#"{"content":"你好世界"}"#).await;
    let server = LlamaServer::attach_for_test(
        port,
        GpuInferenceProtocol::Qwen3Completion,
        Some("<__media__>"),
        Vec::new(),
    );
    let token = CancellationToken::new();
    let audio = b"fake-ri\x00wave";
    let text = server
        .transcribe(
            audio,
            &token,
            512,
            &[String::from("热词"), String::from("测试")],
            Some("zh"),
        )
        .await
        .expect("qwen transcribe");
    assert_eq!(text, "你好世界");
    let requests = captured.lock().await.clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/completion");
    let body: Value = serde_json::from_slice(&requests[0].body).expect("json body");
    let prompt = body["prompt"]["prompt_string"].as_str().expect("prompt");
    assert!(prompt.contains("音频中可能出现以下词语：热词、测试"));
    assert!(prompt.contains("<__media__>"));
    assert_eq!(
        body["prompt"]["multimodal_data"][0].as_str(),
        Some(base64_encode(audio).as_str())
    );
    assert_eq!(body["temperature"], 0);
    assert_eq!(body["n_predict"], 512);
}

#[tokio::test]
async fn cohere_transcription_uses_multipart_and_language() {
    let (port, captured) = start_fake_server(r#"{"text":"cohere result"}"#).await;
    let server = LlamaServer::attach_for_test(
        port,
        GpuInferenceProtocol::OpenaiTranscription,
        None,
        Vec::new(),
    );
    let token = CancellationToken::new();
    let text = server
        .transcribe(b"cohere-audio", &token, 128, &[], Some("zh"))
        .await
        .expect("cohere transcribe");
    assert_eq!(text, "cohere result");
    {
        let requests = captured.lock().await;
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/v1/audio/transcriptions");
        let body = String::from_utf8_lossy(&requests[0].body).into_owned();
        assert!(body.contains("recording.wav"));
        assert!(body.contains("response_format"));
        assert!(body.contains("language"));
        assert!(body.contains("zh"));
    }
    let auto = server
        .transcribe(b"cohere-audio", &token, 128, &[], Some("auto"))
        .await
        .expect("cohere auto");
    assert_eq!(auto, "cohere result");
    {
        let requests = captured.lock().await;
        let body = String::from_utf8_lossy(&requests[1].body).into_owned();
        assert!(!body.contains("name=\"language\""));
    }
}

#[tokio::test]
async fn prompt_and_transcript_helpers_match_contract() {
    let prompt = audio_prompt("<m>", &[String::from("甲"), String::from("乙")]);
    assert!(prompt.contains("甲、乙"));
    assert!(prompt.ends_with("<|im_start|>assistant\n"));
    assert_eq!(
        audio_prompt("<m>", &[]),
        "<|im_start|>user\n<m><|im_end|><|im_start|>assistant\n"
    );
    assert_eq!(
        parse_transcript("language Chinese<asr_text>你好\n 世界\n"),
        "你好世界"
    );
    assert_eq!(
        base64_decode(&base64_encode(b"hello world")).expect("decode"),
        b"hello world".to_vec()
    );
    assert!(base64_decode("not base64").is_err());
    assert!(base64_decode("abc").is_err());
    assert_eq!(base64_encode(b""), "");

    let files = GpuFilePaths {
        model: PathBuf::from("model.gguf"),
        mmproj: PathBuf::from("mmproj.gguf"),
    };
    let args = transcribe_arguments(
        &files,
        std::path::Path::new("audio.wav"),
        10.0,
        4,
        true,
        GpuInferenceProtocol::Qwen3Completion,
        None,
    );
    assert!(args.windows(2).any(|pair| pair == ["-ngl", "0"]));
    assert!(args.contains(&String::from("--no-mmproj-offload")));
    assert!(args.windows(2).any(|pair| pair == ["-p", "转写这段音频。"]));
    assert!(args.contains(&CONTEXT_SHORT.to_string()));
    let args = transcribe_arguments(
        &files,
        std::path::Path::new("audio.wav"),
        200.0,
        4,
        false,
        GpuInferenceProtocol::OpenaiTranscription,
        Some("zh"),
    );
    assert!(args
        .windows(2)
        .any(|pair| pair == ["-sys", "<|verbatim|><|zh|>"]));
    assert!(args.windows(2).any(|pair| pair == ["-p", "<__media__>"]));
    assert!(!args.contains(&String::from("--no-mmproj-offload")));
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_a_starting_fake_server_kills_it_promptly() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = std::env::temp_dir().join(format!(
        "dsh-gpu-cancel-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&directory).expect("temp directory");
    let script = directory.join("fake-llama.sh");
    std::fs::write(&script, "#!/bin/sh\nexec sleep 30\n").expect("write script");
    let mut permissions = std::fs::metadata(&script)
        .expect("script metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&script, permissions).expect("chmod script");
    let options = ServerOptions {
        binary: script,
        files: GpuFilePaths {
            model: PathBuf::from("model.gguf"),
            mmproj: PathBuf::from("mmproj.gguf"),
        },
        protocol: GpuInferenceProtocol::Qwen3Completion,
        threads: 1,
        environment: std::collections::BTreeMap::new(),
        on_log: None,
        hotwords: Vec::new(),
        tuning: ServerTuning::default(),
        on_stopped: None,
    };
    let server = Arc::new(LlamaServer::new(options));
    let token = CancellationToken::new();
    let token_for_task = token.clone();
    let server_for_task = Arc::clone(&server);
    let handle = tokio::spawn(async move { server_for_task.start(&token_for_task).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let pid = server.pid().expect("fake server pid");
    token.cancel();
    let started = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(6), handle)
        .await
        .expect("startup should finish after cancel")
        .expect("task join");
    assert!(result.is_err(), "cancelled startup must fail");
    assert!(started.elapsed() < Duration::from_secs(4));
    let mut exited = false;
    for _ in 0..40 {
        if !speech_platform::process_alive(pid) {
            exited = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(exited, "fake server process should be gone");
    assert_eq!(server.pid(), None);
    let _ = std::fs::remove_dir_all(&directory);
}

#[cfg(unix)]
#[tokio::test]
async fn llama_server_drains_stderr_concurrently_without_deadlock() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let directory = std::env::temp_dir().join(format!(
        "dsh-gpu-stderr-flood-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&directory).expect("temp directory");
    let script = directory.join("fake-llama-stderr-flood.py");
    let body = r#"#!/usr/bin/env python3
import http.server
import sys

port = None
args = sys.argv[1:]
for idx, arg in enumerate(args):
    if arg == "--port" and idx + 1 < len(args):
        port = int(args[idx + 1])
        break

# Keep stdout completely open and silent while flooding stderr past the 64 KiB pipe buffer.
flood_line = ("llama-stderr-flood-" + ("x" * 200) + "\n")
for _ in range(1500):
    sys.stderr.write(flood_line)
sys.stderr.write("llama-server listening on 127.0.0.1\n")
sys.stderr.flush()

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        pass
    def do_GET(self):
        if self.path == "/health":
            payload = b'{"status":"ok"}'
        elif self.path == "/slots":
            payload = b'[{"id":0,"is_processing":false}]'
        else:
            self.send_response(404)
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        if length:
            self.rfile.read(length)
        for _ in range(800):
            sys.stderr.write(flood_line)
        sys.stderr.write("llama-request-done\n")
        sys.stderr.flush()
        payload = b'{"text":"stderr flood ok"}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
"#;
    std::fs::write(&script, body).expect("write fake server");
    let mut permissions = std::fs::metadata(&script)
        .expect("script metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&script, permissions).expect("chmod script");

    let seen_lines = Arc::new(AtomicUsize::new(0));
    let seen_clone = Arc::clone(&seen_lines);
    let options = ServerOptions {
        binary: script,
        files: GpuFilePaths {
            model: PathBuf::from("model.gguf"),
            mmproj: PathBuf::from("mmproj.gguf"),
        },
        protocol: GpuInferenceProtocol::OpenaiTranscription,
        threads: 1,
        environment: std::collections::BTreeMap::new(),
        on_log: Some(Arc::new(move |_line| {
            seen_clone.fetch_add(1, Ordering::SeqCst);
        })),
        hotwords: Vec::new(),
        tuning: ServerTuning::default(),
        on_stopped: None,
    };
    let server = LlamaServer::new(options);
    let token = CancellationToken::new();

    let port = tokio::time::timeout(Duration::from_secs(10), server.start(&token))
        .await
        .expect("start must not deadlock when stderr exceeds 64 KiB")
        .expect("start succeeds");
    assert!(port > 0);

    let text = tokio::time::timeout(
        Duration::from_secs(10),
        server.transcribe_with_timeout(b"wav-bytes", &token, 64, &[], Some("zh"), 5_000),
    )
    .await
    .expect("transcribe must not deadlock on stderr flood")
    .expect("transcribe succeeds");
    assert_eq!(text, "stderr flood ok");

    server.ping(&token).await.expect("ping succeeds");
    assert!(seen_lines.load(Ordering::SeqCst) > 0, "on_log must receive stderr lines");
    assert!(
        server.log_tail(4).contains("llama-request-done"),
        "log_tail should include recent stderr output"
    );

    server.stop().await;
    let _ = std::fs::remove_dir_all(&directory);
}
