use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use speech_crisp::server::transcript_text;
use speech_crisp::CrispServer;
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
    } else if headers
        .get("transfer-encoding")
        .is_some_and(|value| value.contains("chunked"))
    {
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
async fn crisp_server_transcribes_with_chunking_contract() {
    let (port, captured) = start_fake_server(r#"{"text":"mimo text"}"#).await;
    let server = CrispServer::attach_for_test(port, Some(30), Some(0));
    let token = CancellationToken::new();
    let text = server
        .transcribe(b"crisp-audio", &token, "zh")
        .await
        .expect("transcribe");
    assert_eq!(text, "mimo text");
    let requests = captured.lock().await.clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/v1/audio/transcriptions");
    let body = String::from_utf8_lossy(&requests[0].body).into_owned();
    assert!(body.contains("recording.wav"));
    assert!(body.contains("response_format"));
    assert!(body.contains("chunk_seconds"));
    assert!(body.contains("chunk_overlap"));
    assert!(body.contains("language"));
    assert!(body.contains("zh"));
    server.ping(&token).await.expect("ping");
}

#[test]
fn transcript_text_validates_shape() {
    assert!(transcript_text(&Value::String(String::from("x"))).is_err());
    assert!(transcript_text(&serde_json::json!({ "text": 3 })).is_err());
    assert_eq!(
        transcript_text(&serde_json::json!({ "text": "ok" })),
        Ok(String::from("ok"))
    );
    assert_eq!(transcript_text(&serde_json::json!({})), Ok(String::new()));
}

#[tokio::test]
async fn cancellation_token_short_circuits_transcription() {
    let token = CancellationToken::new();
    token.cancel();
    let server = CrispServer::attach_for_test(6899, Some(30), Some(0));
    let result = tokio::time::timeout(
        Duration::from_millis(200),
        server.transcribe(b"x", &token, "auto"),
    )
    .await;
    assert!(result.is_ok(), "cancelled request should return promptly");
    assert!(result.expect("timeout").is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn crisp_server_drains_stderr_concurrently_without_deadlock() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use speech_crisp::CrispServerOptions;

    let directory = std::env::temp_dir().join(format!(
        "dsh-crisp-stderr-flood-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&directory).expect("temp directory");
    let script = directory.join("fake-crisp-stderr-flood.py");
    let body = r#"#!/usr/bin/env python3
import http.server
import sys

port = int(sys.argv[1])
flood_line = ("crisp-stderr-flood-" + ("y" * 200) + "\n")
for _ in range(1500):
    sys.stderr.write(flood_line)
sys.stderr.write("crisp-server listening\n")
sys.stderr.flush()

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        pass
    def do_GET(self):
        payload = b'{"status":"ok"}'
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
        sys.stderr.write("crisp-request-done\n")
        sys.stderr.flush()
        payload = b'{"text":"crisp stderr flood ok"}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
"#;
    std::fs::write(&script, body).expect("write fake crisp server");
    let mut permissions = std::fs::metadata(&script)
        .expect("script metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&script, permissions).expect("chmod script");

    let seen_lines = Arc::new(AtomicUsize::new(0));
    let seen_clone = Arc::clone(&seen_lines);
    let options = CrispServerOptions {
        binary: script,
        threads: 1,
        environment: BTreeMap::new(),
        on_log: Some(Arc::new(move |_line| {
            seen_clone.fetch_add(1, Ordering::SeqCst);
        })),
        arguments: Arc::new(|port| vec![port.to_string()]),
        chunk_seconds: Some(30),
        chunk_overlap: Some(0),
        on_stopped: None,
    };
    let server = CrispServer::new(options);
    let token = CancellationToken::new();

    let port = tokio::time::timeout(Duration::from_secs(10), server.start(&token))
        .await
        .expect("start must not deadlock when stderr exceeds 64 KiB")
        .expect("start succeeds");
    assert!(port > 0);

    let text = tokio::time::timeout(
        Duration::from_secs(10),
        server.transcribe_with_timeout(b"wav-bytes", &token, "zh", 5_000),
    )
    .await
    .expect("transcribe must not deadlock on stderr flood")
    .expect("transcribe succeeds");
    assert_eq!(text, "crisp stderr flood ok");

    assert!(seen_lines.load(Ordering::SeqCst) > 0, "on_log must receive stderr lines");
    assert!(
        server.log_tail(4).contains("crisp-request-done"),
        "log_tail should include recent stderr output"
    );

    server.stop().await;
    let _ = std::fs::remove_dir_all(&directory);
}
