//! Archive download with digest verification, Range segmentation and cancellation.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use reqwest::redirect::Policy;
use reqwest::{Client, Response};
use sha2::{Digest, Sha256};
use speech_protocol::{AssetRecord, CancellationToken};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::task::JoinSet;

/// Redirect hops followed before giving up.
const MAX_REDIRECTS: usize = 5;

/// Smallest archive worth splitting; below this the extra requests cost more than they save.
pub const MIN_SEGMENTED_BYTES: u64 = 64 * 1024 * 1024;

/// Never open more connections than this, whatever the configuration asks for.
pub const MAX_SEGMENTS: u32 = 16;

/// What a caller learns while bytes arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    pub completed_bytes: u64,
    /// Present only when the server sent a content length (or the manifest knows it).
    pub total_bytes: Option<u64>,
}

/// Callback receiving throttled download progress.
pub type ProgressCallback = Arc<dyn Fn(DownloadProgress) + Send + Sync>;

/// Options for one download.
#[derive(Clone)]
pub struct DownloadOptions {
    /// Cancels the transfer.
    pub cancellation: CancellationToken,
    /// Parallel range requests for a large archive; 1 downloads in a single stream.
    pub segments: Option<u32>,
    /// Minimum interval between progress callbacks in milliseconds.
    pub progress_interval_ms: Option<u64>,
    /// Progress callback, already throttled by the caller.
    pub on_progress: Option<ProgressCallback>,
}

impl DownloadOptions {
    /// Options with a cancellation token and defaults for everything else.
    #[must_use]
    pub fn new(cancellation: CancellationToken) -> Self {
        Self {
            cancellation,
            segments: None,
            progress_interval_ms: None,
            on_progress: None,
        }
    }
}

/// Errors raised by downloads.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("speech-multi download wait cancelled")]
    Cancelled,
    #[error("speech-multi refuses a non-HTTPS download: {0}")]
    NonHttps(String),
    #[error("speech-multi download URL is invalid: {0}")]
    InvalidUrl(String),
    #[error("speech-multi download failed with HTTP {status} from {url}")]
    Http { status: u16, url: String },
    #[error("speech-multi download from {url} redirected without a location")]
    RedirectWithoutLocation { url: String },
    #[error("speech-multi download from {url} exceeded {max} redirects")]
    TooManyRedirects { url: String, max: u32 },
    #[error("speech-multi download size {actual} does not match the published {expected}")]
    SizeMismatch { actual: u64, expected: u64 },
    #[error("speech-multi download exceeded the published size")]
    ExceededSize,
    #[error("speech-multi download stopped at {actual} of {expected} bytes")]
    Incomplete { actual: u64, expected: u64 },
    #[error("speech-multi download does not match the published digest")]
    DigestMismatch,
    #[error("speech-multi download response range {actual} does not match requested {expected}")]
    RangeMismatch { actual: String, expected: String },
    #[error("speech-multi download assembled {actual} of {expected} bytes")]
    AssembledSize { actual: u64, expected: u64 },
    #[error("speech-multi download task failed: {0}")]
    Task(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Request(#[from] reqwest::Error),
}

impl DownloadError {
    fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

struct ProgressReporter {
    callback: Option<ProgressCallback>,
    interval: Duration,
    last: Mutex<Option<Instant>>,
}

impl ProgressReporter {
    fn new(callback: Option<ProgressCallback>, interval_ms: u64) -> Self {
        Self {
            callback,
            interval: Duration::from_millis(interval_ms),
            last: Mutex::new(None),
        }
    }

    fn report(&self, completed_bytes: u64, total_bytes: Option<u64>, force: bool) {
        let Some(callback) = &self.callback else {
            return;
        };
        if !force {
            let mut last = self
                .last
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let now = Instant::now();
            let due = match *last {
                None => true,
                Some(previous) => now.duration_since(previous) >= self.interval,
            };
            if !due {
                return;
            }
            *last = Some(now);
        }
        callback(DownloadProgress {
            completed_bytes,
            total_bytes,
        });
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(char::from(HEX[usize::from(byte >> 4)]));
        text.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    text
}

/// Verify a file's length and SHA-256 against the manifest.
pub async fn verify_file(path: &Path, record: &AssetRecord) -> bool {
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return false;
    };
    let Ok(metadata) = file.metadata().await else {
        return false;
    };
    if metadata.len() != record.bytes {
        return false;
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        match file.read(&mut buffer).await {
            Ok(0) => break,
            Ok(bytes) => {
                hash.update(&buffer[..bytes]);
            }
            Err(_) => return false,
        }
    }
    hex_digest(&hash.finalize()) == record.sha256
}

fn build_client() -> Result<Client, DownloadError> {
    let client = Client::builder()
        .redirect(Policy::none())
        .user_agent(format!("dsh-speech-multi/{}", env!("CARGO_PKG_VERSION")))
        .build()?;
    Ok(client)
}

async fn open_stream(
    client: &Client,
    initial_url: &str,
    range: Option<(u64, u64)>,
    cancellation: &CancellationToken,
    expected: &[u16],
    require_https: bool,
) -> Result<Response, DownloadError> {
    let mut url = initial_url.to_string();
    let mut hops = 0usize;
    loop {
        if cancellation.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        if require_https && !url.starts_with("https://") {
            return Err(DownloadError::NonHttps(url));
        }
        let mut request = client.get(url.clone());
        if let Some((start, end)) = range {
            request = request.header(RANGE, format!("bytes={start}-{end}"));
        }
        let response = tokio::select! {
            () = cancellation.cancelled() => return Err(DownloadError::Cancelled),
            result = request.send() => result?,
        };
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            drop(response);
            let Some(location) = location else {
                return Err(DownloadError::RedirectWithoutLocation { url });
            };
            if hops >= MAX_REDIRECTS {
                return Err(DownloadError::TooManyRedirects {
                    url,
                    max: u32::try_from(MAX_REDIRECTS).unwrap_or(u32::MAX),
                });
            }
            let base =
                reqwest::Url::parse(&url).map_err(|_| DownloadError::InvalidUrl(url.clone()))?;
            let joined = base
                .join(&location)
                .map_err(|_| DownloadError::InvalidUrl(location))?;
            hops += 1;
            url = joined.to_string();
            continue;
        }
        if !expected.contains(&status) {
            return Err(DownloadError::Http { status, url });
        }
        return Ok(response);
    }
}

async fn download_single_with(
    url: &str,
    destination: &Path,
    record: &AssetRecord,
    options: &DownloadOptions,
    require_https: bool,
) -> Result<(), DownloadError> {
    let client = build_client()?;
    let mut response = open_stream(
        &client,
        url,
        None,
        &options.cancellation,
        &[200],
        require_https,
    )
    .await?;
    let declared = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<u64>().ok())
        .filter(|value| *value > 0);
    if let Some(total) = declared {
        if total != record.bytes {
            return Err(DownloadError::SizeMismatch {
                actual: total,
                expected: record.bytes,
            });
        }
    }
    let reporter = ProgressReporter::new(
        options.on_progress.clone(),
        options.progress_interval_ms.unwrap_or(100),
    );
    let mut file = tokio::fs::File::create(destination).await?;
    let mut hash = Sha256::new();
    let mut completed = 0u64;
    let result: Result<(), DownloadError> = async {
        loop {
            let chunk = tokio::select! {
                () = options.cancellation.cancelled() => return Err(DownloadError::Cancelled),
                chunk = response.chunk() => chunk?,
            };
            let Some(chunk) = chunk else {
                break;
            };
            completed += chunk.len() as u64;
            if completed > record.bytes {
                return Err(DownloadError::ExceededSize);
            }
            hash.update(&chunk);
            file.write_all(&chunk).await?;
            reporter.report(completed, declared, false);
        }
        if completed != record.bytes {
            return Err(DownloadError::Incomplete {
                actual: completed,
                expected: record.bytes,
            });
        }
        if hex_digest(&hash.finalize()) != record.sha256 {
            return Err(DownloadError::DigestMismatch);
        }
        file.flush().await?;
        reporter.report(completed, declared, true);
        Ok(())
    }
    .await;
    if result.is_err() {
        drop(file);
        let _ = tokio::fs::remove_file(destination).await;
    }
    result
}

struct Segment {
    start: u64,
    end: u64,
    path: PathBuf,
}

fn segment_ranges(destination: &Path, bytes: u64, segments: u32) -> Vec<Segment> {
    let segments = segments.max(1);
    if bytes == 0 {
        return Vec::new();
    }
    let slice = bytes.div_ceil(u64::from(segments));
    let mut ranges = Vec::new();
    for index in 0..segments {
        let start = u64::from(index) * slice;
        if start >= bytes {
            break;
        }
        let end = (start + slice).min(bytes) - 1;
        let mut name = destination.as_os_str().to_os_string();
        name.push(format!(".seg{index}"));
        ranges.push(Segment {
            start,
            end,
            path: PathBuf::from(name),
        });
    }
    ranges
}

struct RangeJob<'context> {
    client: &'context Client,
    url: &'context str,
    start: u64,
    end: u64,
    path: &'context Path,
    cancellation: &'context CancellationToken,
    require_https: bool,
    reporter: &'context ProgressReporter,
    done: &'context Arc<Vec<AtomicU64>>,
    index: usize,
    total_bytes: u64,
}

async fn download_range(job: RangeJob<'_>) -> Result<(), DownloadError> {
    let RangeJob {
        client,
        url,
        start,
        end,
        path,
        cancellation,
        require_https,
        reporter,
        done,
        index,
        total_bytes,
    } = job;
    let expected = end - start + 1;
    let mut response = open_stream(
        client,
        url,
        Some((start, end)),
        cancellation,
        &[206],
        require_https,
    )
    .await?;
    if let Some(length) = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<u64>().ok())
    {
        if length != expected {
            return Err(DownloadError::SizeMismatch {
                actual: length,
                expected,
            });
        }
    }
    let expected_range = format!("bytes {start}-{end}/");
    if let Some(content_range) = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
    {
        if !content_range.starts_with(&expected_range) {
            return Err(DownloadError::RangeMismatch {
                actual: content_range.to_string(),
                expected: format!("{expected_range}*"),
            });
        }
    }
    let mut file = tokio::fs::File::create(path).await?;
    let mut written = 0u64;
    loop {
        let chunk = tokio::select! {
            () = cancellation.cancelled() => return Err(DownloadError::Cancelled),
            chunk = response.chunk() => chunk?,
        };
        let Some(chunk) = chunk else {
            break;
        };
        written += chunk.len() as u64;
        if written > expected {
            return Err(DownloadError::ExceededSize);
        }
        file.write_all(&chunk).await?;
        if let Some(slot) = done.get(index) {
            slot.fetch_add(chunk.len() as u64, Ordering::Relaxed);
        }
        let completed: u64 = done.iter().map(|slot| slot.load(Ordering::Relaxed)).sum();
        reporter.report(completed, Some(total_bytes), false);
    }
    file.flush().await?;
    if written != expected {
        return Err(DownloadError::Incomplete {
            actual: written,
            expected,
        });
    }
    Ok(())
}

pub(crate) async fn download_segments_with(
    url: &str,
    destination: &Path,
    record: &AssetRecord,
    options: &DownloadOptions,
    segments: u32,
    require_https: bool,
) -> Result<(), DownloadError> {
    let segments = segments.clamp(1, MAX_SEGMENTS);
    let ranges = segment_ranges(destination, record.bytes, segments);
    let reporter = Arc::new(ProgressReporter::new(
        options.on_progress.clone(),
        options.progress_interval_ms.unwrap_or(100),
    ));
    let done: Arc<Vec<AtomicU64>> = Arc::new(ranges.iter().map(|_| AtomicU64::new(0)).collect());
    let result: Result<(), DownloadError> = async {
        let client = build_client()?;
        let mut set = JoinSet::new();
        for (index, segment) in ranges.iter().enumerate() {
            let client = client.clone();
            let url = url.to_string();
            let cancellation = options.cancellation.clone();
            let reporter = Arc::clone(&reporter);
            let done = Arc::clone(&done);
            let path = segment.path.clone();
            let start = segment.start;
            let end = segment.end;
            let total_bytes = record.bytes;
            set.spawn(async move {
                download_range(RangeJob {
                    client: &client,
                    url: &url,
                    start,
                    end,
                    path: &path,
                    cancellation: &cancellation,
                    require_https,
                    reporter: &reporter,
                    done: &done,
                    index,
                    total_bytes,
                })
                .await
            });
        }
        let mut first_error: Option<DownloadError> = None;
        while let Some(outcome) = set.join_next().await {
            match outcome {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                        set.abort_all();
                    }
                }
                Err(join_error) => {
                    if first_error.is_none() {
                        first_error = Some(DownloadError::Task(join_error.to_string()));
                        set.abort_all();
                    }
                }
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        if options.cancellation.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let _ = tokio::fs::remove_file(destination).await;
        {
            let mut output = tokio::fs::File::create(destination).await?;
            for segment in &ranges {
                let mut input = tokio::fs::File::open(&segment.path).await?;
                tokio::io::copy(&mut input, &mut output).await?;
            }
            output.flush().await?;
        }
        let joined = tokio::fs::metadata(destination).await?.len();
        if joined != record.bytes {
            return Err(DownloadError::AssembledSize {
                actual: joined,
                expected: record.bytes,
            });
        }
        if !verify_file(destination, record).await {
            return Err(DownloadError::DigestMismatch);
        }
        reporter.report(record.bytes, Some(record.bytes), true);
        Ok(())
    }
    .await;
    for segment in &ranges {
        let _ = tokio::fs::remove_file(&segment.path).await;
    }
    if result.is_err() {
        let _ = tokio::fs::remove_file(destination).await;
    }
    result
}

/// Download one archive over several range requests and join the pieces.
pub async fn download_segments(
    url: &str,
    destination: &Path,
    record: &AssetRecord,
    options: &DownloadOptions,
    segments: u32,
) -> Result<(), DownloadError> {
    download_segments_with(url, destination, record, options, segments, true).await
}

pub(crate) async fn download_archive_with(
    url: &str,
    destination: &Path,
    record: &AssetRecord,
    options: &DownloadOptions,
    min_segmented_bytes: u64,
    require_https: bool,
) -> Result<(), DownloadError> {
    let requested = options.segments.unwrap_or(1).min(MAX_SEGMENTS);
    if requested > 1 && record.bytes >= min_segmented_bytes {
        match download_segments_with(url, destination, record, options, requested, require_https)
            .await
        {
            Ok(()) => return Ok(()),
            Err(error) if error.is_cancelled() => return Err(error),
            Err(_) => {}
        }
    }
    download_single_with(url, destination, record, options, require_https).await
}

/// Download one archive, using parallel ranges for large archives.
pub async fn download_archive(
    url: &str,
    destination: &Path,
    record: &AssetRecord,
    options: &DownloadOptions,
) -> Result<(), DownloadError> {
    download_archive_with(url, destination, record, options, MIN_SEGMENTED_BYTES, true).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tokio::net::TcpListener;

    struct TestServer {
        base_url: String,
        requests: Arc<AtomicUsize>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    fn parse_range(request: &str) -> Option<(u64, u64)> {
        let line = request
            .lines()
            .find(|line| line.to_ascii_lowercase().starts_with("range:"))?;
        let (_, value) = line.split_once(':')?;
        let value = value.trim();
        let bytes = value.strip_prefix("bytes=")?;
        let (start, end) = bytes.split_once('-')?;
        Some((start.parse().ok()?, end.parse().ok()?))
    }

    async fn spawn_server(
        body: Vec<u8>,
        honor_range: bool,
    ) -> Result<TestServer, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let body = Arc::new(body);
        let requests = Arc::new(AtomicUsize::new(0));
        let requests_for_task = Arc::clone(&requests);
        let honor = Arc::new(std::sync::atomic::AtomicBool::new(honor_range));
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = Arc::clone(&body);
                let honor = Arc::clone(&honor);
                let requests = Arc::clone(&requests_for_task);
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 1024];
                    loop {
                        let Ok(read) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                    requests.fetch_add(1, Ordering::Relaxed);
                    let request = String::from_utf8_lossy(&buffer);
                    let range = parse_range(&request);
                    let (status, headers, payload): (u16, String, Vec<u8>) = if honor
                        .load(Ordering::Relaxed)
                    {
                        if let Some((start, end)) = range {
                            let start = usize::try_from(start).unwrap_or(0);
                            let end = usize::try_from(end).unwrap_or(usize::MAX);
                            let clipped_end = end.min(body.len().saturating_sub(1));
                            if start <= clipped_end {
                                let payload = body[start..=clipped_end].to_vec();
                                (
                                        206,
                                        format!(
                                            "Content-Range: bytes {start}-{clipped_end}/{}\r\nAccept-Ranges: bytes\r\n",
                                            body.len()
                                        ),
                                        payload,
                                    )
                            } else {
                                (416, String::new(), Vec::new())
                            }
                        } else {
                            (200, String::new(), body.as_ref().clone())
                        }
                    } else {
                        (200, String::new(), body.as_ref().clone())
                    };
                    let head = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
                        payload.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&payload).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Ok(TestServer {
            base_url: format!("http://{addr}/archive.bin"),
            requests,
            handle,
        })
    }

    fn pattern_body(length: usize) -> Vec<u8> {
        (0..length).map(|index| (index % 251) as u8).collect()
    }

    fn record_for(body: &[u8]) -> Result<AssetRecord, Box<dyn std::error::Error>> {
        let mut hash = Sha256::new();
        hash.update(body);
        Ok(AssetRecord {
            sha256: hex_digest(&hash.finalize()),
            bytes: body.len() as u64,
            release: None,
            parts: None,
        })
    }

    #[tokio::test]
    async fn verify_file_checks_length_and_digest() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!(
            "dsh-speech-download-verify-{}-{}",
            std::process::id(),
            speech_protocol::state_file::random_hex(4)?
        ));
        std::fs::create_dir_all(&dir)?;
        let file = dir.join("archive.bin");
        let body = pattern_body(1024);
        std::fs::write(&file, &body)?;
        let record = record_for(&body)?;
        assert!(verify_file(&file, &record).await);
        let mut wrong_digest = record.clone();
        wrong_digest.sha256 = "0".repeat(64);
        assert!(!verify_file(&file, &wrong_digest).await);
        std::fs::write(&file, &body[..100])?;
        assert!(!verify_file(&file, &record).await);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn download_archive_uses_parallel_ranges_and_verifies(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let body = pattern_body(256 * 1024 + 17);
        let record = record_for(&body)?;
        let server = spawn_server(body.clone(), true).await?;
        let dir = std::env::temp_dir().join(format!(
            "dsh-speech-download-seg-{}-{}",
            std::process::id(),
            speech_protocol::state_file::random_hex(4)?
        ));
        std::fs::create_dir_all(&dir)?;
        let destination = dir.join("archive.bin");
        let progress = Arc::new(Mutex::new(Vec::new()));
        let progress_for_callback = Arc::clone(&progress);
        let options = DownloadOptions {
            cancellation: CancellationToken::new(),
            segments: Some(4),
            progress_interval_ms: Some(0),
            on_progress: Some(Arc::new(move |item: DownloadProgress| {
                if let Ok(mut entries) = progress_for_callback.lock() {
                    entries.push(item);
                }
            })),
        };
        download_archive_with(&server.base_url, &destination, &record, &options, 0, false).await?;
        assert_eq!(std::fs::read(&destination)?, body);
        assert_eq!(server.requests.load(Ordering::Relaxed), 4);
        let entries = progress.lock().map_err(|_| "progress lock poisoned")?;
        let Some(last) = entries.last() else {
            return Err("expected progress callbacks".into());
        };
        assert_eq!(last.completed_bytes, record.bytes);
        assert_eq!(last.total_bytes, Some(record.bytes));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn download_archive_falls_back_when_server_ignores_ranges(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let body = pattern_body(64 * 1024);
        let record = record_for(&body)?;
        let server = spawn_server(body.clone(), false).await?;
        let dir = std::env::temp_dir().join(format!(
            "dsh-speech-download-fallback-{}-{}",
            std::process::id(),
            speech_protocol::state_file::random_hex(4)?
        ));
        std::fs::create_dir_all(&dir)?;
        let destination = dir.join("archive.bin");
        let options = DownloadOptions {
            cancellation: CancellationToken::new(),
            segments: Some(4),
            progress_interval_ms: Some(0),
            on_progress: None,
        };
        download_archive_with(&server.base_url, &destination, &record, &options, 0, false).await?;
        assert_eq!(std::fs::read(&destination)?, body);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn download_rejects_digest_mismatch_and_removes_partial_file(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let body = pattern_body(4096);
        let mut record = record_for(&body)?;
        record.sha256 = "f".repeat(64);
        let server = spawn_server(body, true).await?;
        let dir = std::env::temp_dir().join(format!(
            "dsh-speech-download-digest-{}-{}",
            std::process::id(),
            speech_protocol::state_file::random_hex(4)?
        ));
        std::fs::create_dir_all(&dir)?;
        let destination = dir.join("archive.bin");
        let options = DownloadOptions::new(CancellationToken::new());
        let error = download_archive_with(
            &server.base_url,
            &destination,
            &record,
            &options,
            u64::MAX,
            false,
        )
        .await;
        assert!(matches!(error, Err(DownloadError::DigestMismatch)));
        assert!(!destination.exists());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn download_honours_pre_cancelled_token_and_refuses_plain_http(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let body = pattern_body(2048);
        let record = record_for(&body)?;
        let dir = std::env::temp_dir().join(format!(
            "dsh-speech-download-cancel-{}-{}",
            std::process::id(),
            speech_protocol::state_file::random_hex(4)?
        ));
        std::fs::create_dir_all(&dir)?;
        let destination = dir.join("archive.bin");
        let token = CancellationToken::new();
        token.cancel();
        let cancelled = DownloadOptions::new(token);
        let error = download_archive(
            "http://example.invalid/archive.bin",
            &destination,
            &record,
            &cancelled,
        )
        .await;
        assert!(matches!(error, Err(DownloadError::Cancelled)));
        assert!(!destination.exists());
        let plain = DownloadOptions::new(CancellationToken::new());
        let error = download_archive(
            "http://example.invalid/archive.bin",
            &destination,
            &record,
            &plain,
        )
        .await;
        assert!(matches!(error, Err(DownloadError::NonHttps(_))));
        assert!(!destination.exists());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
