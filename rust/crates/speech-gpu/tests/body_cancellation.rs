use std::sync::Arc;
use std::time::{Duration, Instant};

use speech_gpu::{GpuInferenceProtocol, LlamaServer};
use speech_protocol::CancellationToken;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn read_http_request(stream: &mut TcpStream) -> bool {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
            break position + 4;
        }
        let count = match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return false,
            Ok(count) => count,
        };
        buffer.extend_from_slice(&chunk[..count]);
        if buffer.len() > 1024 * 1024 {
            return false;
        }
    };
    let header_text = String::from_utf8_lossy(&buffer[..header_end - 4]).into_owned();
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in header_text.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if name == "content-length" {
                content_length = value.parse::<usize>().ok();
            } else if name == "transfer-encoding" && value.contains("chunked") {
                chunked = true;
            }
        }
    }
    let mut body = buffer[header_end..].to_vec();
    if let Some(length) = content_length {
        while body.len() < length {
            let count = match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            body.extend_from_slice(&chunk[..count]);
        }
        body.truncate(length);
    } else if chunked {
        loop {
            if body.windows(5).any(|window| window == b"0\r\n\r\n") {
                break;
            }
            let count = match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            body.extend_from_slice(&chunk[..count]);
        }
    }
    true
}

async fn stall_after_headers(listener: TcpListener, ready: oneshot::Sender<()>) {
    let Ok((mut stream, _)) = listener.accept().await else {
        return;
    };
    if !read_http_request(&mut stream).await {
        return;
    }
    let headers = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 64\r\nConnection: close\r\n\r\n";
    let _ = stream.write_all(headers).await;
    let _ = stream.flush().await;
    let _ = ready.send(());
    let _ = tokio::time::sleep(Duration::from_secs(5)).await;
    let _ = stream.shutdown().await;
}

#[tokio::test]
async fn stalled_response_body_is_cancelled() {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind fake server");
    let port = listener.local_addr().expect("fake server addr").port();
    let (ready_tx, ready_rx) = oneshot::channel::<()>();
    let server_task = tokio::spawn(stall_after_headers(listener, ready_tx));
    let server = Arc::new(LlamaServer::attach_for_test(
        port,
        GpuInferenceProtocol::OpenaiTranscription,
        None,
        Vec::new(),
    ));
    let token = CancellationToken::new();
    let worker_token = token.clone();
    let worker_server = Arc::clone(&server);
    let task = tokio::spawn(async move {
        worker_server
            .transcribe(b"gpu-audio", &worker_token, 128, &[], Some("zh"))
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), ready_rx)
        .await
        .expect("request must reach the fake server")
        .expect("ready signal");
    let cancelled_at = Instant::now();
    token.cancel();
    let result = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("cancellation must return within 1s")
        .expect("join");
    assert!(result.is_err(), "a stalled response body must not succeed");
    let message = result.expect_err("error");
    assert!(
        message.to_lowercase().contains("cancel"),
        "expected a cancelled error, got: {message}"
    );
    assert!(cancelled_at.elapsed() <= Duration::from_secs(1));
    server_task.abort();
    drop(server);
}
