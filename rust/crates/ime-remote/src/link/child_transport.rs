//! A child process that speaks this plugin's line protocol.

use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use speech_platform::hidden_tokio_command;
use tokio::process::Child;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

use crate::link::end_signal::EndSignal;
use crate::link::line_protocol::{parse_helper_line, HelperMessage};

/// How long the polite stop request may take before the signal.
const STOP_TIMEOUT_MS: u64 = 250;

/// One message handler.
pub type MessageHandler = Arc<dyn Fn(HelperMessage) + Send + Sync>;

/// One end handler.
pub type EndHandler = Arc<dyn Fn() + Send + Sync>;

/// What the caller supplies.
#[derive(Clone)]
pub struct ChildTransportOptions {
    pub command: String,
    pub args: Vec<String>,
    pub label: String,
    pub ready_timeout_ms: u64,
    pub on_message: Option<MessageHandler>,
    pub on_end: Option<EndHandler>,
    pub quit_command: Option<String>,
}

enum CommandMessage {
    Send(String),
    Stop,
    Kill,
}

enum Event {
    Line(String),
    Stderr(String),
}

/// One running child.
#[derive(Clone)]
pub struct ChildTransport {
    sender: UnboundedSender<CommandMessage>,
    ended: EndSignal,
    finished: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
}

impl ChildTransport {
    /// Send one command line.
    pub fn send(&self, command: &str) -> bool {
        if self.stopped.load(Ordering::SeqCst) || self.finished.load(Ordering::SeqCst) {
            return false;
        }
        self.sender
            .send(CommandMessage::Send(command.to_string()))
            .is_ok()
    }

    /// Ask the child to finish, then force it if it does not. Safe to call twice.
    pub fn stop(&self) {
        let _ = self.sender.send(CommandMessage::Stop);
    }

    /// Resolve when the child is gone, for any reason.
    pub async fn ended(&self) {
        self.ended.wait().await;
    }
}

async fn read_stream<R>(reader: R, sender: UnboundedSender<Event>, is_stderr: bool)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let mut lines = BufReader::new(reader).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                let event = if is_stderr {
                    Event::Stderr(line)
                } else {
                    Event::Line(line)
                };
                if sender.send(event).is_err() {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
}

/// Start a helper and wait until it says it is ready.
pub async fn start_child_transport(
    options: ChildTransportOptions,
) -> Result<ChildTransport, String> {
    let mut builder = hidden_tokio_command(&options.command);
    builder
        .args(&options.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = builder
        .spawn()
        .map_err(|error| format!("{} could not start: {error}", options.label))?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let (ready_tx, ready_rx) = oneshot::channel::<Result<(), String>>();
    let ended = EndSignal::new();

    if let Some(stdout) = stdout {
        tokio::spawn(read_stream(stdout, event_tx.clone(), false));
    }
    if let Some(stderr) = stderr {
        tokio::spawn(read_stream(stderr, event_tx.clone(), true));
    }

    let transport = ChildTransport {
        sender: cmd_tx,
        ended: ended.clone(),
        finished: Arc::new(AtomicBool::new(false)),
        stopped: Arc::new(AtomicBool::new(false)),
    };

    tokio::spawn(supervise_child(Supervisor {
        child,
        stdin,
        cmd_rx,
        event_rx,
        ready_tx: Some(ready_tx),
        ended,
        label: options.label.clone(),
        on_message: options.on_message,
        on_end: options.on_end,
        quit_command: options.quit_command,
        finished: transport.finished.clone(),
        stopped: transport.stopped.clone(),
    }));

    let timeout = Duration::from_millis(options.ready_timeout_ms);
    match tokio::time::timeout(timeout, ready_rx).await {
        Ok(Ok(Ok(()))) => Ok(transport),
        Ok(Ok(Err(reason))) => {
            let _ = transport.sender.send(CommandMessage::Kill);
            Err(reason)
        }
        Ok(Err(_)) => {
            let _ = transport.sender.send(CommandMessage::Kill);
            Err(format!("{} exited before becoming ready", options.label))
        }
        Err(_) => {
            let _ = transport.sender.send(CommandMessage::Kill);
            Err(format!(
                "{} did not become ready within {}ms",
                options.label, options.ready_timeout_ms
            ))
        }
    }
}

struct Supervisor {
    child: Child,
    stdin: Option<tokio::process::ChildStdin>,
    cmd_rx: UnboundedReceiver<CommandMessage>,
    event_rx: UnboundedReceiver<Event>,
    ready_tx: Option<oneshot::Sender<Result<(), String>>>,
    ended: EndSignal,
    label: String,
    on_message: Option<MessageHandler>,
    on_end: Option<EndHandler>,
    quit_command: Option<String>,
    finished: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
}

impl Supervisor {
    fn settle_ready(&mut self, result: Result<(), String>) {
        if let Some(sender) = self.ready_tx.take() {
            let _ = sender.send(result);
        }
    }

    fn finish(&mut self) -> bool {
        self.finished.store(true, Ordering::SeqCst);
        self.ended.end();
        if let Some(on_end) = &self.on_end {
            on_end();
        }
        false
    }

    fn handle_message(&mut self, message: HelperMessage) {
        if message.event == "ready" {
            if self.ready_tx.is_some() {
                self.settle_ready(Ok(()));
                return;
            }
            if let Some(on_message) = &self.on_message {
                on_message(message);
            }
            return;
        }
        if message.event == "error" {
            if self.ready_tx.is_some() {
                let reason = message
                    .reason
                    .clone()
                    .unwrap_or_else(|| format!("{} failed", self.label));
                self.settle_ready(Err(reason));
                return;
            }
            if let Some(on_message) = &self.on_message {
                on_message(message);
            }
            return;
        }
        if let Some(on_message) = &self.on_message {
            on_message(message);
        }
    }
}

async fn supervise_child(mut state: Supervisor) {
    let mut last_stderr = String::new();
    let mut quit_deadline: Option<tokio::time::Instant> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            command = state.cmd_rx.recv() => {
                match command {
                    Some(CommandMessage::Send(line)) => {
                        if let Some(stdin) = state.stdin.as_mut() {
                            if stdin.write_all(line.as_bytes()).await.is_err()
                                || stdin.write_all(b"\n").await.is_err()
                                || stdin.flush().await.is_err()
                            {
                                let _ = state.child.start_kill();
                            }
                        }
                    }
                    Some(CommandMessage::Stop) => {
                        state.stopped.store(true, Ordering::SeqCst);
                        if quit_deadline.is_none() {
                            if let Some(quit) = state.quit_command.clone() {
                                if let Some(stdin) = state.stdin.as_mut() {
                                    let _ = stdin.write_all(quit.as_bytes()).await;
                                    let _ = stdin.write_all(b"\n").await;
                                    let _ = stdin.flush().await;
                                }
                            }
                            quit_deadline = Some(
                                tokio::time::Instant::now() + Duration::from_millis(STOP_TIMEOUT_MS),
                            );
                        }
                    }
                    Some(CommandMessage::Kill) | None => {
                        let _ = state.child.start_kill();
                        state.stopped.store(true, Ordering::SeqCst);
                    }
                }
            }
            event = state.event_rx.recv() => {
                match event {
                    Some(Event::Line(line)) => {
                        if let Some(message) = parse_helper_line(&line) {
                            let is_error = message.event == "error";
                            if message.event == "error" && state.ready_tx.is_some() {
                                let reason = message
                                    .reason
                                    .clone()
                                    .unwrap_or_else(|| format!("{} failed", state.label));
                                state.settle_ready(Err(reason));
                                let _ = state.child.start_kill();
                                continue;
                            }
                            if message.event == "ended" && state.ready_tx.is_some() {
                                let reason = message
                                    .reason
                                    .clone()
                                    .unwrap_or_else(|| format!("{} stopped", state.label));
                                state.settle_ready(Err(reason));
                                let _ = state.child.start_kill();
                                continue;
                            }
                            state.handle_message(message);
                            if is_error && state.ready_tx.is_none() {
                                let _ = state.child.start_kill();
                                state.finish();
                                return;
                            }
                        }
                    }
                    Some(Event::Stderr(line)) => {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            last_stderr = trimmed.to_string();
                        }
                    }
                    None => {}
                }
            }
            _ = tick.tick() => {
                if let Some(deadline) = quit_deadline {
                    if tokio::time::Instant::now() >= deadline {
                        let _ = state.child.start_kill();
                        quit_deadline = None;
                    }
                }
                if let Ok(Some(status)) = state.child.try_wait() {
                    if state.ready_tx.is_some() {
                        let detail = if last_stderr.is_empty() {
                            format!("{} exited ({status})", state.label)
                        } else {
                            last_stderr.clone()
                        };
                        state.settle_ready(Err(detail));
                    }
                    state.finish();
                    return;
                }
            }
        }
    }
}
