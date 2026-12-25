//! Append-only backend log file with a size cap.

use std::path::Path;

/// Read the tail of a backend log for startup errors.
pub async fn log_tail(path: &Path, bytes: usize) -> String {
    let Ok(text) = tokio::fs::read_to_string(path).await else {
        return String::new();
    };
    if text.len() <= bytes {
        return text;
    }
    let mut start = text.len() - bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

/// Append one diagnostic line; failures are ignored so diagnostics never take the engine down.
pub async fn append_backend_log(path: &Path, line: &str, max_bytes: u64) {
    let Some(parent) = path.parent() else {
        return;
    };
    if tokio::fs::create_dir_all(parent).await.is_err() {
        return;
    }
    if let Ok(metadata) = tokio::fs::metadata(path).await {
        if metadata.len() > max_bytes {
            let rotated = path.with_file_name(format!(
                "{}.1",
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| String::from("backend.log"))
            ));
            let _ = tokio::fs::rename(path, rotated).await;
        }
    }
    use tokio::io::AsyncWriteExt as _;
    if let Ok(mut file) = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await
    {
        let _ = file.write_all(line.as_bytes()).await;
        let _ = file.write_all(b"\n").await;
    }
}
