//! Command-line entry for the IME helper.
//!
//! The native shells start `serve`; the other subcommands provide diagnostics, CLI configuration,
//! lock inspection, and the unified local Web settings center (`settings-web` / `settings-serve`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Map, Value};
use speech_engine::catalog::{visible_providers, VisibleProviders};
use speech_engine::current_host_facts;
use speech_engine::local_inspect::inspect_provider_local;
use speech_platform::{clear_prepare_lock, current_platform_id, list_prepare_locks, PlatformId};
use speech_protocol::{read_shared_config, shared_config_path};

use ime_remote::actions::executor::RemoteImeActions;
use ime_remote::controller::{RemoteController, RemoteControllerOptions, RemoteVoiceSink};

use crate::hotkey_spec::{darwin_hotkey_spec, linux_hotkey_spec, windows_hotkey_spec};
use crate::recorder::{find_on_path, list_audio_input_devices, AudioInputDevice};
use crate::server::{ime_server_socket_path, ImeServer, ImeServerOptions};
use crate::session::{
    ImeProviderStatus, ImeSession, ImeSessionEvent, ImeSessionOptions, ProviderOption,
    TriggerSourceKind,
};
use crate::settings::{
    env_trimmed, ime_config_directory, ime_config_path, read_ime_settings, write_ime_settings,
    Environment, ImeSettings, FLOATING_MIC_SIZE_MAX, FLOATING_MIC_SIZE_MIN,
};
use crate::settings_web::{
    build_diagnostics, launch_url_for_runtime, open_in_browser, ping_settings_web,
    read_settings_web_runtime, settings_web_runtime_path, start_settings_web_server,
    ImeSettingsHooks, SettingsWebOptions, SettingsWebServer,
};
use crate::stop_self::terminate_processes_under;
use crate::triggers::{IpcTriggerSource, TriggerEvent, TriggerHub};

struct NoImeActions;

#[async_trait::async_trait]
impl RemoteImeActions for NoImeActions {
    async fn toggle_dictation(&self) -> Result<(), String> {
        Ok(())
    }
    async fn cancel_dictation(&self) -> Result<(), String> {
        Ok(())
    }
    async fn confirm_dictation(&self) -> Result<(), String> {
        Ok(())
    }
    async fn prepare_provider(&self) -> Result<(), String> {
        Ok(())
    }
    async fn open_settings(&self) -> Result<(), String> {
        Ok(())
    }
}

fn print_json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| String::from("null"))
    );
}

fn flush_stdout() {
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
}

fn data_root_for(environment: &Environment) -> PathBuf {
    env_trimmed(environment, "DSH_SPEECH_IME_DATA_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(speech_protocol::default_data_root)
}

async fn visible_for_environment(
    data_root: &Path,
) -> Result<(VisibleProviders, speech_protocol::SharedConfig), String> {
    let host_facts = current_host_facts();
    let shared = read_shared_config(data_root, &host_facts)
        .await
        .map_err(|error| error.to_string())?;
    let visible = visible_providers(&host_facts, &shared);
    Ok((visible, shared))
}

struct ProviderStatusOverview {
    options: Vec<ProviderOption>,
    details: Vec<ImeProviderStatus>,
    default_provider_id: Option<String>,
}

async fn read_ime_provider_statuses(
    environment: &Environment,
) -> Result<ProviderStatusOverview, String> {
    let data_root = data_root_for(environment);
    let (visible, shared) = visible_for_environment(&data_root).await?;
    let details = visible
        .all
        .iter()
        .map(|resolved| ImeProviderStatus {
            id: resolved.descriptor.id.clone(),
            name: resolved.descriptor.display_name.clone(),
            device: resolved.descriptor.device.clone(),
            runtime: resolved.descriptor.runtime.clone(),
            expected_memory_bytes: resolved.descriptor.expected_memory_bytes,
            required_bytes: resolved.descriptor.required_bytes,
            recommended_disk_bytes: resolved.descriptor.recommended_disk_bytes,
            preparation: inspect_provider_local(&resolved.descriptor, &shared, resolved),
        })
        .collect();
    Ok(ProviderStatusOverview {
        options: visible
            .all
            .iter()
            .map(|provider| ProviderOption {
                id: provider.descriptor.id.clone(),
                name: provider.descriptor.display_name.clone(),
            })
            .collect(),
        details,
        default_provider_id: visible.default_ime_provider_id,
    })
}

async fn send_control_message(environment: &Environment, payload: &Value) -> bool {
    use tokio::io::AsyncWriteExt as _;
    let socket_path = ime_server_socket_path(environment, current_platform_id());
    let connected = tokio::time::timeout(
        Duration::from_millis(600),
        speech_platform::IpcStream::connect(&socket_path),
    )
    .await;
    let Ok(Ok(mut stream)) = connected else {
        return false;
    };
    let mut text = String::from("{\"type\":\"writer\"}\n");
    if let Ok(line) = serde_json::to_string(payload) {
        text.push_str(&line);
        text.push('\n');
    }
    if stream.write_all(text.as_bytes()).await.is_err() {
        return false;
    }
    if stream.flush().await.is_err() {
        return false;
    }
    tokio::time::sleep(Duration::from_millis(40)).await;
    true
}

async fn query_live_hello(environment: &Environment) -> Option<Value> {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
    let socket_path = ime_server_socket_path(environment, current_platform_id());
    let connected = tokio::time::timeout(
        Duration::from_millis(600),
        speech_platform::IpcStream::connect(&socket_path),
    )
    .await
    .ok()?
    .ok()?;
    let (read_half, mut write_half) = tokio::io::split(connected);
    write_half.write_all(b"{\"type\":\"hello\"}\n").await.ok()?;
    write_half.flush().await.ok()?;
    let mut reader = tokio::io::BufReader::new(read_half);
    let mut line = String::new();
    let count = tokio::time::timeout(Duration::from_millis(1_500), reader.read_line(&mut line))
        .await
        .ok()?
        .ok()?;
    if count == 0 {
        return None;
    }
    serde_json::from_str(line.trim()).ok()
}

async fn command_providers(environment: &Environment) -> Result<(), String> {
    let data_root = data_root_for(environment);
    let settings = read_ime_settings(environment).await?;
    let (visible, _shared) = visible_for_environment(&data_root).await?;
    let selected = settings
        .provider_id
        .clone()
        .filter(|id| visible.all.iter().any(|p| &p.descriptor.id == id))
        .or_else(|| visible.default_ime_provider_id.clone());
    let shared_config = shared_config_path(&data_root);
    let providers: Vec<Value> = visible
        .all
        .iter()
        .map(|provider| {
            json!({
                "id": provider.descriptor.id,
                "name": provider.descriptor.display_name,
                "device": provider.descriptor.device,
                "runtime": provider.descriptor.runtime,
                "hidden": provider.descriptor.hidden,
            })
        })
        .collect();
    print_json(&json!({
        "dataRoot": data_root,
        "sharedConfig": shared_config,
        "sharedConfigExists": shared_config.exists(),
        "defaultProviderId": visible.default_ime_provider_id,
        "selectedProviderId": selected,
        "settings": settings,
        "settingsPath": ime_config_path(environment),
        "providers": providers,
    }));
    Ok(())
}

fn flag_value(raw: &str) -> bool {
    raw == "true" || raw == "1"
}

fn csv_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|term| !term.is_empty())
        .map(str::to_string)
        .collect()
}

async fn command_config(environment: &Environment, args: &[String]) -> Result<(), String> {
    if args.first().map(String::as_str) == Some("set") && args.len() >= 2 {
        let (key, raw) = match args[1].split_once('=') {
            Some((key, value)) => (key, value.to_string()),
            None => (args[1].as_str(), String::new()),
        };
        if key.is_empty() {
            return Err(String::from("usage: ime-helper config set key=value"));
        }
        let current = read_ime_settings(environment).await?;
        let settings = match key {
            "providerId" => ImeSettings {
                provider_id: if raw.is_empty() { None } else { Some(raw) },
                ..current
            },
            "language" => ImeSettings {
                language: raw,
                ..current
            },
            "triggerMode" => {
                let mode = match raw.as_str() {
                    "hold" => crate::settings::TriggerMode::Hold,
                    "toggle" => crate::settings::TriggerMode::Toggle,
                    _ => return Err(String::from("triggerMode must be hold or toggle")),
                };
                ImeSettings {
                    trigger_mode: mode,
                    ..current
                }
            }
            "hotkey" => ImeSettings {
                hotkey: raw,
                ..current
            },
            "autoCommit" => ImeSettings {
                auto_commit: flag_value(&raw),
                ..current
            },
            "floatingMicSize" => {
                let Ok(parsed) = raw.parse::<f64>() else {
                    return Err(format!(
                        "floatingMicSize must be between {FLOATING_MIC_SIZE_MIN} and {FLOATING_MIC_SIZE_MAX}"
                    ));
                };
                let value = parsed.round();
                if !value.is_finite()
                    || value < f64::from(FLOATING_MIC_SIZE_MIN)
                    || value > f64::from(FLOATING_MIC_SIZE_MAX)
                {
                    return Err(format!(
                        "floatingMicSize must be between {FLOATING_MIC_SIZE_MIN} and {FLOATING_MIC_SIZE_MAX}"
                    ));
                }
                ImeSettings {
                    floating_mic_size: value as u32,
                    ..current
                }
            }
            "hudEnabled" => ImeSettings {
                hud_enabled: flag_value(&raw),
                ..current
            },
            "hotwordsEnabled" => ImeSettings {
                hotwords_enabled: flag_value(&raw),
                ..current
            },
            "vadAutoStop" => ImeSettings {
                vad_auto_stop: flag_value(&raw),
                ..current
            },
            "hotwords" => ImeSettings {
                hotwords: csv_list(&raw),
                ..current
            },
            "hotwordsModels" => ImeSettings {
                hotwords_models: csv_list(&raw),
                ..current
            },
            "microphone" => ImeSettings {
                microphone: if raw.is_empty() { None } else { Some(raw) },
                ..current
            },
            "maxRecordingSeconds" => {
                let value = if raw.is_empty() {
                    None
                } else {
                    raw.parse::<f64>().ok().filter(|value| value.is_finite())
                };
                ImeSettings {
                    max_recording_seconds: value,
                    ..current
                }
            }
            _ => return Err(format!("unknown IME setting: {key}")),
        };
        write_ime_settings(&settings, environment).await?;
        let _ = send_control_message(environment, &json!({"type": "reload"})).await;
        return Ok(());
    }
    let settings = read_ime_settings(environment).await?;
    print_json(&json!({
        "path": ime_config_path(environment),
        "settings": settings,
    }));
    Ok(())
}

fn read_stdin_line() -> String {
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    line
}

async fn command_locks(environment: &Environment, args: &[String]) -> Result<(), String> {
    let data_root = data_root_for(environment);
    if args.first().map(String::as_str) == Some("clear") && args.len() >= 2 {
        let name = args[1].as_str();
        let locks = list_prepare_locks(&data_root)
            .await
            .map_err(|error| error.to_string())?;
        let Some(lock) = locks.iter().find(|entry| entry.name == name) else {
            println!("no preparation lock named {name}");
            return Ok(());
        };
        let status_text = if lock.stale {
            "已判定为僵死"
        } else {
            "持有者进程仍存活"
        };
        let pid_text = lock
            .owner
            .as_ref()
            .map(|owner| owner.pid.to_string())
            .unwrap_or_else(|| String::from("未知"));
        let purpose_text = lock
            .purpose
            .clone()
            .unwrap_or_else(|| String::from("无说明"));
        println!("准备锁 {name}：{status_text}（pid {pid_text}，{purpose_text}）。");
        println!("如果另一个进程仍在准备，清除锁可能导致重复下载或编译。");
        print!("确认清除？（输入 yes 继续）: ");
        flush_stdout();
        if !read_stdin_line().trim().eq_ignore_ascii_case("yes") {
            println!("已取消。");
            return Ok(());
        }
        print!("再次确认：确定删除这个准备锁？（输入 yes 删除）: ");
        flush_stdout();
        if !read_stdin_line().trim().eq_ignore_ascii_case("yes") {
            println!("已取消。");
            return Ok(());
        }
        let removed = clear_prepare_lock(&data_root, name)
            .await
            .map_err(|error| error.to_string())?;
        if removed {
            println!("已清除准备锁 {name}");
        } else {
            println!("准备锁 {name} 已不存在");
        }
        return Ok(());
    }
    let locks = list_prepare_locks(&data_root)
        .await
        .map_err(|error| error.to_string())?;
    let items: Vec<Value> = locks
        .iter()
        .map(|lock| {
            let mut map = Map::new();
            map.insert(String::from("name"), json!(lock.name));
            map.insert(String::from("path"), json!(lock.path));
            if let Some(owner) = &lock.owner {
                map.insert(
                    String::from("owner"),
                    serde_json::to_value(owner).unwrap_or(Value::Null),
                );
            }
            map.insert(String::from("stale"), json!(lock.stale));
            if let Some(purpose) = &lock.purpose {
                map.insert(String::from("purpose"), json!(purpose));
            }
            Value::Object(map)
        })
        .collect();
    print_json(&Value::Array(items));
    Ok(())
}

async fn command_prepare(environment: &Environment, args: &[String]) -> Result<(), String> {
    let on_event = Arc::new(|event: ImeSessionEvent| match event {
        ImeSessionEvent::Error { .. }
        | ImeSessionEvent::State { .. }
        | ImeSessionEvent::Prepare { .. } => {
            if let Ok(text) = serde_json::to_string(&event) {
                eprintln!("{text}");
            }
        }
        _ => {}
    });
    let session = Arc::new(ImeSession::new(ImeSessionOptions {
        environment: environment.clone(),
        data_root: None,
        settings: None,
        on_event,
    }));
    session.init().await?;
    let result = async {
        let provider_id = args.first().filter(|arg| !arg.starts_with('-')).cloned();
        session.prepare(provider_id).await?;
        if args.iter().any(|arg| arg == "--wait") {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15 * 60);
            loop {
                let status = session.status().await?;
                let phase = status
                    .get("preparation")
                    .and_then(|value| value.get("phase"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if phase == "ready" || phase == "standby" {
                    break;
                }
                if phase == "failed" || phase == "unprepared" {
                    return Err(format!("speech-multi preparation ended as {phase}"));
                }
                if tokio::time::Instant::now() > deadline {
                    return Err(String::from("speech-multi preparation timed out"));
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        let local = session.local_status().await?;
        print_json(&local);
        Ok::<(), String>(())
    }
    .await;
    session.dispose().await;
    result
}

async fn command_probe(environment: &Environment) -> Result<(), String> {
    let data_root = data_root_for(environment);
    let (visible, _shared) = visible_for_environment(&data_root).await?;
    let settings = read_ime_settings(environment).await?;
    let shared_config = shared_config_path(&data_root);
    let audio_devices = list_audio_input_devices(environment, current_platform_id()).await;
    let helper_binary = std::env::current_exe()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    let fcitx5_data_dirs: Vec<String> = env_trimmed(environment, "XDG_DATA_DIRS")
        .map(|value| {
            value
                .split(':')
                .filter(|entry| !entry.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let providers: Vec<String> = visible
        .all
        .iter()
        .map(|provider| provider.descriptor.id.clone())
        .collect();
    print_json(&json!({
        "platform": current_platform_id().as_str(),
        "dataRoot": data_root,
        "sharedConfig": shared_config,
        "sharedConfigExists": shared_config.exists(),
        "settingsPath": ime_config_path(environment),
        "settings": settings,
        "defaultProviderId": visible.default_ime_provider_id,
        "providers": providers,
        "recorders": recorder_availability(environment),
        "audioDevices": audio_devices,
        "helperBinary": helper_binary,
        "fcitx5DataDirs": fcitx5_data_dirs,
    }));
    Ok(())
}

fn recorder_availability(environment: &Environment) -> Value {
    match current_platform_id() {
        PlatformId::Windows => json!({"wasapi": "built-in"}),
        PlatformId::Darwin => {
            let tool = env_trimmed(environment, "DSH_SPEECH_IME_RECORDER")
                .or_else(|| env_trimmed(environment, "DSH_SPEECH_IME_MACOS_HELPER"));
            json!({"macOSRecorder": tool})
        }
        _ => json!({
            "pw-record": find_on_path("pw-record", environment).map(|path| path.to_string_lossy().into_owned()),
            "parecord": find_on_path("parecord", environment).map(|path| path.to_string_lossy().into_owned()),
            "arecord": find_on_path("arecord", environment).map(|path| path.to_string_lossy().into_owned()),
        }),
    }
}

async fn command_status(environment: &Environment) -> Result<(), String> {
    if let Some(hello) = query_live_hello(environment).await {
        print_json(&hello);
        return Ok(());
    }
    let session = Arc::new(ImeSession::new(ImeSessionOptions {
        environment: environment.clone(),
        data_root: None,
        settings: None,
        on_event: Arc::new(|_event| {}),
    }));
    session.init().await?;
    let result = session.local_status().await;
    session.dispose().await;
    print_json(&result?);
    Ok(())
}

struct ServeSettingsHooks {
    session: Arc<ImeSession>,
    environment: Environment,
}

#[async_trait::async_trait]
impl ImeSettingsHooks for ServeSettingsHooks {
    fn config_path(&self) -> String {
        ime_config_path(&self.environment)
            .to_string_lossy()
            .into_owned()
    }
    fn data_root(&self) -> Option<PathBuf> {
        Some(self.session.root())
    }
    async fn read(&self) -> Result<ImeSettings, String> {
        read_ime_settings(&self.environment).await
    }
    fn providers(&self) -> Vec<ProviderOption> {
        self.session.provider_options()
    }
    async fn provider_statuses(&self) -> Option<Vec<ImeProviderStatus>> {
        Some(self.session.provider_statuses().await)
    }
    fn selected_provider_id(&self) -> Option<String> {
        Some(self.session.provider_id())
    }
    fn unavailable_error(&self) -> Option<String> {
        self.session.unavailable_error()
    }
    async fn save(&self, settings: ImeSettings) -> Result<ImeSettings, String> {
        write_ime_settings(&settings, &self.environment).await?;
        self.session.reload_settings().await?;
        read_ime_settings(&self.environment).await
    }
    fn supports_prepare(&self) -> bool {
        true
    }
    async fn prepare(&self, provider_id: Option<String>) -> Result<(), String> {
        self.session.prepare(provider_id).await
    }
    fn supports_cancel_prepare(&self) -> bool {
        true
    }
    async fn cancel_prepare(&self) -> Result<(), String> {
        self.session.cancel_prepare().await;
        Ok(())
    }
    fn supports_reset_mic_position(&self) -> bool {
        true
    }
    async fn reset_mic_position(&self) -> Result<ImeSettings, String> {
        self.session.set_floating_mic_position(None).await?;
        Ok(self.session.current_settings())
    }
    async fn microphones(&self) -> Option<Vec<AudioInputDevice>> {
        Some(list_audio_input_devices(&self.environment, current_platform_id()).await)
    }
    async fn diagnostics(&self) -> Option<Value> {
        Some(build_diagnostics(
            &self.environment,
            &self.session.root(),
            true,
        ))
    }
}

struct StandaloneSettingsHooks {
    environment: Environment,
    data_root: PathBuf,
    providers: Vec<ProviderOption>,
    default_provider_id: Option<String>,
}

#[async_trait::async_trait]
impl ImeSettingsHooks for StandaloneSettingsHooks {
    fn config_path(&self) -> String {
        ime_config_path(&self.environment)
            .to_string_lossy()
            .into_owned()
    }
    fn data_root(&self) -> Option<PathBuf> {
        Some(self.data_root.clone())
    }
    async fn read(&self) -> Result<ImeSettings, String> {
        read_ime_settings(&self.environment).await
    }
    fn providers(&self) -> Vec<ProviderOption> {
        self.providers.clone()
    }
    async fn provider_statuses(&self) -> Option<Vec<ImeProviderStatus>> {
        read_ime_provider_statuses(&self.environment)
            .await
            .ok()
            .map(|overview| overview.details)
    }
    fn selected_provider_id(&self) -> Option<String> {
        self.default_provider_id.clone()
    }
    async fn save(&self, settings: ImeSettings) -> Result<ImeSettings, String> {
        write_ime_settings(&settings, &self.environment).await?;
        let _ = send_control_message(&self.environment, &json!({"type": "reload"})).await;
        read_ime_settings(&self.environment).await
    }
    fn supports_prepare(&self) -> bool {
        true
    }
    async fn prepare(&self, provider_id: Option<String>) -> Result<(), String> {
        let mut payload = Map::new();
        payload.insert(String::from("type"), json!("prepare"));
        if let Some(id) = &provider_id {
            payload.insert(String::from("providerId"), json!(id));
        }
        if send_control_message(&self.environment, &Value::Object(payload)).await {
            return Ok(());
        }
        let exe = std::env::current_exe().map_err(|error| error.to_string())?;
        let mut command = std::process::Command::new(exe);
        command.arg("prepare");
        if let Some(id) = &provider_id {
            command.arg(id);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env_clear()
            .envs(&self.environment);
        let _child = command.spawn().map_err(|error| error.to_string())?;
        Ok(())
    }
    fn supports_cancel_prepare(&self) -> bool {
        true
    }
    async fn cancel_prepare(&self) -> Result<(), String> {
        let _ = send_control_message(&self.environment, &json!({"type": "cancel-prepare"})).await;
        Ok(())
    }
    fn supports_reset_mic_position(&self) -> bool {
        true
    }
    async fn reset_mic_position(&self) -> Result<ImeSettings, String> {
        let current = read_ime_settings(&self.environment).await?;
        let next = ImeSettings {
            floating_mic_position: None,
            ..current
        };
        write_ime_settings(&next, &self.environment).await?;
        let _ =
            send_control_message(&self.environment, &json!({"type": "reset-mic-position"})).await;
        Ok(next)
    }
    async fn microphones(&self) -> Option<Vec<AudioInputDevice>> {
        Some(list_audio_input_devices(&self.environment, current_platform_id()).await)
    }
    async fn diagnostics(&self) -> Option<Value> {
        Some(build_diagnostics(&self.environment, &self.data_root, false))
    }
}

struct SessionImeActions {
    session: Arc<ImeSession>,
    environment: Environment,
    settings_web_slot: Arc<Mutex<Option<Arc<SettingsWebServer>>>>,
}

#[async_trait::async_trait]
impl RemoteImeActions for SessionImeActions {
    async fn toggle_dictation(&self) -> Result<(), String> {
        self.session
            .toggle_local_dictation(TriggerSourceKind::Remote)
            .await;
        Ok(())
    }
    async fn cancel_dictation(&self) -> Result<(), String> {
        self.session.cancel().await;
        Ok(())
    }
    async fn confirm_dictation(&self) -> Result<(), String> {
        self.session.confirm().await;
        Ok(())
    }
    async fn prepare_provider(&self) -> Result<(), String> {
        self.session.prepare(None).await
    }
    async fn open_settings(&self) -> Result<(), String> {
        let existing = self
            .settings_web_slot
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        if let Some(web) = existing {
            let url = web.create_launch_url();
            open_in_browser(&url, &self.environment, current_platform_id()).await
        } else {
            command_settings_web(&self.environment).await
        }
    }
}

struct SessionRemoteVoice {
    session: Arc<ImeSession>,
}

#[async_trait::async_trait]
impl RemoteVoiceSink for SessionRemoteVoice {
    fn start(&self, id: u64) -> bool {
        self.session.start_remote_utterance(id)
    }
    async fn finish(&self, id: u64, wav: Vec<u8>) -> Result<(), String> {
        self.session.finish_remote_utterance(id, wav).await;
        Ok(())
    }
    fn cancel(&self, id: u64) {
        self.session.cancel_remote_utterance(id);
    }
    fn cancel_active(&self) {
        self.session.cancel_remote_capture();
    }
}

struct ServeResources {
    session: Arc<ImeSession>,
    hub: Arc<TriggerHub>,
    notifier: Arc<crate::status_notifier::ImeStatusNotifier>,
    server_slot: Arc<Mutex<Option<Arc<ImeServer>>>>,
    remote: tokio::sync::Mutex<Option<Arc<RemoteController>>>,
    settings_web_slot: Arc<Mutex<Option<Arc<SettingsWebServer>>>>,
    shutting_down: AtomicBool,
    detach_id: usize,
}

async fn shutdown_serve(resources: Arc<ServeResources>) {
    if resources.shutting_down.swap(true, Ordering::SeqCst) {
        return;
    }
    // Give the shutdown requester a short window to observe the acknowledgement before the
    // control socket closes.
    tokio::time::sleep(Duration::from_millis(250)).await;
    resources.hub.unsubscribe(resources.detach_id);
    resources.hub.dispose();
    let remote = resources.remote.lock().await.take();
    if let Some(remote) = remote {
        remote.dispose().await;
    }
    let web = resources
        .settings_web_slot
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    if let Some(web) = web {
        web.close().await;
    }
    resources.notifier.dispose().await;
    let server = resources
        .server_slot
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    if let Some(server) = server {
        server.close().await;
    }
    resources.session.dispose().await;
    std::process::exit(0);
}

#[cfg(unix)]
fn spawn_signal_handlers(resources: Arc<ServeResources>) -> Result<(), String> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut terminate = signal(SignalKind::terminate()).map_err(|error| error.to_string())?;
    let term_resources = Arc::clone(&resources);
    tokio::spawn(async move {
        terminate.recv().await;
        shutdown_serve(term_resources).await;
    });
    let mut interrupt = signal(SignalKind::interrupt()).map_err(|error| error.to_string())?;
    tokio::spawn(async move {
        interrupt.recv().await;
        shutdown_serve(resources).await;
    });
    Ok(())
}

#[cfg(not(unix))]
fn spawn_signal_handlers(resources: Arc<ServeResources>) -> Result<(), String> {
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        shutdown_serve(resources).await;
    });
    Ok(())
}

async fn command_serve(environment: &Environment, args: &[String]) -> Result<(), String> {
    let mut socket_path: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        if args[index] == "--socket" && index + 1 < args.len() {
            socket_path = Some(args[index + 1].clone());
            index += 2;
            continue;
        }
        index += 1;
    }
    let notifier = Arc::new(crate::status_notifier::ImeStatusNotifier::new(environment));
    let server_slot: Arc<Mutex<Option<Arc<ImeServer>>>> = Arc::new(Mutex::new(None));
    let notifier_sink = Arc::clone(&notifier);
    let server_sink = Arc::clone(&server_slot);
    let session = Arc::new(ImeSession::new(ImeSessionOptions {
        environment: environment.clone(),
        data_root: None,
        settings: None,
        on_event: Arc::new(move |event: ImeSessionEvent| {
            notifier_sink.handle(&event);
            if let Some(server) = server_sink.lock().ok().and_then(|guard| guard.clone()) {
                server.broadcast(&event);
            }
        }),
    }));
    session.init().await?;
    let hub = Arc::new(TriggerHub::new());
    let keyboard = IpcTriggerSource::new("keyboard", Arc::clone(&hub));
    let trigger_session = Arc::clone(&session);
    let detach_id = hub.subscribe(Arc::new(move |event: TriggerEvent| {
        let session = Arc::clone(&trigger_session);
        tokio::spawn(async move {
            session.handle_trigger(event).await;
        });
    }));
    let settings_web_slot: Arc<Mutex<Option<Arc<SettingsWebServer>>>> = Arc::new(Mutex::new(None));
    let resources = Arc::new(ServeResources {
        session: Arc::clone(&session),
        hub: Arc::clone(&hub),
        notifier: Arc::clone(&notifier),
        server_slot: Arc::clone(&server_slot),
        remote: tokio::sync::Mutex::new(None),
        settings_web_slot: Arc::clone(&settings_web_slot),
        shutting_down: AtomicBool::new(false),
        detach_id,
    });
    let keyboard_for_server = keyboard.clone();
    let resources_for_shutdown = Arc::clone(&resources);
    let server = Arc::new(ImeServer::new(ImeServerOptions {
        session: Arc::clone(&session),
        socket_path: socket_path
            .map(PathBuf::from)
            .unwrap_or_else(|| ime_server_socket_path(environment, current_platform_id())),
        on_trigger: Arc::new(move |action| keyboard_for_server.feed(action)),
        on_shutdown: Some(Arc::new(move || {
            let resources = Arc::clone(&resources_for_shutdown);
            tokio::spawn(async move {
                shutdown_serve(resources).await;
            });
        })),
        environment: environment.clone(),
        platform: None,
    }));
    server.listen().await?;
    if let Ok(mut guard) = server_slot.lock() {
        *guard = Some(Arc::clone(&server));
    }
    let ime_actions: Arc<dyn RemoteImeActions> = Arc::new(SessionImeActions {
        session: Arc::clone(&session),
        environment: environment.clone(),
        settings_web_slot: Arc::clone(&settings_web_slot),
    });
    let mut remote_options = RemoteControllerOptions::new(
        ime_actions,
        current_platform_id().as_str(),
        environment.clone(),
        true,
    );
    remote_options.remote_voice = Some(Arc::new(SessionRemoteVoice {
        session: Arc::clone(&session),
    }));
    let report_session = Arc::clone(&session);
    remote_options.report_error = Some(Arc::new(move |message: String| {
        report_session.report_error(&message, Some("remote-action"));
    }));
    let controller = Arc::new(RemoteController::new(remote_options));
    controller.init().await;
    {
        let mut guard = resources.remote.lock().await;
        *guard = Some(Arc::clone(&controller));
    }
    let hooks: Arc<dyn ImeSettingsHooks> = Arc::new(ServeSettingsHooks {
        session: Arc::clone(&session),
        environment: environment.clone(),
    });
    let mut settings_web_url: Option<String> = None;
    match start_settings_web_server(SettingsWebOptions {
        environment: environment.clone(),
        controller: Arc::clone(&controller),
        ime_settings: Some(hooks),
        idle_ms: None,
        platform: None,
    })
    .await
    {
        Ok(web) => {
            settings_web_url = Some(web.url.clone());
            if let Ok(mut guard) = settings_web_slot.lock() {
                *guard = Some(Arc::clone(&web));
            }
            let resources_for_close = Arc::clone(&resources);
            let web_for_close = Arc::clone(&web);
            tokio::spawn(async move {
                web_for_close.wait_closed().await;
                resources_for_close.session.dispose().await;
            });
        }
        Err(error) => {
            eprintln!("remote settings page unavailable: {error}");
        }
    }
    let mut ready = Map::new();
    ready.insert(String::from("ready"), json!(true));
    ready.insert(String::from("socket"), json!(server.socket_path()));
    ready.insert(String::from("providerId"), json!(session.provider_id()));
    if let Some(url) = &settings_web_url {
        ready.insert(String::from("settingsWeb"), json!(url));
    }
    println!("{}", Value::Object(ready));
    flush_stdout();
    spawn_signal_handlers(Arc::clone(&resources))?;
    loop {
        tokio::time::sleep(Duration::from_secs(3_600)).await;
    }
}

async fn command_settings_serve(environment: &Environment) -> Result<(), String> {
    let data_root = data_root_for(environment);
    let initial = read_ime_provider_statuses(environment).await?;
    let controller = Arc::new(RemoteController::new(RemoteControllerOptions::new(
        Arc::new(NoImeActions),
        current_platform_id().as_str(),
        environment.clone(),
        false,
    )));
    controller.init().await;
    let hooks: Arc<dyn ImeSettingsHooks> = Arc::new(StandaloneSettingsHooks {
        environment: environment.clone(),
        data_root: data_root.clone(),
        providers: initial.options,
        default_provider_id: initial.default_provider_id,
    });
    let server = start_settings_web_server(SettingsWebOptions {
        environment: environment.clone(),
        controller: Arc::clone(&controller),
        ime_settings: Some(hooks),
        idle_ms: Some(30 * 60_000),
        platform: None,
    })
    .await?;
    println!("{}", json!({"ready": true, "url": server.url}));
    flush_stdout();
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = signal(SignalKind::terminate()).map_err(|error| error.to_string())?;
        tokio::select! {
            _ = server.wait_closed() => {},
            _ = terminate.recv() => {},
            _ = tokio::signal::ctrl_c() => {},
        }
    }
    #[cfg(not(unix))]
    {
        tokio::select! {
            _ = server.wait_closed() => {},
            _ = tokio::signal::ctrl_c() => {},
        }
    }
    server.close().await;
    controller.dispose().await;
    Ok(())
}

async fn command_settings_web(environment: &Environment) -> Result<(), String> {
    let platform = current_platform_id();
    let existing = read_settings_web_runtime(environment, platform).await;
    if let Some(runtime) = existing {
        if ping_settings_web(&runtime).await {
            let launch_url = launch_url_for_runtime(&runtime).await;
            open_in_browser(&launch_url, environment, platform).await?;
            return Ok(());
        }
    }
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut command = std::process::Command::new(exe);
    command.arg("settings-serve");
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_clear()
        .envs(environment);
    let _child = command.spawn().map_err(|error| error.to_string())?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let mut runtime = read_settings_web_runtime(environment, platform).await;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
        runtime = read_settings_web_runtime(environment, platform).await;
        match &runtime {
            Some(candidate) if ping_settings_web(candidate).await => break,
            _ => runtime = None,
        }
    }
    let Some(runtime) = runtime else {
        return Err(String::from("the IME settings page did not start"));
    };
    let launch_url = launch_url_for_runtime(&runtime).await;
    open_in_browser(&launch_url, environment, platform).await
}

async fn command_stop_self(environment: &Environment, args: &[String]) -> Result<(), String> {
    let mut app_dir: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--app-dir" && index + 1 < args.len() {
            app_dir = Some(args[index + 1].clone());
            index += 2;
            continue;
        }
        if !arg.starts_with('-') && app_dir.is_none() {
            app_dir = Some(arg.clone());
        }
        index += 1;
    }
    let Some(app_dir) = app_dir else {
        return Err(String::from(
            "usage: dsh-speech-ime-helper stop-self --app-dir <dir>",
        ));
    };
    let platform = current_platform_id();
    let socket_path = ime_server_socket_path(environment, platform);
    let payload = b"{\"type\":\"shutdown\"}\n";
    if let Ok(Ok(mut stream)) = tokio::time::timeout(
        Duration::from_millis(600),
        speech_platform::IpcStream::connect(&socket_path),
    )
    .await
    {
        use tokio::io::AsyncWriteExt as _;
        let _ = stream.write_all(payload).await;
        let _ = stream.flush().await;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(2_500);
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let still_alive = matches!(
            tokio::time::timeout(
                Duration::from_millis(200),
                speech_platform::IpcStream::connect(&socket_path),
            )
            .await,
            Ok(Ok(_))
        );
        if !still_alive {
            break;
        }
    }
    let directory = PathBuf::from(&app_dir);
    tokio::task::spawn_blocking(move || terminate_processes_under(&directory))
        .await
        .map_err(|error| error.to_string())??;
    println!("{}", json!({"ok": true, "appDir": app_dir}));
    Ok(())
}

/// Run the IME helper CLI.
pub async fn run_cli(argv: &[String], environment: &Environment) -> Result<(), String> {
    let command = argv.first().map(String::as_str);
    let args = if argv.len() > 1 { &argv[1..] } else { &[] };
    match command {
        Some("serve") => command_serve(environment, args).await,
        Some("providers") => command_providers(environment).await,
        Some("config") => command_config(environment, args).await,
        Some("locks") => command_locks(environment, args).await,
        Some("prepare") => command_prepare(environment, args).await,
        Some("probe") => command_probe(environment).await,
        Some("status") => command_status(environment).await,
        Some("settings-ui") | Some("settings-web") => command_settings_web(environment).await,
        Some("settings-serve") => command_settings_serve(environment).await,
        Some("stop-self") => command_stop_self(environment, args).await,
        Some("--stop-self") => command_stop_self(environment, args).await,
        None | Some("help") | Some("--help") => {
            println!(
                "usage: ime-helper <serve|providers|config|locks|prepare|probe|status|settings-web|settings-serve|stop-self> [args]"
            );
            Ok(())
        }
        Some(other) => Err(format!("unknown IME helper command: {other}")),
    }
}

/// Directory holding the IME configuration (diagnostic helper for tests).
#[must_use]
pub fn config_directory(environment: &Environment) -> PathBuf {
    ime_config_directory(environment)
}

/// Platform-aware hotkey specs used by hello/settings payloads.
#[must_use]
pub fn hotkey_specs_for(hotkey: &str) -> (Value, Value, Value) {
    (
        serde_json::to_value(windows_hotkey_spec(hotkey)).unwrap_or(Value::Null),
        serde_json::to_value(darwin_hotkey_spec(hotkey)).unwrap_or(Value::Null),
        serde_json::to_value(linux_hotkey_spec(hotkey)).unwrap_or(Value::Null),
    )
}

/// Convenience re-export for callers that need the runtime record path.
#[must_use]
pub fn runtime_record_path(environment: &Environment) -> PathBuf {
    settings_web_runtime_path(environment, current_platform_id())
}

/// Parse a map of process environment variables.
#[must_use]
pub fn process_environment() -> HashMap<String, String> {
    std::env::vars().collect()
}
