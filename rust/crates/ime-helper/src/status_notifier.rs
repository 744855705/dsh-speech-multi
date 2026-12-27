//! Desktop notification for the IME's transient status.
//!
//! The fcitx5 inline preedit is not visible in every application, so recording/transcribing
//! state is mirrored through the desktop notification service. The notification is owned by
//! one helper process and replaced/closed as the session moves between states.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use speech_platform::hidden_tokio_command;
use tokio::sync::{mpsc, oneshot};

use crate::session::{ImeSessionEvent, TriggerSourceKind};
use crate::settings::Environment;
use speech_protocol::PlatformId;

/// Presentation of one transient IME status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusPresentation {
    pub body: String,
    pub urgency: &'static str,
    pub timeout: u64,
}

enum NotifierCommand {
    Show {
        presentation: StatusPresentation,
        done: Option<oneshot::Sender<()>>,
    },
    Close {
        done: Option<oneshot::Sender<()>>,
    },
}

/// Mirror IME state changes to a transient desktop notification.
pub struct ImeStatusNotifier {
    enabled: bool,
    sender: Mutex<Option<mpsc::UnboundedSender<NotifierCommand>>>,
    error_visible_until: Mutex<Option<Instant>>,
    worker: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl ImeStatusNotifier {
    /// Create a notifier for the current host.
    #[must_use]
    pub fn new(environment: &Environment) -> Self {
        Self::with_commands(
            environment,
            speech_platform::current_platform_id(),
            "notify-send",
            "busctl",
        )
    }

    /// Create a notifier with explicit platform and command overrides.
    #[must_use]
    pub fn with_commands(
        environment: &Environment,
        platform: PlatformId,
        notify_send: &str,
        close_command: &str,
    ) -> Self {
        let enabled = platform != PlatformId::Darwin && platform != PlatformId::Windows;
        if !enabled {
            return Self {
                enabled,
                sender: Mutex::new(None),
                error_visible_until: Mutex::new(None),
                worker: Mutex::new(None),
            };
        }
        let (sender, receiver) = mpsc::unbounded_channel();
        let worker = tokio::spawn(run_worker(
            receiver,
            environment.clone(),
            notify_send.to_string(),
            close_command.to_string(),
        ));
        Self {
            enabled,
            sender: Mutex::new(Some(sender)),
            error_visible_until: Mutex::new(None),
            worker: Mutex::new(Some(worker)),
        }
    }

    /// Consume one session event. Other event types are ignored.
    pub fn handle(&self, event: &ImeSessionEvent) {
        if !self.enabled {
            return;
        }
        let sender = self.sender.lock().ok().and_then(|guard| guard.clone());
        let Some(sender) = sender else {
            return;
        };
        match event {
            ImeSessionEvent::State {
                state,
                trigger_source,
                preserve_error,
                ..
            } => {
                if *state == "idle" {
                    if *preserve_error == Some(true) {
                        return;
                    }
                    let visible_until = self
                        .error_visible_until
                        .lock()
                        .ok()
                        .and_then(|guard| *guard);
                    if visible_until.is_some_and(|deadline| Instant::now() < deadline) {
                        return;
                    }
                    self.set_error_visible_until(None);
                    let _ = sender.send(NotifierCommand::Close { done: None });
                    return;
                }
                self.set_error_visible_until(None);
                if let Some(presentation) = presentation_for(state, *trigger_source) {
                    let _ = sender.send(NotifierCommand::Show {
                        presentation,
                        done: None,
                    });
                }
            }
            ImeSessionEvent::Error {
                message,
                expires_ms,
                ..
            } => {
                let timeout = expires_ms.unwrap_or(5_000);
                self.set_error_visible_until(Some(Instant::now() + Duration::from_millis(timeout)));
                let _ = sender.send(NotifierCommand::Show {
                    presentation: StatusPresentation {
                        body: format!("语音输入失败：{message}"),
                        urgency: "normal",
                        timeout,
                    },
                    done: None,
                });
            }
            _ => {}
        }
    }

    fn set_error_visible_until(&self, value: Option<Instant>) {
        if let Ok(mut guard) = self.error_visible_until.lock() {
            *guard = value;
        }
    }

    /// Close any outstanding notification when the helper exits.
    pub async fn dispose(&self) {
        if !self.enabled {
            return;
        }
        self.set_error_visible_until(None);
        let sender = self.sender.lock().ok().and_then(|mut guard| guard.take());
        if let Some(sender) = sender {
            let (done, receiver) = oneshot::channel();
            if sender
                .send(NotifierCommand::Close { done: Some(done) })
                .is_ok()
            {
                let _ = receiver.await;
            }
        }
        let worker = self.worker.lock().ok().and_then(|mut guard| guard.take());
        if let Some(worker) = worker {
            let _ = worker.await;
        }
    }
}

/// Map one session state to its transient presentation.
#[must_use]
pub fn presentation_for(
    state: &str,
    trigger_source: Option<TriggerSourceKind>,
) -> Option<StatusPresentation> {
    match state {
        "recording" => Some(StatusPresentation {
            body: if matches!(trigger_source, None | Some(TriggerSourceKind::HoldKey)) {
                String::from("● 录音中… 松开结束")
            } else {
                String::from("● 录音中… 再次点击或按键结束")
            },
            urgency: "normal",
            timeout: 0,
        }),
        "transcribing" => Some(StatusPresentation {
            body: String::from("… 识别中"),
            urgency: "low",
            timeout: 0,
        }),
        "preparing" | "loading" => Some(StatusPresentation {
            body: String::from("… 准备中"),
            urgency: "low",
            timeout: 0,
        }),
        "preview" => Some(StatusPresentation {
            body: String::from("识别完成，请选择上屏或取消"),
            urgency: "normal",
            timeout: 0,
        }),
        _ => None,
    }
}

async fn run_worker(
    mut receiver: mpsc::UnboundedReceiver<NotifierCommand>,
    environment: Environment,
    notify_send: String,
    close_command: String,
) {
    let mut notification_id: Option<String> = None;
    while let Some(command) = receiver.recv().await {
        match command {
            NotifierCommand::Show { presentation, done } => {
                let mut args = vec![
                    String::from("--app-name=DSH 语音输入"),
                    String::from("--icon=audio-input-microphone"),
                    format!("--urgency={}", presentation.urgency),
                    format!("--expire-time={}", presentation.timeout),
                    String::from("--print-id"),
                    String::from("--transient"),
                ];
                if let Some(id) = &notification_id {
                    args.push(format!("--replace-id={id}"));
                }
                args.push(String::from("语音输入"));
                args.push(presentation.body);
                if let Some(output) = run_command(&notify_send, &args, &environment).await {
                    if let Some(id) = output.split_whitespace().last() {
                        if !id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit()) {
                            notification_id = Some(id.to_string());
                        }
                    }
                }
                if let Some(done) = done {
                    let _ = done.send(());
                }
            }
            NotifierCommand::Close { done } => {
                let id = notification_id.take();
                if let Some(id) = id {
                    let args = vec![
                        String::from("--user"),
                        String::from("call"),
                        String::from("org.freedesktop.Notifications"),
                        String::from("/org/freedesktop/Notifications"),
                        String::from("org.freedesktop.Notifications"),
                        String::from("CloseNotification"),
                        String::from("u"),
                        id,
                    ];
                    let _ = run_command(&close_command, &args, &environment).await;
                }
                if let Some(done) = done {
                    let _ = done.send(());
                }
            }
        }
    }
}

async fn run_command(command: &str, args: &[String], environment: &Environment) -> Option<String> {
    let mut child = hidden_tokio_command(command);
    child
        .args(args)
        .env_clear()
        .envs(environment)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let output = child.output().await.ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[tokio::test]
    async fn does_not_close_a_fresh_error_on_preserve_error_idle() {
        let directory = std::env::temp_dir().join(format!(
            "dsh-t07-notifier-{}-{}",
            std::process::id(),
            speech_protocol::random_hex(4).unwrap_or_default()
        ));
        std::fs::create_dir_all(&directory).expect("create temp dir");
        let log_file = directory.join("notify.log");
        let notify = directory.join("notify-send");
        let busctl = directory.join("busctl");
        let log_literal = format!("{:?}", log_file.to_string_lossy());
        let notify_script =
            format!("#!/bin/sh\nprintf 'SHOW:%s\\n' \"$*\" >> {log_literal}\nprintf '42\\n'\n");
        let busctl_script = format!("#!/bin/sh\nprintf 'CLOSE:%s\\n' \"$*\" >> {log_literal}\n");
        std::fs::write(&notify, notify_script).expect("write notify stub");
        std::fs::write(&busctl, busctl_script).expect("write busctl stub");
        for path in [&notify, &busctl] {
            let mut permissions = std::fs::metadata(path).expect("stat").permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(path, permissions).expect("chmod");
        }
        let mut environment = Environment::new();
        environment.insert(String::from("PATH"), String::from("/usr/bin:/bin"));
        let notifier = ImeStatusNotifier::with_commands(
            &environment,
            PlatformId::Linux,
            notify.to_string_lossy().as_ref(),
            busctl.to_string_lossy().as_ref(),
        );
        notifier.handle(&ImeSessionEvent::State {
            state: String::from("recording"),
            message: None,
            trigger_source: Some(TriggerSourceKind::FloatingMic),
            preview_text: None,
            preserve_error: None,
            provider_name: None,
            preparation_phase: None,
        });
        notifier.handle(&ImeSessionEvent::Error {
            message: String::from("未识别到有效语音"),
            code: None,
            expires_ms: Some(5_000),
        });
        notifier.handle(&ImeSessionEvent::State {
            state: String::from("idle"),
            message: None,
            trigger_source: None,
            preview_text: None,
            preserve_error: Some(true),
            provider_name: None,
            preparation_phase: None,
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut log = String::new();
        while Instant::now() < deadline {
            log = std::fs::read_to_string(&log_file).unwrap_or_default();
            if log.contains("未识别到有效语音") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        assert!(log.contains("再次点击或按键结束"));
        assert!(log.contains("未识别到有效语音"));
        assert!(!log.contains("CLOSE:"));
        notifier.dispose().await;
        let _ = std::fs::remove_dir_all(&directory);
    }
}
