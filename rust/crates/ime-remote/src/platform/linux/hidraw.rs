//! Reading the remote's raw HID reports.

use std::sync::Arc;

#[cfg(unix)]
use async_trait::async_trait;

#[cfg(unix)]
use crate::link::end_signal::EndSignal;
use crate::platform::linux::devices::{device_at, discover, HID_ID};
use crate::platform::{KeyHandlers, KeyTransport, RemoteFrameSource};

type ReportSink = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// Bytes per consumer report, report id included.
pub const REPORT_BYTES: usize = 3;

/// How often the device is asked whether a report arrived.
#[cfg(unix)]
const POLL_MS: u64 = 16;

/// Largest chunk one poll takes.
#[cfg(unix)]
const READ_BYTES: usize = 64;

/// Split the bytes that arrived into whole reports.
pub fn take_reports(pending: &[u8], chunk: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let mut merged = Vec::with_capacity(pending.len() + chunk.len());
    merged.extend_from_slice(pending);
    merged.extend_from_slice(chunk);
    let whole = merged.len() / REPORT_BYTES;
    let mut reports = Vec::with_capacity(whole);
    for index in 0..whole {
        reports.push(merged[index * REPORT_BYTES..(index + 1) * REPORT_BYTES].to_vec());
    }
    (merged[whole * REPORT_BYTES..].to_vec(), reports)
}

#[cfg(unix)]
struct HidrawWatch {
    path: String,
    signal: EndSignal,
    task: std::sync::Mutex<Option<tokio::task::AbortHandle>>,
}

#[cfg(unix)]
#[async_trait]
impl KeyTransport for HidrawWatch {
    fn path(&self) -> &str {
        &self.path
    }

    async fn ended(&self) {
        self.signal.wait().await;
    }

    fn close(&self) {
        if let Ok(mut guard) = self.task.lock() {
            if let Some(task) = guard.take() {
                task.abort();
            }
        }
        self.signal.end();
    }
}

#[cfg(unix)]
fn watch_device(path: &str, on_report: ReportSink) -> Result<Arc<dyn KeyTransport>, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| format!("cannot open {path}: {error}"))?;
    let signal = EndSignal::new();
    let signal_for_task = signal.clone();
    let handle = tokio::spawn(async move {
        let mut file = file;
        let mut buffer = [0u8; READ_BYTES];
        let mut pending: Vec<u8> = Vec::new();
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(POLL_MS));
        loop {
            tick.tick().await;
            match file.read(&mut buffer) {
                Ok(0) => {
                    signal_for_task.end();
                    return;
                }
                Ok(count) => {
                    let (rest, reports) = take_reports(&pending, &buffer[..count]);
                    pending = rest;
                    for report in reports {
                        on_report(&report);
                    }
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.kind() == std::io::ErrorKind::Interrupted =>
                {
                    continue;
                }
                Err(_) => {
                    signal_for_task.end();
                    return;
                }
            }
        }
    });
    Ok(Arc::new(HidrawWatch {
        path: path.to_string(),
        signal,
        task: std::sync::Mutex::new(Some(handle.abort_handle())),
    }))
}

#[cfg(not(unix))]
fn watch_device(path: &str, _on_report: ReportSink) -> Result<Arc<dyn KeyTransport>, String> {
    Err(format!("hidraw {path} is only available on Unix"))
}

/// Open one remote's key device.
pub async fn open_reports(
    address: &str,
    handlers: KeyHandlers,
) -> Result<Arc<dyn KeyTransport>, String> {
    let Some(device) = device_at(address) else {
        let seen: Vec<String> = discover().into_iter().map(|item| item.address).collect();
        return Err(if seen.is_empty() {
            format!(
                "the remote {address} has no hidraw node: no device with HID_ID {HID_ID} is present"
            )
        } else {
            format!(
                "the remote {address} has no hidraw node; connected: {}",
                seen.join(", ")
            )
        });
    };
    let handlers_for_report = handlers.clone();
    let address_owned = address.to_string();
    let channel = device.path.clone();
    let on_report: ReportSink = Arc::new(move |data| {
        handlers_for_report.emit_report(
            data,
            Some(&RemoteFrameSource::with_channel(
                address_owned.clone(),
                channel.clone(),
            )),
        );
    });
    watch_device(&device.path, on_report)
}
