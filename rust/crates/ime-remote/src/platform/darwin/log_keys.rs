//! Streaming the short key reports out of the unified log.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;

use crate::actions::Environment;
use crate::link::end_signal::EndSignal;
use crate::link::line_protocol::LineSplitter;
use crate::platform::darwin::log_recovery::{is_remote_key_report, parse_log_line, LogAttributor};
use crate::platform::KeyTransport;

const PREDICATE: &str = "subsystem == \"com.apple.bluetooth\"";

fn invocation(environment: &Environment, args: &[String]) -> (String, Vec<String>) {
    let log_command = environment
        .get("G9N9N_LOG_COMMAND")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .unwrap_or("log")
        .to_string();
    match environment
        .get("G9N9N_LOG_PREFIX")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        Some(prefix) => {
            let mut argv = vec![log_command];
            argv.extend(args.iter().cloned());
            (prefix.to_string(), argv)
        }
        None => (log_command, args.to_vec()),
    }
}

/// Callback receiving one recovered report.
pub type ReportSink = Arc<dyn Fn(&[u8]) + Send + Sync>;

struct LogKeyTransport {
    command: mpsc::UnboundedSender<()>,
    signal: EndSignal,
    path: String,
}

#[async_trait]
impl KeyTransport for LogKeyTransport {
    fn path(&self) -> &str {
        &self.path
    }

    async fn ended(&self) {
        self.signal.wait().await;
    }

    fn close(&self) {
        let _ = self.command.send(());
        self.signal.end();
    }
}

async fn read_chunks<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    mut stdout: R,
    sender: mpsc::UnboundedSender<Vec<u8>>,
) {
    let mut buffer = vec![0u8; 8192];
    loop {
        match stdout.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                if sender.send(buffer[..count].to_vec()).is_err() {
                    break;
                }
            }
        }
    }
}

/// Open the log-recovery key stream.
pub async fn open_log_keys(
    address: &str,
    peripheral_id: &str,
    on_report: ReportSink,
    environment: &Environment,
) -> Result<Arc<dyn KeyTransport>, String> {
    let wanted_peripheral = peripheral_id.trim().to_uppercase();
    if wanted_peripheral.is_empty() {
        return Err(format!(
            "cannot read keys from the log for {address}: no CoreBluetooth peripheral identity"
        ));
    }
    let args = vec![
        "stream".to_string(),
        "--style".to_string(),
        "ndjson".to_string(),
        "--level".to_string(),
        "debug".to_string(),
        "--predicate".to_string(),
        PREDICATE.to_string(),
    ];
    let (command, argv) = invocation(environment, &args);
    let mut child = speech_platform::hidden_tokio_command(command)
        .args(&argv)
        .envs(environment.iter())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("cannot start the log stream: {error}"))?;
    let stdout = child.stdout.take();
    let signal = EndSignal::new();
    let (command_tx, mut command_rx) = mpsc::unbounded_channel::<()>();
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    if let Some(stdout) = stdout {
        tokio::spawn(read_chunks(stdout, event_tx));
    }
    let signal_for_task = signal.clone();
    tokio::spawn(async move {
        let mut splitter = LineSplitter::new();
        let mut attributor = LogAttributor::new();
        let mut overflow_reported = false;
        loop {
            tokio::select! {
                _ = command_rx.recv() => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    signal_for_task.end();
                    return;
                }
                chunk = event_rx.recv() => {
                    let Some(bytes) = chunk else {
                        let _ = child.wait().await;
                        signal_for_task.end();
                        return;
                    };
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    let lines = splitter.push(&text);
                    if splitter.overflow() && !overflow_reported {
                        overflow_reported = true;
                    }
                    for line in lines {
                        if line.trim().is_empty() {
                            continue;
                        }
                        let Some(parsed) = parse_log_line(&line) else {
                            continue;
                        };
                        let Some(attributed) = attributor.accept(parsed) else {
                            continue;
                        };
                        if attributed.peripheral.to_uppercase() != wanted_peripheral {
                            continue;
                        }
                        if !is_remote_key_report(attributed.report_id, &attributed.bytes) {
                            continue;
                        }
                        let mut raw = Vec::with_capacity(attributed.bytes.len() + 1);
                        raw.push(attributed.report_id as u8);
                        raw.extend_from_slice(&attributed.bytes);
                        on_report(&raw);
                    }
                }
            }
        }
    });
    Ok(Arc::new(LogKeyTransport {
        command: command_tx,
        signal,
        path: format!("log:{address}"),
    }))
}
