//! Local HTTP settings center for the DSH Voice Input Method (IME) and optional remote control.
//!
//! Served strictly on 127.0.0.1. Browsers authenticate via a single-use `?code=` exchange that sets
//! an `HttpOnly; SameSite=Strict` session cookie and redirects to `/` (stripping secrets from the
//! address bar and browser history), while programmatic callers and tests may also pass the
//! `x-dsh-settings-token` header or `?token=` query parameter.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use speech_audio::HOTWORD_CONFIG_LIMIT;
use speech_platform::{clear_prepare_lock, hidden_tokio_command, list_prepare_locks, PlatformId};
use speech_protocol::{CancellationToken, PlatformId as ProtocolPlatformId};

use ime_remote::actions::chord::parse_chord;
use ime_remote::controller::RemoteController;

use crate::darwin_hotkey_conflict::{darwin_system_hotkey_conflict, read_darwin_symbolic_hotkeys};
use crate::hotkey_spec::platform_hotkey_spec;
use crate::recorder::{find_on_path, list_audio_input_devices, AudioInputDevice};
use crate::session::{ImeProviderStatus, ProviderOption};
use crate::settings::{
    env_trimmed, ime_config_path, Environment, FloatingMicPosition, ImeSettings, TriggerMode,
    FLOATING_MIC_SIZE_MAX, FLOATING_MIC_SIZE_MIN,
};
use crate::ui_spec::load_ime_ui_spec;

/// Application marker returned by `/api/ping`.
pub const SETTINGS_WEB_APP: &str = "dsh-speech-ime-settings";
/// Largest accepted request body.
pub const MAX_BODY_BYTES: usize = 1_000_000;
/// Name of the browser session cookie.
pub const SESSION_COOKIE_NAME: &str = "dsh_settings_session";
/// Lifetime of one single-use launch code.
pub const LAUNCH_CODE_TTL_MS: u64 = 60_000;

/// Embedded settings page.
pub const INDEX_HTML: &[u8] = include_bytes!("../../../../ime/settings-web/index.html");
/// Embedded settings page script.
pub const APP_JS: &[u8] = include_bytes!("../../../../ime/settings-web/app.js");
/// Embedded settings page styles.
pub const STYLE_CSS: &[u8] = include_bytes!("../../../../ime/settings-web/style.css");

/// Runtime record used by the page launcher to find a running server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsWebRuntime {
    pub url: String,
    pub port: u16,
    pub token: String,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub started_at: String,
}

/// Basic IME settings and engine management hooks exposed by the settings center.
#[async_trait::async_trait]
pub trait ImeSettingsHooks: Send + Sync {
    /// Path shown in the page.
    fn config_path(&self) -> String;
    /// Shared engine data root, used for preparation lock inspection/clearing.
    fn data_root(&self) -> Option<PathBuf>;
    /// Read the current settings.
    async fn read(&self) -> Result<ImeSettings, String>;
    /// Visible providers for the selector.
    fn providers(&self) -> Vec<ProviderOption>;
    /// Detailed provider list including preparation state and memory footprint.
    async fn provider_statuses(&self) -> Option<Vec<ImeProviderStatus>> {
        None
    }
    /// Currently selected provider id.
    fn selected_provider_id(&self) -> Option<String> {
        None
    }
    /// Why the selected provider is unavailable, if it is.
    fn unavailable_error(&self) -> Option<String> {
        None
    }
    /// Persist the merged settings, reload the live helper when one exists, and return the effective value.
    async fn save(&self, settings: ImeSettings) -> Result<ImeSettings, String>;
    /// Whether model preparation is available in this mode.
    fn supports_prepare(&self) -> bool {
        false
    }
    /// Start preparing a provider.
    async fn prepare(&self, provider_id: Option<String>) -> Result<(), String> {
        let _ = provider_id;
        Ok(())
    }
    /// Whether preparation cancellation is available in this mode.
    fn supports_cancel_prepare(&self) -> bool {
        false
    }
    /// Cancel an active preparation.
    async fn cancel_prepare(&self) -> Result<(), String> {
        Ok(())
    }
    /// Whether a dedicated mic position reset hook exists.
    fn supports_reset_mic_position(&self) -> bool {
        false
    }
    /// Reset the floating mic position and return the effective settings.
    async fn reset_mic_position(&self) -> Result<ImeSettings, String> {
        Err(String::from("reset is unavailable in this mode"))
    }
    /// Microphone list override.
    async fn microphones(&self) -> Option<Vec<AudioInputDevice>> {
        None
    }
    /// Diagnostics object override.
    async fn diagnostics(&self) -> Option<Value> {
        None
    }
}

fn lock_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

struct WebState {
    token: String,
    launch_codes: Mutex<HashMap<String, Instant>>,
    controller: Arc<RemoteController>,
    ime: Option<Arc<dyn ImeSettingsHooks>>,
    environment: Environment,
    platform: PlatformId,
    port: u16,
    last_activity: Mutex<Instant>,
    shutdown: CancellationToken,
    closed_tx: tokio::sync::watch::Sender<bool>,
    default_config_path: String,
}

impl WebState {
    fn touch(&self) {
        if let Ok(mut guard) = self.last_activity.lock() {
            *guard = Instant::now();
        }
    }

    fn issue_launch_code(&self) -> String {
        let now = Instant::now();
        let mut guard = lock_recover(&self.launch_codes);
        guard.retain(|_, expires| *expires > now);
        let code = speech_protocol::random_hex(18)
            .unwrap_or_else(|_| format!("code{}{}", std::process::id(), now.elapsed().as_nanos()));
        guard.insert(
            code.clone(),
            now + Duration::from_millis(LAUNCH_CODE_TTL_MS),
        );
        code
    }

    fn consume_launch_code(&self, code: &str) -> bool {
        if code.is_empty() {
            return false;
        }
        let now = Instant::now();
        let mut guard = lock_recover(&self.launch_codes);
        let Some(expires) = guard.remove(code) else {
            return false;
        };
        expires > now
    }
}

/// Validate a basic IME settings update; a partial patch is accepted.
pub fn normalize_ime_settings_update(
    value: &Value,
    current: &ImeSettings,
    providers: Option<&[ProviderOption]>,
    platform: PlatformId,
) -> Result<ImeSettings, String> {
    let Some(record) = value.as_object() else {
        return Err(field_error("settings", "expected an object"));
    };
    let mut provider_id = current.provider_id.clone();
    if let Some(raw) = record.get("providerId") {
        provider_id = match raw {
            Value::Null => None,
            Value::String(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
            _ => return Err(field_error("providerId", "expected a string or null")),
        };
        if let (Some(id), Some(providers)) = (&provider_id, providers) {
            if !providers.iter().any(|provider| &provider.id == id) {
                return Err(field_error("providerId", &format!("unknown provider {id}")));
            }
        }
    }
    let mut language = current.language.clone();
    if let Some(raw) = record.get("language") {
        let Some(text) = raw.as_str() else {
            return Err(field_error("language", "expected a non-empty string"));
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(field_error("language", "expected a non-empty string"));
        }
        language = trimmed.to_string();
    }
    let mut trigger_mode = current.trigger_mode;
    if let Some(raw) = record.get("triggerMode") {
        trigger_mode = match raw.as_str() {
            Some("hold") => TriggerMode::Hold,
            Some("toggle") => TriggerMode::Toggle,
            _ => return Err(field_error("triggerMode", "expected hold or toggle")),
        };
    }
    let mut hotkey = current.hotkey.clone();
    if let Some(raw) = record.get("hotkey") {
        let Some(text) = raw.as_str() else {
            return Err(field_error("hotkey", "expected a string"));
        };
        let trimmed = text.trim();
        let length = trimmed.chars().count();
        if length == 0 || length > 120 {
            return Err(field_error("hotkey", "expected 1–120 characters"));
        }
        if parse_chord(trimmed).is_none() {
            return Err(field_error(
                "hotkey",
                "expected a shortcut such as Ctrl+Alt+Space",
            ));
        }
        if platform_hotkey_spec(trimmed, platform).is_none() {
            return Err(field_error(
                "hotkey",
                &format!(
                    "expected a keyboard shortcut supported on {} such as Ctrl+Alt+Space",
                    platform.as_str()
                ),
            ));
        }
        hotkey = trimmed.to_string();
    }
    let mut auto_commit = current.auto_commit;
    if let Some(raw) = record.get("autoCommit") {
        let Some(flag) = raw.as_bool() else {
            return Err(field_error("autoCommit", "expected a boolean"));
        };
        auto_commit = flag;
    }
    let mut queue_utterances = current.queue_utterances;
    if let Some(raw) = record.get("queueUtterances") {
        let Some(flag) = raw.as_bool() else {
            return Err(field_error("queueUtterances", "expected a boolean"));
        };
        queue_utterances = flag;
    }
    let mut floating_mic_size = current.floating_mic_size;
    if let Some(raw) = record.get("floatingMicSize") {
        let size = raw.as_f64();
        match size {
            Some(number)
                if number.is_finite()
                    && number.fract() == 0.0
                    && number >= f64::from(FLOATING_MIC_SIZE_MIN)
                    && number <= f64::from(FLOATING_MIC_SIZE_MAX) =>
            {
                floating_mic_size = number as u32;
            }
            _ => {
                return Err(field_error(
                    "floatingMicSize",
                    &format!(
                        "expected an integer between {FLOATING_MIC_SIZE_MIN} and {FLOATING_MIC_SIZE_MAX}"
                    ),
                ));
            }
        }
    }
    let mut hud_enabled = current.hud_enabled;
    if let Some(raw) = record.get("hudEnabled") {
        let Some(flag) = raw.as_bool() else {
            return Err(field_error("hudEnabled", "expected a boolean"));
        };
        hud_enabled = flag;
    }
    let mut floating_mic_position = current.floating_mic_position;
    if let Some(raw) = record.get("floatingMicPosition") {
        floating_mic_position = parse_floating_mic_position(raw)?;
    }
    let mut hotwords_enabled = current.hotwords_enabled;
    if let Some(raw) = record.get("hotwordsEnabled") {
        let Some(flag) = raw.as_bool() else {
            return Err(field_error("hotwordsEnabled", "expected a boolean"));
        };
        hotwords_enabled = flag;
    }
    let mut vad_auto_stop = current.vad_auto_stop;
    if let Some(raw) = record.get("vadAutoStop") {
        let Some(flag) = raw.as_bool() else {
            return Err(field_error("vadAutoStop", "expected a boolean"));
        };
        vad_auto_stop = flag;
    }
    let hotwords = string_list_update(record, "hotwords", &current.hotwords)?;
    let hotwords_models = string_list_update(record, "hotwordsModels", &current.hotwords_models)?;
    let mut microphone = current.microphone.clone();
    if let Some(raw) = record.get("microphone") {
        microphone = match raw {
            Value::Null => None,
            Value::String(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
            _ => return Err(field_error("microphone", "expected a string or null")),
        };
    }
    let mut max_recording_seconds = current.max_recording_seconds;
    if let Some(raw) = record.get("maxRecordingSeconds") {
        max_recording_seconds = match raw {
            Value::Null => None,
            Value::Number(number) => {
                let value = number.as_f64().unwrap_or(f64::NAN);
                if value.is_finite() && value > 0.0 {
                    Some(value)
                } else {
                    return Err(field_error(
                        "maxRecordingSeconds",
                        "expected a positive number or null",
                    ));
                }
            }
            _ => {
                return Err(field_error(
                    "maxRecordingSeconds",
                    "expected a positive number or null",
                ));
            }
        };
    }
    Ok(ImeSettings {
        provider_id,
        language,
        trigger_mode,
        hotkey,
        auto_commit,
        queue_utterances,
        floating_mic_size,
        hud_enabled,
        floating_mic_position,
        hotwords_enabled,
        hotwords,
        hotwords_models,
        microphone,
        max_recording_seconds,
        vad_auto_stop,
    })
}

fn field_error(field: &str, message: &str) -> String {
    format!("invalid IME setting {field}: {message}")
}

fn parse_floating_mic_position(value: &Value) -> Result<Option<FloatingMicPosition>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let Some(record) = value.as_object() else {
        return Err(field_error(
            "floatingMicPosition",
            "expected { x, y } or null",
        ));
    };
    let x = record.get("x").and_then(Value::as_f64);
    let y = record.get("y").and_then(Value::as_f64);
    match (x, y) {
        (Some(x), Some(y)) if x.is_finite() && y.is_finite() => Ok(Some(FloatingMicPosition {
            x: round_i32(x),
            y: round_i32(y),
        })),
        _ => Err(field_error(
            "floatingMicPosition",
            "expected finite x and y numbers",
        )),
    }
}

fn round_i32(value: f64) -> i32 {
    let rounded = value.round();
    if rounded > f64::from(i32::MAX) {
        i32::MAX
    } else if rounded < f64::from(i32::MIN) {
        i32::MIN
    } else {
        rounded as i32
    }
}

fn string_list_update(
    record: &serde_json::Map<String, Value>,
    field: &str,
    fallback: &[String],
) -> Result<Vec<String>, String> {
    let Some(raw) = record.get(field) else {
        return Ok(fallback.to_vec());
    };
    let Some(items) = raw.as_array() else {
        return Err(field_error(field, "expected an array of strings"));
    };
    let mut terms = Vec::new();
    for item in items {
        let Some(text) = item.as_str() else {
            return Err(field_error(field, "expected only strings"));
        };
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            terms.push(trimmed.to_string());
        }
    }
    if terms.len() > HOTWORD_CONFIG_LIMIT {
        return Err(field_error(
            field,
            &format!("too many entries (max {HOTWORD_CONFIG_LIMIT})"),
        ));
    }
    Ok(terms)
}

/// Absolute path of the runtime record.
#[must_use]
pub fn settings_web_runtime_path(environment: &Environment, platform: PlatformId) -> PathBuf {
    if let Some(override_path) = env_trimmed(environment, "DSH_SPEECH_IME_SETTINGS_RUNTIME") {
        return PathBuf::from(override_path);
    }
    if platform == PlatformId::Windows {
        let base = env_trimmed(environment, "TEMP")
            .or_else(|| env_trimmed(environment, "TMP"))
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        return base.join("dsh-speech-ime-settings-web.json");
    }
    let directory = match env_trimmed(environment, "XDG_RUNTIME_DIR") {
        Some(runtime) => Path::new(&runtime).join("dsh-speech-ime"),
        None => std::env::temp_dir().join(format!("dsh-speech-ime-{}", uid_text())),
    };
    directory.join("settings-web.json")
}

fn uid_text() -> String {
    #[cfg(unix)]
    {
        #[allow(unsafe_code)]
        let uid = unsafe { libc::getuid() };
        uid.to_string()
    }
    #[cfg(not(unix))]
    {
        String::from("user")
    }
}

/// Read the latest running server record, if one exists.
pub async fn read_settings_web_runtime(
    environment: &Environment,
    platform: PlatformId,
) -> Option<SettingsWebRuntime> {
    let path = settings_web_runtime_path(environment, platform);
    let text = tokio::fs::read_to_string(path).await.ok()?;
    serde_json::from_str(&text).ok()
}

fn session_cookie_header(token: &str) -> String {
    format!("{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Strict; Path=/")
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let header = headers.get(header::COOKIE)?.to_str().ok()?;
    if header.is_empty() {
        return None;
    }
    for part in header.split(';') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        if key.trim() == name {
            return Some(value.trim().to_string());
        }
    }
    None
}

fn token_of(headers: &HeaderMap, query: &HashMap<String, String>) -> Option<String> {
    if let Some(value) = headers
        .get("x-dsh-settings-token")
        .and_then(|v| v.to_str().ok())
    {
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    if let Some(value) = query.get("token") {
        if !value.is_empty() {
            return Some(value.clone());
        }
    }
    cookie_value(headers, SESSION_COOKIE_NAME)
}

fn authorized(state: &WebState, headers: &HeaderMap, query: &HashMap<String, String>) -> bool {
    match token_of(headers, query) {
        Some(given) => constant_time_eq(&given, &state.token),
        None => false,
    }
}

fn base_response(status: StatusCode, content_type: &str, body: Body) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("text/plain; charset=utf-8")),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn json_response(status: StatusCode, value: &Value) -> Response {
    let text = serde_json::to_string(value).unwrap_or_else(|_| String::from("null"));
    let mut response = base_response(status, "application/json; charset=utf-8", Body::from(text));
    response.headers_mut().insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn text_response(status: StatusCode, text: &str) -> Response {
    base_response(
        status,
        "text/plain; charset=utf-8",
        Body::from(text.to_string()),
    )
}

fn asset_response(
    status: StatusCode,
    content_type: &str,
    bytes: &'static [u8],
    cookie: Option<&str>,
    nosniff: bool,
) -> Response {
    let mut response = base_response(status, content_type, Body::from(bytes));
    let headers = response.headers_mut();
    if nosniff {
        headers.insert(
            "x-content-type-options",
            HeaderValue::from_static("nosniff"),
        );
    }
    if let Some(cookie) = cookie {
        if let Ok(value) = HeaderValue::from_str(cookie) {
            headers.insert(header::SET_COOKIE, value);
        }
    }
    response
}

fn unauthorized_json() -> Response {
    json_response(
        StatusCode::UNAUTHORIZED,
        &json!({"error": "missing settings token"}),
    )
}

/// Options for a local settings server.
pub struct SettingsWebOptions {
    pub environment: Environment,
    pub controller: Arc<RemoteController>,
    pub ime_settings: Option<Arc<dyn ImeSettingsHooks>>,
    pub idle_ms: Option<u64>,
    pub platform: Option<PlatformId>,
}

/// Running settings server.
pub struct SettingsWebServer {
    state: Arc<WebState>,
    pub url: String,
    pub port: u16,
    pub token: String,
    shutdown: CancellationToken,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    idle_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    runtime_path: PathBuf,
    closed: tokio::sync::watch::Receiver<bool>,
}

impl SettingsWebServer {
    /// Issue a single-use browser launch URL (`/?code=...`) that exchanges for an HttpOnly cookie.
    #[must_use]
    pub fn create_launch_url(&self) -> String {
        let code = self.state.issue_launch_code();
        format!("http://127.0.0.1:{}/?code={code}", self.port)
    }

    /// Stop serving and remove the runtime record when it still belongs to this server.
    pub async fn close(&self) {
        self.shutdown.cancel();
        let task = lock_recover(&self.task).take();
        if let Some(task) = task {
            let _ = task.await;
        }
        let idle = lock_recover(&self.idle_task).take();
        if let Some(idle) = idle {
            idle.abort();
        }
        if let Some(runtime) =
            read_settings_web_runtime(&self.state.environment, self.state.platform).await
        {
            if runtime.token == self.token {
                let _ = tokio::fs::remove_file(&self.runtime_path).await;
            }
        }
    }

    /// Resolve once the server stopped listening.
    pub async fn wait_closed(&self) {
        let mut receiver = self.closed.clone();
        loop {
            if *receiver.borrow() {
                break;
            }
            if receiver.changed().await.is_err() {
                break;
            }
        }
    }
}

async fn read_locks_payload(data_root: Option<&Path>) -> Vec<Value> {
    let Some(data_root) = data_root else {
        return Vec::new();
    };
    let locks = match list_prepare_locks(data_root).await {
        Ok(locks) => locks,
        Err(_) => return Vec::new(),
    };
    locks
        .iter()
        .map(|lock| {
            let mut map = Map::new();
            map.insert(String::from("name"), json!(lock.name));
            map.insert(String::from("path"), json!(lock.path));
            if let Some(owner) = &lock.owner {
                let mut owner_map = Map::new();
                owner_map.insert(String::from("pid"), json!(owner.pid));
                owner_map.insert(String::from("host"), json!(owner.host));
                owner_map.insert(String::from("startedAt"), json!(owner.started_at));
                if let Some(purpose) = &owner.purpose {
                    owner_map.insert(String::from("purpose"), json!(purpose));
                }
                map.insert(String::from("owner"), Value::Object(owner_map));
            }
            map.insert(String::from("stale"), json!(lock.stale));
            if let Some(purpose) = &lock.purpose {
                map.insert(String::from("purpose"), json!(purpose));
            }
            Value::Object(map)
        })
        .collect()
}

async fn build_ime_view(state: &WebState) -> Result<Value, String> {
    let Some(hooks) = &state.ime else {
        return Ok(Value::Null);
    };
    let settings = hooks.read().await?;
    let detailed = hooks.provider_statuses().await;
    let microphones = match hooks.microphones().await {
        Some(list) => list,
        None => list_audio_input_devices(&state.environment, state.platform).await,
    };
    let locks = read_locks_payload(hooks.data_root().as_deref()).await;
    let diagnostics = hooks.diagnostics().await.unwrap_or(Value::Null);
    let providers = match detailed {
        Some(list) => serde_json::to_value(&list).map_err(|error| error.to_string())?,
        None => serde_json::to_value(hooks.providers()).map_err(|error| error.to_string())?,
    };
    let selected = hooks
        .selected_provider_id()
        .or_else(|| settings.provider_id.clone());
    let unavailable = hooks.unavailable_error();
    let conflict = if state.platform == PlatformId::Darwin {
        let symbolic = read_darwin_symbolic_hotkeys(&state.environment);
        darwin_system_hotkey_conflict(&settings.hotkey, symbolic.as_ref()).map(
            |conflict| json!({ "id": conflict.id, "name": conflict.name, "chord": conflict.chord }),
        )
    } else {
        None
    };
    Ok(json!({
        "settings": settings,
        "providers": providers,
        "selectedProviderId": selected,
        "unavailableError": unavailable,
        "microphones": microphones,
        "locks": locks,
        "diagnostics": diagnostics,
        "uiSpec": load_ime_ui_spec(),
        "path": hooks.config_path(),
        "platform": state.platform.as_str(),
        "hotkeyConflict": conflict,
    }))
}

fn parse_body_value(body: &Bytes) -> Result<Value, String> {
    let text = std::str::from_utf8(body).map_err(|error| error.to_string())?;
    serde_json::from_str::<Value>(text).map_err(|error| error.to_string())
}

fn settings_or_self(parsed: Value) -> Value {
    match parsed {
        Value::Object(mut map) => {
            if let Some(settings) = map.remove("settings") {
                settings
            } else {
                Value::Object(map)
            }
        }
        other => other,
    }
}

async fn handle_ping() -> Response {
    json_response(
        StatusCode::OK,
        &json!({"ok": true, "app": SETTINGS_WEB_APP}),
    )
}

async fn handle_not_found() -> Response {
    json_response(StatusCode::NOT_FOUND, &json!({"error": "not found"}))
}

async fn handle_index(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    if let Some(code) = query.get("code") {
        if !state.consume_launch_code(code) {
            return text_response(
                StatusCode::FORBIDDEN,
                "Launch link expired. Re-open settings from the IME menu.\n",
            );
        }
        let cookie = session_cookie_header(&state.token);
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::FOUND;
        let response_headers = response.headers_mut();
        response_headers.insert(header::LOCATION, HeaderValue::from_static("/"));
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response_headers.insert(header::SET_COOKIE, value);
        }
        response_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    }
    if !authorized(&state, &headers, &query) {
        return text_response(
            StatusCode::FORBIDDEN,
            "Open this page through the IME settings launcher.\n",
        );
    }
    let cookie = session_cookie_header(&state.token);
    asset_response(
        StatusCode::OK,
        "text/html; charset=utf-8",
        INDEX_HTML,
        Some(&cookie),
        true,
    )
}

async fn handle_app_js(State(state): State<Arc<WebState>>) -> Response {
    state.touch();
    asset_response(
        StatusCode::OK,
        "text/javascript; charset=utf-8",
        APP_JS,
        None,
        true,
    )
}

async fn handle_style_css(State(state): State<Arc<WebState>>) -> Response {
    state.touch();
    asset_response(
        StatusCode::OK,
        "text/css; charset=utf-8",
        STYLE_CSS,
        None,
        true,
    )
}

fn read_darwin_profile() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        ime_remote::platform::darwin::profile::read_profile()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

async fn handle_mobileconfig_inner(
    state: Arc<WebState>,
    headers: HeaderMap,
    query: HashMap<String, String>,
    head_only: bool,
) -> Response {
    state.touch();
    if state.platform != ProtocolPlatformId::Darwin {
        return text_response(
            StatusCode::NOT_FOUND,
            "this configuration profile is only available on macOS",
        );
    }
    if !authorized(&state, &headers, &query) {
        return text_response(StatusCode::UNAUTHORIZED, "missing settings authorization");
    }
    match read_darwin_profile() {
        Some(text) => {
            let body = if head_only {
                Body::empty()
            } else {
                Body::from(text)
            };
            let mut response =
                base_response(StatusCode::OK, "application/x-apple-aspen-config", body);
            response.headers_mut().insert(
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static(
                    "attachment; filename=\"g9n9n-remote-bluetooth-logging.mobileconfig\"",
                ),
            );
            response
        }
        None => text_response(
            StatusCode::NOT_FOUND,
            "this build does not ship the configuration profile",
        ),
    }
}

async fn handle_mobileconfig(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    handle_mobileconfig_inner(state, headers, query, false).await
}

async fn handle_mobileconfig_head(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    handle_mobileconfig_inner(state, headers, query, true).await
}

async fn handle_launch_code(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    let code = state.issue_launch_code();
    json_response(
        StatusCode::OK,
        &json!({
            "code": code,
            "url": format!("http://127.0.0.1:{}/?code={code}", state.port),
        }),
    )
}

async fn handle_state(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    let described = state.controller.describe(false).await;
    json_response(
        StatusCode::OK,
        &serde_json::to_value(&described).unwrap_or(Value::Null),
    )
}

async fn handle_remote(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    state.touch();
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    let parsed = match parse_body_value(&body) {
        Ok(value) => value,
        Err(error) => return json_response(StatusCode::BAD_REQUEST, &json!({"error": error})),
    };
    let value = settings_or_self(parsed);
    match state.controller.update_settings(&value).await {
        Ok(described) => json_response(
            StatusCode::OK,
            &serde_json::to_value(&described).unwrap_or(Value::Null),
        ),
        Err(error) => json_response(StatusCode::BAD_REQUEST, &json!({"error": error})),
    }
}

async fn handle_refresh(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    let described = state.controller.describe(true).await;
    json_response(
        StatusCode::OK,
        &serde_json::to_value(&described).unwrap_or(Value::Null),
    )
}

async fn handle_ime_get(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    if state.ime.is_none() {
        return handle_not_found().await;
    }
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    match build_ime_view(&state).await {
        Ok(view) => json_response(StatusCode::OK, &view),
        Err(error) => json_response(StatusCode::INTERNAL_SERVER_ERROR, &json!({"error": error})),
    }
}

async fn handle_ime_post(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    state.touch();
    let Some(hooks) = state.ime.clone() else {
        return handle_not_found().await;
    };
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    let parsed = match parse_body_value(&body) {
        Ok(value) => value,
        Err(error) => return json_response(StatusCode::BAD_REQUEST, &json!({"error": error})),
    };
    let value = settings_or_self(parsed);
    let current = match hooks.read().await {
        Ok(settings) => settings,
        Err(error) => return json_response(StatusCode::BAD_REQUEST, &json!({"error": error})),
    };
    let providers = hooks.providers();
    let next =
        match normalize_ime_settings_update(&value, &current, Some(&providers), state.platform) {
            Ok(next) => next,
            Err(error) => return json_response(StatusCode::BAD_REQUEST, &json!({"error": error})),
        };
    if let Err(error) = hooks.save(next).await {
        return json_response(StatusCode::BAD_REQUEST, &json!({"error": error}));
    }
    match build_ime_view(&state).await {
        Ok(view) => json_response(StatusCode::OK, &view),
        Err(error) => json_response(StatusCode::BAD_REQUEST, &json!({"error": error})),
    }
}

async fn handle_prepare(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    state.touch();
    let Some(hooks) = state.ime.clone() else {
        return handle_not_found().await;
    };
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    if !hooks.supports_prepare() {
        return json_response(
            StatusCode::NOT_IMPLEMENTED,
            &json!({"error": "model preparation is unavailable in this mode"}),
        );
    }
    let text = match std::str::from_utf8(&body) {
        Ok(text) => text,
        Err(error) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"error": error.to_string()}),
            );
        }
    };
    let parsed: Value = if text.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str::<Value>(text) {
            Ok(value) => value,
            Err(error) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({"error": error.to_string()}),
                );
            }
        }
    };
    let provider_id = parsed
        .get("providerId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let Err(error) = hooks.prepare(provider_id).await {
        return json_response(StatusCode::BAD_REQUEST, &json!({"error": error}));
    }
    match build_ime_view(&state).await {
        Ok(view) => json_response(StatusCode::OK, &json!({"ok": true, "ime": view})),
        Err(error) => json_response(StatusCode::BAD_REQUEST, &json!({"error": error})),
    }
}

async fn handle_cancel_prepare(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    let Some(hooks) = state.ime.clone() else {
        return handle_not_found().await;
    };
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    if !hooks.supports_cancel_prepare() {
        return json_response(
            StatusCode::NOT_IMPLEMENTED,
            &json!({"error": "preparation cancellation is unavailable in this mode"}),
        );
    }
    if let Err(error) = hooks.cancel_prepare().await {
        return json_response(StatusCode::BAD_REQUEST, &json!({"error": error}));
    }
    match build_ime_view(&state).await {
        Ok(view) => json_response(StatusCode::OK, &json!({"ok": true, "ime": view})),
        Err(error) => json_response(StatusCode::BAD_REQUEST, &json!({"error": error})),
    }
}

async fn handle_reset_mic_position(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    let Some(hooks) = state.ime.clone() else {
        return handle_not_found().await;
    };
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    if hooks.supports_reset_mic_position() {
        if let Err(error) = hooks.reset_mic_position().await {
            return json_response(StatusCode::BAD_REQUEST, &json!({"error": error}));
        }
    } else {
        let current = match hooks.read().await {
            Ok(settings) => settings,
            Err(error) => return json_response(StatusCode::BAD_REQUEST, &json!({"error": error})),
        };
        let next = ImeSettings {
            floating_mic_position: None,
            ..current
        };
        if let Err(error) = hooks.save(next).await {
            return json_response(StatusCode::BAD_REQUEST, &json!({"error": error}));
        }
    }
    match build_ime_view(&state).await {
        Ok(view) => json_response(StatusCode::OK, &view),
        Err(error) => json_response(StatusCode::BAD_REQUEST, &json!({"error": error})),
    }
}

async fn handle_locks(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    let Some(hooks) = state.ime.clone() else {
        return handle_not_found().await;
    };
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    let locks = read_locks_payload(hooks.data_root().as_deref()).await;
    json_response(StatusCode::OK, &json!({"locks": locks}))
}

async fn handle_locks_clear(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    state.touch();
    let Some(hooks) = state.ime.clone() else {
        return handle_not_found().await;
    };
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    let Some(data_root) = hooks.data_root() else {
        return json_response(
            StatusCode::NOT_IMPLEMENTED,
            &json!({"error": "data root is unavailable"}),
        );
    };
    let parsed = match parse_body_value(&body) {
        Ok(value) => value,
        Err(error) => return json_response(StatusCode::BAD_REQUEST, &json!({"error": error})),
    };
    let name = parsed
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let confirm_name = parsed
        .get("confirmName")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let confirmed = parsed.get("confirmed") == Some(&Value::Bool(true));
    if name.is_empty() || !confirmed || confirm_name != name {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error": "clearing a preparation lock requires double confirmation with matching lock name"
            }),
        );
    }
    let removed = match clear_prepare_lock(&data_root, name).await {
        Ok(removed) => removed,
        Err(error) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"error": error.to_string()}),
            );
        }
    };
    let locks = read_locks_payload(Some(&data_root)).await;
    json_response(
        StatusCode::OK,
        &json!({"ok": true, "removed": removed, "locks": locks}),
    )
}

async fn handle_ui_spec(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    json_response(StatusCode::OK, &load_ime_ui_spec())
}

async fn handle_status(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    let remote =
        serde_json::to_value(state.controller.describe(false).await).unwrap_or(Value::Null);
    let ime = if state.ime.is_some() {
        build_ime_view(&state).await.ok()
    } else {
        None
    };
    json_response(StatusCode::OK, &json!({"remote": remote, "ime": ime}))
}

async fn handle_remote_config_get(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    let settings = state.controller.current_settings();
    json_response(
        StatusCode::OK,
        &serde_json::to_value(&settings).unwrap_or(Value::Null),
    )
}

async fn handle_microphones(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    let override_list = match &state.ime {
        Some(hooks) => hooks.microphones().await,
        None => None,
    };
    let devices = match override_list {
        Some(list) => list,
        None => list_audio_input_devices(&state.environment, state.platform).await,
    };
    json_response(StatusCode::OK, &json!({"microphones": devices}))
}

fn recorder_availability(environment: &Environment, platform: PlatformId) -> Value {
    match platform {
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

/// Build the diagnostics block shown by the settings page.
#[must_use]
pub fn build_diagnostics(
    environment: &Environment,
    data_root: &Path,
    helper_connected: bool,
) -> Value {
    let platform = speech_platform::current_platform_id();
    let shared_config = speech_protocol::shared_config_path(data_root);
    json!({
        "platform": platform.as_str(),
        "dataRoot": data_root,
        "sharedConfig": shared_config,
        "sharedConfigExists": shared_config.exists(),
        "recorders": recorder_availability(environment, platform),
        "helperConnected": helper_connected,
    })
}

fn default_diagnostics(state: &WebState, helper_connected: bool) -> Value {
    let data_root = state
        .ime
        .as_ref()
        .and_then(|hooks| hooks.data_root())
        .unwrap_or_else(speech_protocol::default_data_root);
    let shared_config = speech_protocol::shared_config_path(&data_root);
    json!({
        "platform": state.platform.as_str(),
        "dataRoot": data_root,
        "sharedConfig": shared_config,
        "sharedConfigExists": shared_config.exists(),
        "recorders": recorder_availability(&state.environment, state.platform),
        "helperConnected": helper_connected,
    })
}

async fn handle_system_status(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    let override_value = match &state.ime {
        Some(hooks) => hooks.diagnostics().await,
        None => None,
    };
    let value = override_value.unwrap_or_else(|| default_diagnostics(&state, false));
    json_response(StatusCode::OK, &value)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn shell_open_target(target: &str) -> Result<(), String> {
    use std::ffi::c_void;

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            window: *mut c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> isize;
    }

    let wide = |text: &str| -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    };
    let operation = wide("open");
    let file = wide(target);
    // SAFETY: both wide strings are null-terminated and outlive this call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    if result > 32 {
        Ok(())
    } else {
        Err(format!(
            "ShellExecuteW could not open the target (code {result})"
        ))
    }
}

#[cfg(not(windows))]
fn shell_open_target(_target: &str) -> Result<(), String> {
    Err(String::from(
        "opening a Windows target is only available on Windows",
    ))
}

async fn open_target(
    target: &str,
    environment: &Environment,
    platform: PlatformId,
) -> Result<(), String> {
    if platform == PlatformId::Windows {
        return shell_open_target(target);
    }
    let mut command = if platform == PlatformId::Darwin {
        let mut command = hidden_tokio_command("open");
        command.arg(target);
        command
    } else {
        let mut command = hidden_tokio_command("xdg-open");
        command.arg(target);
        command
    };
    command
        .env_clear()
        .envs(environment)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

/// Launch the page in the platform's browser safely (no cmd.exe metacharacter parsing on Windows).
pub async fn open_in_browser(
    url: &str,
    environment: &Environment,
    platform: PlatformId,
) -> Result<(), String> {
    open_target(url, environment, platform).await
}

async fn handle_open_config_dir(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.touch();
    if !authorized(&state, &headers, &query) {
        return unauthorized_json();
    }
    let config_path = match &state.ime {
        Some(hooks) => hooks.config_path(),
        None => state.default_config_path.clone(),
    };
    let directory = Path::new(&config_path)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let _ = tokio::fs::create_dir_all(&directory).await;
    match open_target(
        &directory.to_string_lossy(),
        &state.environment,
        state.platform,
    )
    .await
    {
        Ok(()) => json_response(
            StatusCode::OK,
            &json!({"ok": true, "path": directory.to_string_lossy()}),
        ),
        Err(error) => json_response(StatusCode::INTERNAL_SERVER_ERROR, &json!({"error": error})),
    }
}

fn build_router(state: Arc<WebState>) -> Router {
    Router::new()
        .route("/", get(handle_index))
        .route("/index.html", get(handle_index))
        .route("/app.js", get(handle_app_js))
        .route("/style.css", get(handle_style_css))
        .route(
            "/g9n9n-remote/bluetooth-logging.mobileconfig",
            get(handle_mobileconfig).head(handle_mobileconfig_head),
        )
        .route("/api/ping", get(handle_ping))
        .route("/api/launch-code", post(handle_launch_code))
        .route("/api/state", get(handle_state))
        .route("/api/remote", post(handle_remote))
        .route("/api/refresh", post(handle_refresh))
        .route(
            "/api/ime-settings",
            get(handle_ime_get).post(handle_ime_post),
        )
        .route("/api/prepare", post(handle_prepare))
        .route("/api/cancel-prepare", post(handle_cancel_prepare))
        .route("/api/cancel", post(handle_cancel_prepare))
        .route("/api/reset-mic-position", post(handle_reset_mic_position))
        .route("/api/locks", get(handle_locks))
        .route("/api/locks/clear", post(handle_locks_clear))
        .route("/api/ui-spec", get(handle_ui_spec))
        .route("/api/status", get(handle_status))
        .route(
            "/api/remote-config",
            get(handle_remote_config_get).post(handle_remote),
        )
        .route("/api/microphones", get(handle_microphones))
        .route("/api/system-status", get(handle_system_status))
        .route("/api/open-config-dir", post(handle_open_config_dir))
        .route(
            "/api/darwin-profile",
            get(handle_mobileconfig).head(handle_mobileconfig_head),
        )
        .layer(tower_http::limit::RequestBodyLimitLayer::new(
            MAX_BODY_BYTES,
        ))
        .method_not_allowed_fallback(handle_not_found)
        .fallback(handle_not_found)
        .with_state(state)
}

/// Start serving the unified IME and remote settings center.
pub async fn start_settings_web_server(
    options: SettingsWebOptions,
) -> Result<Arc<SettingsWebServer>, String> {
    let platform = options
        .platform
        .unwrap_or_else(speech_platform::current_platform_id);
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|error| error.to_string())?;
    let address = listener.local_addr().map_err(|error| error.to_string())?;
    if !address.ip().is_loopback() {
        return Err(String::from(
            "the settings server did not bind a loopback port",
        ));
    }
    let port = address.port();
    let token = speech_protocol::random_hex(24).map_err(|error| error.to_string())?;
    let runtime_path = settings_web_runtime_path(&options.environment, platform);
    let shutdown = CancellationToken::new();
    let (closed_tx, closed_rx) = tokio::sync::watch::channel(false);
    let default_config_path = ime_config_path(&options.environment)
        .to_string_lossy()
        .into_owned();
    let state = Arc::new(WebState {
        token: token.clone(),
        launch_codes: Mutex::new(HashMap::new()),
        controller: options.controller,
        ime: options.ime_settings,
        environment: options.environment,
        platform,
        port,
        last_activity: Mutex::new(Instant::now()),
        shutdown: shutdown.clone(),
        closed_tx,
        default_config_path,
    });
    let router = build_router(Arc::clone(&state));
    let shutdown_for_task = shutdown.clone();
    let state_for_task = Arc::clone(&state);
    let task = tokio::spawn(async move {
        let server = axum::serve(listener, router).with_graceful_shutdown(async move {
            shutdown_for_task.cancelled().await;
        });
        let _ = server.await;
        let _ = state_for_task.closed_tx.send(true);
    });
    let url = format!("http://127.0.0.1:{port}/?token={token}");
    let record = SettingsWebRuntime {
        url: url.clone(),
        port,
        token: token.clone(),
        pid: std::process::id(),
        started_at: iso8601_now(),
    };
    speech_protocol::write_json_atomic(&runtime_path, &record)
        .await
        .map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ =
            tokio::fs::set_permissions(&runtime_path, std::fs::Permissions::from_mode(0o600)).await;
    }
    let idle_task = match options.idle_ms {
        Some(idle_ms) if idle_ms > 0 => {
            let state_for_idle = Arc::clone(&state);
            let interval = (idle_ms / 3).clamp(1_000, 30_000);
            Some(tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(interval)).await;
                    if state_for_idle.shutdown.is_cancelled() {
                        break;
                    }
                    let idle = lock_recover(&state_for_idle.last_activity).elapsed();
                    if idle > Duration::from_millis(idle_ms) {
                        state_for_idle.shutdown.cancel();
                        break;
                    }
                }
            }))
        }
        _ => None,
    };
    Ok(Arc::new(SettingsWebServer {
        state,
        url,
        port,
        token,
        shutdown,
        task: Mutex::new(Some(task)),
        idle_task: Mutex::new(idle_task),
        runtime_path,
        closed: closed_rx,
    }))
}

fn iso8601_now() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = now.as_secs();
    let millis = now.subsec_millis();
    let days = (seconds / 86_400) as i64;
    let secs_of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (year + if month <= 2 { 1 } else { 0 }, month, day)
}

async fn http_request_inner(
    port: u16,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: Option<&str>,
) -> Option<(u16, String)> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .ok()?;
    let body_text = body.unwrap_or("");
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (name, value) in extra_headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if body.is_some() || method == "POST" {
        request.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body_text.len()
        ));
    }
    request.push_str("\r\n");
    request.push_str(body_text);
    stream.write_all(request.as_bytes()).await.ok()?;
    stream.flush().await.ok()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.ok()?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n")?;
    let status = head
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()?;
    Some((status, body.to_string()))
}

async fn http_request(
    port: u16,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: Option<&str>,
    timeout_ms: u64,
) -> Option<(u16, String)> {
    tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        http_request_inner(port, method, path, extra_headers, body),
    )
    .await
    .ok()
    .flatten()
}

/// Ask a running settings server for a single-use `?code=` launch URL.
pub async fn launch_url_for_runtime(runtime: &SettingsWebRuntime) -> String {
    let headers = [("x-dsh-settings-token", runtime.token.as_str())];
    if let Some((status, body)) = http_request(
        runtime.port,
        "POST",
        "/api/launch-code",
        &headers,
        Some(""),
        1_500,
    )
    .await
    {
        if (200..300).contains(&status) {
            if let Ok(parsed) = serde_json::from_str::<Value>(&body) {
                if let Some(url) = parsed.get("url").and_then(Value::as_str) {
                    if !url.is_empty() {
                        return url.to_string();
                    }
                }
            }
        }
    }
    runtime.url.clone()
}

/// Ask a recorded server whether it is ours and still alive.
pub async fn ping_settings_web(runtime: &SettingsWebRuntime) -> bool {
    match http_request(runtime.port, "GET", "/api/ping", &[], None, 1_000).await {
        Some((200, body)) => serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|value| {
                value
                    .get("app")
                    .and_then(Value::as_str)
                    .map(|app| app == SETTINGS_WEB_APP)
            })
            .unwrap_or(false),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_remote::actions::executor::RemoteImeActions;
    use ime_remote::controller::{RemoteController, RemoteControllerOptions};
    use std::collections::BTreeMap;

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

    struct FakeHooks {
        settings: Mutex<ImeSettings>,
        data_root: PathBuf,
        config_path: PathBuf,
    }

    #[async_trait::async_trait]
    impl ImeSettingsHooks for FakeHooks {
        fn config_path(&self) -> String {
            self.config_path.to_string_lossy().into_owned()
        }
        fn data_root(&self) -> Option<PathBuf> {
            Some(self.data_root.clone())
        }
        async fn read(&self) -> Result<ImeSettings, String> {
            Ok(lock_recover(&self.settings).clone())
        }
        fn providers(&self) -> Vec<ProviderOption> {
            Vec::new()
        }
        async fn save(&self, settings: ImeSettings) -> Result<ImeSettings, String> {
            *lock_recover(&self.settings) = settings.clone();
            Ok(settings)
        }
    }

    fn fake_controller(environment: Environment) -> Arc<RemoteController> {
        let options =
            RemoteControllerOptions::new(Arc::new(NoImeActions), "linux", environment, false);
        Arc::new(RemoteController::new(options))
    }

    #[tokio::test]
    async fn requires_double_confirmation_and_exchanges_the_launch_code_once() {
        let directory = std::env::temp_dir().join(format!(
            "dsh-t07-web-{}-{}",
            std::process::id(),
            speech_protocol::random_hex(4).unwrap_or_default()
        ));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let data_root = directory.join("data");
        let locks_dir = data_root.join("locks");
        std::fs::create_dir_all(&locks_dir).expect("locks dir");
        let lock_record = json!({
            "pid": 2_147_483_600u64,
            "host": "other-host",
            "startedAt": 1_700_000_000_000u64,
            "token": "dead",
            "purpose": "probe lock",
        });
        std::fs::write(
            locks_dir.join("held.lock"),
            serde_json::to_string(&lock_record).expect("serialize lock"),
        )
        .expect("write lock");
        let mut environment = Environment::new();
        environment.insert(
            String::from("DSH_SPEECH_IME_SETTINGS_RUNTIME"),
            directory
                .join("runtime.json")
                .to_string_lossy()
                .into_owned(),
        );
        let hooks = Arc::new(FakeHooks {
            settings: Mutex::new(ImeSettings::default()),
            data_root: data_root.clone(),
            config_path: directory.join("ime-config.json"),
        });
        let server = start_settings_web_server(SettingsWebOptions {
            environment,
            controller: fake_controller(Environment::new()),
            ime_settings: Some(hooks),
            idle_ms: None,
            platform: Some(PlatformId::Linux),
        })
        .await
        .expect("start settings server");
        let launch_url = server.create_launch_url();
        let path = launch_url
            .split_once("/?")
            .map(|(_, query)| format!("/?{query}"))
            .expect("launch query");
        let exchange = http_request(server.port, "GET", &path, &[], None, 2_000)
            .await
            .expect("exchange response");
        assert_eq!(exchange.0, 302);
        let replay = http_request(server.port, "GET", &path, &[], None, 2_000)
            .await
            .expect("replay response");
        assert_eq!(replay.0, 403);
        let headers = [("x-dsh-settings-token", server.token.as_str())];
        let locks = http_request(server.port, "GET", "/api/locks", &headers, None, 2_000)
            .await
            .expect("locks response");
        assert_eq!(locks.0, 200);
        let parsed: Value = serde_json::from_str(&locks.1).expect("locks json");
        assert_eq!(parsed["locks"][0]["name"].as_str(), Some("held"));
        let bad_body = json!({"name": "held", "confirmed": false, "confirmName": "held"});
        let bad = http_request(
            server.port,
            "POST",
            "/api/locks/clear",
            &headers,
            Some(&bad_body.to_string()),
            2_000,
        )
        .await
        .expect("bad clear response");
        assert_eq!(bad.0, 400);
        let wrong_name = json!({"name": "held", "confirmed": true, "confirmName": "wrong"});
        let bad2 = http_request(
            server.port,
            "POST",
            "/api/locks/clear",
            &headers,
            Some(&wrong_name.to_string()),
            2_000,
        )
        .await
        .expect("wrong name response");
        assert_eq!(bad2.0, 400);
        assert_eq!(
            list_prepare_locks(&data_root)
                .await
                .map(|locks| locks.len())
                .unwrap_or(0),
            1
        );
        let ok_body = json!({"name": "held", "confirmed": true, "confirmName": "held"});
        let ok = http_request(
            server.port,
            "POST",
            "/api/locks/clear",
            &headers,
            Some(&ok_body.to_string()),
            2_000,
        )
        .await
        .expect("clear response");
        assert_eq!(ok.0, 200);
        assert_eq!(
            list_prepare_locks(&data_root)
                .await
                .map(|locks| locks.len())
                .unwrap_or(1),
            0
        );
        server.close().await;
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn validates_partial_settings_updates() {
        let current = ImeSettings::default();
        let providers = vec![ProviderOption {
            id: String::from("multi-xasr"),
            name: String::from("X-ASR"),
        }];
        let next = normalize_ime_settings_update(
            &json!({"hotkey": "Ctrl+Shift+Space", "floatingMicSize": 42, "autoCommit": false}),
            &current,
            Some(&providers),
            PlatformId::Linux,
        )
        .expect("valid update");
        assert_eq!(next.hotkey, "Ctrl+Shift+Space");
        assert_eq!(next.floating_mic_size, 42);
        assert!(!next.auto_commit);
        assert_eq!(next.language, "auto");
        assert!(normalize_ime_settings_update(
            &json!({"floatingMicSize": 99}),
            &current,
            Some(&providers),
            PlatformId::Linux,
        )
        .is_err());
        assert!(normalize_ime_settings_update(
            &json!({"providerId": "unknown"}),
            &current,
            Some(&providers),
            PlatformId::Linux,
        )
        .is_err());
        assert!(normalize_ime_settings_update(
            &json!({"hotkey": "NotAKey"}),
            &current,
            Some(&providers),
            PlatformId::Linux,
        )
        .is_err());
        let _ = BTreeMap::<String, String>::new();
    }

    #[test]
    fn validates_queue_utterances_updates() {
        let current = ImeSettings::default();
        let providers = vec![ProviderOption {
            id: String::from("multi-xasr"),
            name: String::from("X-ASR"),
        }];
        let disabled = normalize_ime_settings_update(
            &json!({"queueUtterances": false}),
            &current,
            Some(&providers),
            PlatformId::Linux,
        )
        .expect("valid queue update");
        assert!(!disabled.queue_utterances);
        assert!(
            normalize_ime_settings_update(
                &json!({"queueUtterances": "no"}),
                &current,
                Some(&providers),
                PlatformId::Linux,
            )
            .is_err()
        );
    }
}
