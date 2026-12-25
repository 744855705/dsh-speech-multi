use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use tokio::sync::Semaphore;

use ime_remote::actions::executor::{
    RemoteActionExecutor, RemoteActionExecutorOptions, RemoteImeActions, RepeatConfig,
};
use ime_remote::actions::{KeyboardPlatform, Launcher, PlatformActions};
use ime_remote::config::{
    default_remote_settings, normalize_remote_settings, read_remote_settings_for,
    remote_config_path, validate_remote_settings, write_remote_settings_for, RemoteAction,
    RemoteImeCommand, RemoteKeyBinding, RemoteMediaAction, RemoteSettings,
};
use ime_remote::controller::{
    RemoteController, RemoteControllerOptions, RemoteControllerState, RemoteVoiceSink,
};
use ime_remote::device_assignment::frame_belongs_to;
use ime_remote::key_source::KeySource;
use ime_remote::keys::{EdgeKind, RemoteKey};
use ime_remote::link::end_signal::EndSignal;
use ime_remote::link::frame_dedupe::{create_frame_dedupe, FrameDedupe};
use ime_remote::platform::{
    ready, AccessOptions, AccessState, Backend, KeyHandlers, KeyTransport, ListOptions, Remote,
    RemoteFrameSource, VoiceHandlers, VoiceTransport,
};
use ime_remote::voice_episodes::{EpisodeEnd, EpisodeSink, FinishedEpisode, VoiceEpisodes};
use ime_remote::voice_firmware::{
    profile_for_firmware, read_firmware_profile, resolve_firmware_profile, REFERENCE_FIRMWARE,
};
use ime_remote::voice_session::{MicMode, SessionHooks, TransportOpener, VoiceSession};
use ime_remote::wav::decode_wav;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

async fn wait_for<T, F>(mut check: F, label: &str) -> T
where
    F: FnMut() -> Option<T>,
{
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(value) = check() {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timeout waiting for {label}"))
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("ime-remote-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn config_env(path: &Path) -> HashMap<String, String> {
    HashMap::from([(
        "DSH_SPEECH_IME_REMOTE_CONFIG".to_string(),
        path.to_string_lossy().to_string(),
    )])
}

#[test]
fn default_settings_are_disabled_and_manual() {
    let settings = default_remote_settings();
    assert_eq!(settings.schema_version, 1);
    assert!(!settings.enabled);
    assert_eq!(settings.address, None);
    assert!(settings.keys.is_empty());
}

#[test]
fn strict_validation_accepts_all_action_kinds() {
    let value = json!({
        "schemaVersion": 1,
        "enabled": true,
        "address": "aa-bb-cc-dd-ee-ff",
        "keys": {
            "power": { "takeover": true, "action": { "kind": "launch", "target": "  app  " } },
            "ok": { "takeover": true, "action": { "kind": "shortcut", "chord": "Ctrl+Shift+Space" } },
            "home": { "takeover": true, "action": { "kind": "ime", "command": "toggle-dictation" } },
            "mute": { "takeover": true, "action": { "kind": "command", "command": " echo hi " } },
            "volume_up": { "takeover": true, "action": { "kind": "media", "media": "volume-up" } },
            "up": { "takeover": false }
        }
    });
    let settings = validate_remote_settings(&value).expect("valid settings");
    assert!(settings.enabled);
    assert_eq!(settings.address.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
    assert_eq!(
        settings
            .keys
            .get(&RemoteKey::Power)
            .and_then(|binding| binding.action.clone()),
        Some(RemoteAction::Launch {
            target: "app".to_string()
        })
    );
    assert_eq!(
        settings
            .keys
            .get(&RemoteKey::Ok)
            .and_then(|binding| binding.action.clone()),
        Some(RemoteAction::Shortcut {
            chord: "Ctrl+Shift+Space".to_string()
        })
    );
    assert_eq!(
        settings
            .keys
            .get(&RemoteKey::Home)
            .and_then(|binding| binding.action.clone()),
        Some(RemoteAction::Ime {
            command: RemoteImeCommand::ToggleDictation
        })
    );
    assert_eq!(
        settings
            .keys
            .get(&RemoteKey::Mute)
            .and_then(|binding| binding.action.clone()),
        Some(RemoteAction::Command {
            command: "echo hi".to_string()
        })
    );
    assert_eq!(
        settings
            .keys
            .get(&RemoteKey::VolumeUp)
            .and_then(|binding| binding.action.clone()),
        Some(RemoteAction::Media {
            media: RemoteMediaAction::VolumeUp
        })
    );
    assert_eq!(settings.keys.get(&RemoteKey::Up), None);
}

#[test]
fn strict_validation_rejects_unknown_keys_and_bad_actions() {
    let base = |keys: serde_json::Value| json!({ "schemaVersion": 1, "enabled": false, "address": null, "keys": keys });
    assert!(validate_remote_settings(&json!({"schemaVersion": 2, "enabled": false})).is_err());
    assert!(validate_remote_settings(&json!({"schemaVersion": 1})).is_err());
    assert!(validate_remote_settings(
        &json!({"schemaVersion": 1, "enabled": false, "address": "zz"})
    )
    .is_err());
    assert!(validate_remote_settings(&base(
        json!({"wat": {"takeover": true, "action": {"kind": "media", "media": "mute"}}})
    ))
    .is_err());
    assert!(validate_remote_settings(&base(json!({"ok": {"takeover": true}}))).is_err());
    assert!(validate_remote_settings(&base(
        json!({"ok": {"takeover": true, "action": {"kind": "shortcut", "chord": "Nope"}}})
    ))
    .is_err());
    assert!(validate_remote_settings(&base(
        json!({"ok": {"takeover": true, "action": {"kind": "ime", "command": "explode"}}})
    ))
    .is_err());
    assert!(validate_remote_settings(&base(
        json!({"ok": {"takeover": true, "action": {"kind": "command", "command": "   "}}})
    ))
    .is_err());
    assert!(validate_remote_settings(&base(
        json!({"ok": {"takeover": true, "action": {"kind": "media", "media": "loop"}}})
    ))
    .is_err());
    assert!(validate_remote_settings(&base(
        json!({"ok": {"takeover": "yes", "action": {"kind": "media", "media": "mute"}}})
    ))
    .is_err());
}

#[test]
fn tolerant_normalization_ignores_bad_entries() {
    let value = json!({
        "schemaVersion": 1,
        "enabled": true,
        "address": "aabbccddeeff",
        "keys": {
            "ok": { "takeover": true, "action": { "kind": "media", "media": "mute" } },
            "power": { "takeover": true },
            "home": { "takeover": true, "action": { "kind": "unknown" } },
            "bogus": { "takeover": true, "action": { "kind": "media", "media": "mute" } }
        }
    });
    let settings = normalize_remote_settings(&value, false).expect("tolerant");
    assert_eq!(settings.address.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
    assert!(settings.keys.contains_key(&RemoteKey::Ok));
    assert_eq!(settings.keys.len(), 1);
    let bad_schema =
        normalize_remote_settings(&json!({"schemaVersion": 9, "enabled": true}), false)
            .expect("schema fallback");
    assert!(!bad_schema.enabled);
    assert_eq!(bad_schema.address, None);
    let not_object = normalize_remote_settings(&json!([]), false).expect("object fallback");
    assert!(!not_object.enabled);
}

#[test]
fn config_paths_resolve_per_platform() {
    let env = HashMap::from([
        ("HOME".to_string(), "/home/u".to_string()),
        ("XDG_CONFIG_HOME".to_string(), "/home/u/xdg".to_string()),
        (
            "APPDATA".to_string(),
            "C:/Users/u/AppData/Roaming".to_string(),
        ),
        (
            "DSH_SPEECH_IME_APP_SUPPORT".to_string(),
            "/Users/u/AppSupport".to_string(),
        ),
    ]);
    assert_eq!(
        remote_config_path(&env, "linux"),
        PathBuf::from("/home/u/xdg/dsh-speech-ime/remote.json")
    );
    let linux_default = HashMap::from([("HOME".to_string(), "/home/u".to_string())]);
    assert_eq!(
        remote_config_path(&linux_default, "linux"),
        PathBuf::from("/home/u/.config/dsh-speech-ime/remote.json")
    );
    assert_eq!(
        remote_config_path(&env, "win32"),
        PathBuf::from("C:/Users/u/AppData/Roaming/dsh-speech-ime/remote.json")
    );
    assert_eq!(
        remote_config_path(&env, "darwin"),
        PathBuf::from("/Users/u/AppSupport/dsh-speech-ime/remote.json")
    );
    let darwin_default = HashMap::from([("HOME".to_string(), "/Users/u".to_string())]);
    assert_eq!(
        remote_config_path(&darwin_default, "darwin"),
        PathBuf::from("/Users/u/Library/Application Support/dsh-speech-ime/remote.json")
    );
    let win_default = HashMap::from([("USERPROFILE".to_string(), "C:/Users/u".to_string())]);
    assert_eq!(
        remote_config_path(&win_default, "win32"),
        PathBuf::from("C:/Users/u/AppData/Roaming/dsh-speech-ime/remote.json")
    );
    let overridden = HashMap::from([(
        "DSH_SPEECH_IME_REMOTE_CONFIG".to_string(),
        " /tmp/remote.json ".to_string(),
    )]);
    assert_eq!(
        remote_config_path(&overridden, "linux"),
        PathBuf::from("/tmp/remote.json")
    );
}

#[tokio::test]
async fn settings_read_write_roundtrip_and_tolerant_read() {
    let temp = TempDir::new("config");
    let path = temp.path.join("remote.json");
    let env = config_env(&path);
    let missing = read_remote_settings_for(&env, "linux")
        .await
        .expect("missing defaults");
    assert_eq!(missing, default_remote_settings());
    let mut keys = BTreeMap::new();
    keys.insert(
        RemoteKey::Ok,
        RemoteKeyBinding {
            takeover: true,
            action: Some(RemoteAction::Media {
                media: RemoteMediaAction::PlayPause,
            }),
        },
    );
    let settings = RemoteSettings {
        schema_version: 1,
        enabled: true,
        address: Some("AA:BB:CC:DD:EE:FF".to_string()),
        keys,
    };
    write_remote_settings_for(&settings, &env, "linux")
        .await
        .expect("write");
    let loaded = read_remote_settings_for(&env, "linux").await.expect("load");
    assert_eq!(loaded, settings);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    let hand_edited = json!({
        "schemaVersion": 1,
        "enabled": true,
        "address": "AABBCCDDEEFF",
        "keys": {
            "ok": { "takeover": true, "action": { "kind": "media", "media": "mute" } },
            "broken": { "takeover": "yes" }
        }
    });
    std::fs::write(&path, serde_json::to_string(&hand_edited).expect("json"))
        .expect("write edited");
    let tolerant = read_remote_settings_for(&env, "linux")
        .await
        .expect("tolerant read");
    assert_eq!(tolerant.address.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
    assert!(tolerant.keys.contains_key(&RemoteKey::Ok));
    std::fs::write(&path, "{not json").expect("write broken");
    assert!(read_remote_settings_for(&env, "linux").await.is_err());
}

#[test]
fn firmware_profiles_and_overrides() {
    let reference = profile_for_firmware(None);
    assert_eq!(reference, REFERENCE_FIRMWARE.clone());
    let profile_26_2 = profile_for_firmware(Some("26.2"));
    assert_eq!(profile_26_2.frame_interval_ms, 20);
    assert_eq!(profile_26_2.stop_delay_ms, 14);
    assert_eq!(profile_26_2.max_stream_ms, Some(60_000));
    assert!(!profile_26_2.queues_press_behind_stop);
    assert_eq!(profile_26_2.keep_alive_ms, 10_000);
    let profile_26_5 = profile_for_firmware(Some(" 26.5 "));
    assert_eq!(profile_26_5.frame_interval_ms, 30);
    assert_eq!(profile_26_5.stop_delay_ms, 24);
    assert_eq!(profile_26_5.max_stream_ms, None);
    let unknown = profile_for_firmware(Some("99.9"));
    assert_eq!(unknown.id, "g9n9n-reference");
    let blank = resolve_firmware_profile(Some("   "));
    assert!(blank.problems.is_empty());
    assert_eq!(blank.profile.id, "g9n9n-reference");
    let invalid = resolve_firmware_profile(Some("{bad"));
    assert!(!invalid.problems.is_empty());
    assert_eq!(invalid.profile.id, "g9n9n-reference");
    let custom = resolve_firmware_profile(Some(
        r#"{"id":" custom ","maxStreamMs":null,"control":{"stopEpisodeOffset":1},"queuesPressBehindStop":false}"#,
    ));
    assert!(
        custom.problems.is_empty(),
        "problems: {:?}",
        custom.problems
    );
    assert_eq!(custom.profile.id, "custom");
    assert_eq!(custom.profile.max_stream_ms, None);
    assert_eq!(custom.profile.control.stop_episode_offset, Some(1));
    assert_eq!(custom.profile.control.start_episode_offset, Some(3));
    assert!(!custom.profile.queues_press_behind_stop);
    let wrong = read_firmware_profile(&json!({
        "frameIntervalMs": 2,
        "stopDelayMs": 900000,
        "keepAliveMs": -1,
        "queuesPressBehindStop": "no",
        "control": {"startOpcode": 999, "startEpisodeOffset": 99},
        "maxStreamMs": 1
    }));
    assert!(!wrong.problems.is_empty());
    assert_eq!(
        wrong.profile.frame_interval_ms,
        REFERENCE_FIRMWARE.frame_interval_ms
    );
    assert_eq!(
        wrong.profile.stop_delay_ms,
        REFERENCE_FIRMWARE.stop_delay_ms
    );
    assert_eq!(
        wrong.profile.keep_alive_ms,
        REFERENCE_FIRMWARE.keep_alive_ms
    );
    assert_eq!(
        wrong.profile.max_stream_ms,
        REFERENCE_FIRMWARE.max_stream_ms
    );
    assert_eq!(wrong.profile.control, REFERENCE_FIRMWARE.control);
    assert!(wrong.profile.queues_press_behind_stop);
    let not_object = read_firmware_profile(&json!([]));
    assert_eq!(not_object.problems.len(), 1);
}

#[derive(Default)]
struct RecordingSink {
    starts: Vec<u64>,
    captures: Vec<FinishedEpisode>,
    empties: Vec<u64>,
}

impl EpisodeSink for RecordingSink {
    fn on_start(&mut self, id: u64) {
        self.starts.push(id);
    }

    fn on_capture(&mut self, episode: FinishedEpisode) {
        self.captures.push(episode);
    }

    fn on_empty(&mut self, id: u64) {
        self.empties.push(id);
    }
}

#[test]
fn voice_episodes_turn_frames_into_numbered_captures() {
    let mut episodes = VoiceEpisodes::new(RecordingSink::default());
    episodes.set_capabilities(Some(4), 16_000);
    episodes.accept(ime_remote::atvv::ControlEvent::AudioStart {
        session_id: Some(7),
    });
    episodes.audio(&[0x01, 0x02]);
    assert_eq!(episodes.sink().starts, vec![1]);
    assert!(episodes.is_open());
    episodes.accept(ime_remote::atvv::ControlEvent::AudioStop {
        session_id: Some(8),
    });
    assert!(episodes.sink().captures.is_empty());
    episodes.accept(ime_remote::atvv::ControlEvent::AudioStop {
        session_id: Some(7),
    });
    let sink = episodes.sink();
    assert_eq!(sink.captures.len(), 1);
    let capture = &sink.captures[0];
    assert_eq!(capture.id, 1);
    assert_eq!(capture.reason, EpisodeEnd::Remote);
    assert!((capture.seconds - 4.0 / 16_000.0).abs() < 1e-9);
    let (samples, rate) = decode_wav(&capture.wav).expect("wav");
    assert_eq!(rate, 16_000);
    assert_eq!(samples.len(), 4);
    assert!(!episodes.is_open());
}

#[test]
fn voice_episodes_adopt_audio_and_handle_taps_and_supersede() {
    let mut episodes = VoiceEpisodes::new(RecordingSink::default());
    episodes.set_capabilities(Some(4), 16_000);
    episodes.audio(&[0x11, 0x22]);
    assert_eq!(episodes.sink().starts, vec![1]);
    episodes.accept(ime_remote::atvv::ControlEvent::AudioStart {
        session_id: Some(5),
    });
    assert_eq!(episodes.sink().starts, vec![1]);
    episodes.accept(ime_remote::atvv::ControlEvent::AudioStart {
        session_id: Some(5),
    });
    assert_eq!(episodes.sink().starts, vec![1]);
    episodes.accept(ime_remote::atvv::ControlEvent::AudioStop {
        session_id: Some(5),
    });
    assert_eq!(episodes.sink().captures.len(), 1);
    assert_eq!(episodes.sink().captures[0].id, 1);

    episodes.accept(ime_remote::atvv::ControlEvent::AudioStart {
        session_id: Some(6),
    });
    episodes.accept(ime_remote::atvv::ControlEvent::AudioStop { session_id: None });
    assert_eq!(episodes.sink().empties, vec![2]);
    assert_eq!(episodes.sink().captures.len(), 1);

    episodes.accept(ime_remote::atvv::ControlEvent::AudioStart {
        session_id: Some(7),
    });
    episodes.audio(&[0x33, 0x44]);
    episodes.accept(ime_remote::atvv::ControlEvent::AudioStart {
        session_id: Some(8),
    });
    let captures = &episodes.sink().captures;
    assert_eq!(captures.len(), 2);
    assert_eq!(captures[1].id, 3);
    assert_eq!(captures[1].reason, EpisodeEnd::Superseded);
    episodes.audio(&[0x55, 0x66]);
    episodes.accept(ime_remote::atvv::ControlEvent::AudioStop { session_id: None });
    let captures = &episodes.sink().captures;
    assert_eq!(captures.len(), 3);
    assert_eq!(captures[2].id, 4);
    assert_eq!(captures[2].reason, EpisodeEnd::Remote);

    episodes.accept(ime_remote::atvv::ControlEvent::AudioStart {
        session_id: Some(9),
    });
    episodes.audio(&[0x77, 0x88]);
    episodes.link_ended();
    let captures = &episodes.sink().captures;
    assert_eq!(captures.len(), 4);
    assert_eq!(captures[3].id, 5);
    assert_eq!(captures[3].reason, EpisodeEnd::Ended);
}

struct MockVoiceTransport {
    handlers: VoiceHandlers,
    written: Mutex<Vec<Vec<u8>>>,
    closed: AtomicBool,
    signal: EndSignal,
}

impl MockVoiceTransport {
    fn new(handlers: VoiceHandlers) -> Self {
        Self {
            handlers,
            written: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
            signal: EndSignal::new(),
        }
    }

    fn emit(&self, data: &[u8], source: Option<&RemoteFrameSource>) {
        self.handlers.emit(data, source);
    }

    fn written(&self) -> Vec<Vec<u8>> {
        lock(&self.written).clone()
    }
}

#[async_trait]
impl VoiceTransport for MockVoiceTransport {
    fn write(&self, data: &[u8]) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        lock(&self.written).push(data.to_vec());
        true
    }

    async fn ended(&self) {
        self.signal.wait().await;
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.signal.end();
    }
}

struct MockOpener {
    created: Mutex<Vec<Arc<MockVoiceTransport>>>,
}

impl MockOpener {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            created: Mutex::new(Vec::new()),
        })
    }

    fn latest(&self) -> Option<Arc<MockVoiceTransport>> {
        lock(&self.created).last().cloned()
    }
}

#[async_trait]
impl TransportOpener for MockOpener {
    async fn open(&self, handlers: VoiceHandlers) -> Result<Arc<dyn VoiceTransport>, String> {
        let transport = Arc::new(MockVoiceTransport::new(handlers));
        lock(&self.created).push(transport.clone());
        Ok(transport)
    }
}

fn capability_frame() -> Vec<u8> {
    ime_remote::atvv::get_capabilities_frame()
}

fn reply_capabilities() -> Vec<u8> {
    vec![0x0b, 0x01, 0x00, 0x03, 0x03, 0x00, 0x78]
}

#[tokio::test]
async fn voice_session_filters_other_devices_and_captures_audio() {
    let opener = MockOpener::new();
    let starts = Arc::new(Mutex::new(Vec::<u64>::new()));
    let captures = Arc::new(Mutex::new(Vec::<FinishedEpisode>::new()));
    let links = Arc::new(Mutex::new(Vec::<bool>::new()));
    let hooks = {
        let starts = starts.clone();
        let captures = captures.clone();
        let links = links.clone();
        SessionHooks::new(
            move |id| lock(&starts).push(id),
            move |capture| lock(&captures).push(capture),
            |_| {},
            move |connected| lock(&links).push(connected),
        )
    };
    let session = VoiceSession::new(
        opener.clone(),
        hooks,
        profile_for_firmware(Some("26.5")),
        MicMode::Remote,
        0,
        Some("AA:BB:CC:DD:EE:FF".to_string()),
    );
    session.start();
    let transport = wait_for(|| opener.latest(), "voice transport").await;
    wait_for(
        || (!transport.written().is_empty()).then_some(()),
        "capabilities write",
    )
    .await;
    assert_eq!(transport.written()[0], capability_frame());
    let selected = RemoteFrameSource::new("AA:BB:CC:DD:EE:FF");
    let other = RemoteFrameSource::new("11:22:33:44:55:66");
    transport.emit(&reply_capabilities(), Some(&selected));
    wait_for(|| session.ready().then_some(()), "session ready").await;

    transport.emit(&[0x04, 0x01, 0x02, 0x2a], Some(&other));
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        lock(&starts).is_empty(),
        "other-device start must be dropped"
    );
    transport.emit(&[0x04, 0x01, 0x02, 0x2a], Some(&selected));
    wait_for(|| (!lock(&starts).is_empty()).then_some(()), "start event").await;
    assert_eq!(lock(&starts).as_slice(), &[1]);

    let audio = vec![0x11u8; 120];
    transport.emit(&audio, Some(&other));
    transport.emit(&[0x00, 0x01], Some(&other));
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        lock(&captures).is_empty(),
        "other-device audio must be dropped"
    );
    transport.emit(&audio, Some(&selected));
    transport.emit(&[0x00, 0x01], Some(&selected));
    wait_for(
        || (!lock(&captures).is_empty()).then_some(()),
        "capture event",
    )
    .await;
    let capture = lock(&captures)[0].clone();
    assert_eq!(capture.id, 1);
    assert_eq!(capture.reason, EpisodeEnd::Remote);
    assert!(capture.seconds > 0.0);
    assert!(!capture.wav.is_empty());
    assert!(frame_belongs_to("AA:BB:CC:DD:EE:FF", Some(&selected)));
    assert!(!frame_belongs_to("AA:BB:CC:DD:EE:FF", Some(&other)));
    session.stop().await;
    assert!(transport.closed.load(Ordering::SeqCst));
}

#[tokio::test]
async fn voice_session_system_mode_toggles_once_per_press() {
    let opener = MockOpener::new();
    let toggles = Arc::new(AtomicUsize::new(0));
    let hooks = {
        let toggles = toggles.clone();
        SessionHooks::default().with_voice_key(move || {
            toggles.fetch_add(1, Ordering::SeqCst);
        })
    };
    let session = VoiceSession::new(
        opener.clone(),
        hooks,
        profile_for_firmware(None),
        MicMode::System,
        0,
        None,
    );
    session.start();
    let transport = wait_for(|| opener.latest(), "voice transport").await;
    wait_for(
        || (!transport.written().is_empty()).then_some(()),
        "capabilities write",
    )
    .await;
    transport.emit(&reply_capabilities(), None);
    wait_for(|| session.ready().then_some(()), "session ready").await;
    let audio = vec![0x22u8; 120];
    transport.emit(&[0x04, 0x01, 0x02, 0x05], None);
    transport.emit(&audio, None);
    wait_for(
        || (toggles.load(Ordering::SeqCst) == 1).then_some(()),
        "first toggle",
    )
    .await;
    transport.emit(&audio, None);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(toggles.load(Ordering::SeqCst), 1);
    transport.emit(&[0x00, 0x01], None);
    transport.emit(&[0x04, 0x01, 0x02, 0x06], None);
    transport.emit(&audio, None);
    wait_for(
        || (toggles.load(Ordering::SeqCst) == 2).then_some(()),
        "second toggle",
    )
    .await;
    session.stop().await;
}

struct MockKeyTransport {
    signal: EndSignal,
}

#[async_trait]
impl KeyTransport for MockKeyTransport {
    fn path(&self) -> &str {
        "mock-keys"
    }

    async fn ended(&self) {
        self.signal.wait().await;
    }

    fn close(&self) {
        self.signal.end();
    }
}

struct MockIme {
    events: Arc<Mutex<Vec<String>>>,
}

impl MockIme {
    fn new(events: Arc<Mutex<Vec<String>>>) -> Arc<Self> {
        Arc::new(Self { events })
    }
}

#[async_trait]
impl RemoteImeActions for MockIme {
    async fn toggle_dictation(&self) -> Result<(), String> {
        lock(&self.events).push("ime:toggle".to_string());
        Ok(())
    }

    async fn cancel_dictation(&self) -> Result<(), String> {
        lock(&self.events).push("ime:cancel".to_string());
        Ok(())
    }

    async fn confirm_dictation(&self) -> Result<(), String> {
        lock(&self.events).push("ime:confirm".to_string());
        Ok(())
    }

    async fn prepare_provider(&self) -> Result<(), String> {
        lock(&self.events).push("ime:prepare".to_string());
        Ok(())
    }

    async fn open_settings(&self) -> Result<(), String> {
        lock(&self.events).push("ime:settings".to_string());
        Ok(())
    }
}

struct MockKeyboard {
    events: Arc<Mutex<Vec<String>>>,
    delay_ms: u64,
}

#[async_trait]
impl KeyboardPlatform for MockKeyboard {
    async fn inject(&self, chord: &ime_remote::platform::ParsedChord) -> Result<(), String> {
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        lock(&self.events).push(format!("inject:{}", chord.code));
        Ok(())
    }

    async fn access(&self) -> AccessState {
        ready()
    }
}

struct MockLauncher {
    events: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl Launcher for MockLauncher {
    async fn open(&self, target: &str) -> Result<(), String> {
        lock(&self.events).push(format!("launch:{target}"));
        Ok(())
    }
}

fn settings_with_bindings(bindings: Vec<(RemoteKey, RemoteKeyBinding)>) -> RemoteSettings {
    let mut keys = BTreeMap::new();
    for (key, binding) in bindings {
        keys.insert(key, binding);
    }
    RemoteSettings {
        schema_version: 1,
        enabled: false,
        address: None,
        keys,
    }
}

#[tokio::test]
async fn executor_runs_actions_serially_and_in_order() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let settings = Arc::new(settings_with_bindings(vec![
        (
            RemoteKey::Ok,
            RemoteKeyBinding {
                takeover: true,
                action: Some(RemoteAction::Shortcut {
                    chord: "Ctrl+A".to_string(),
                }),
            },
        ),
        (
            RemoteKey::VolumeUp,
            RemoteKeyBinding {
                takeover: true,
                action: Some(RemoteAction::Media {
                    media: RemoteMediaAction::VolumeUp,
                }),
            },
        ),
        (
            RemoteKey::Home,
            RemoteKeyBinding {
                takeover: true,
                action: Some(RemoteAction::Ime {
                    command: RemoteImeCommand::ToggleDictation,
                }),
            },
        ),
        (
            RemoteKey::Mute,
            RemoteKeyBinding {
                takeover: true,
                action: Some(RemoteAction::Command {
                    command: "true".to_string(),
                }),
            },
        ),
        (
            RemoteKey::Power,
            RemoteKeyBinding {
                takeover: true,
                action: Some(RemoteAction::Launch {
                    target: "app".to_string(),
                }),
            },
        ),
    ]));
    let platform_actions = Arc::new(PlatformActions {
        platform: "mock".to_string(),
        keyboard: Arc::new(MockKeyboard {
            events: events.clone(),
            delay_ms: 5,
        }),
        launcher: Arc::new(MockLauncher {
            events: events.clone(),
        }),
    });
    let command_events = events.clone();
    let run_command = Arc::new(move |_command: String| {
        let command_events = command_events.clone();
        Box::pin(async move {
            lock(&command_events).push("command".to_string());
            Ok(())
        }) as Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
    });
    let settings_for_executor = settings.clone();
    let executor = RemoteActionExecutor::new(RemoteActionExecutorOptions {
        settings: Arc::new(move || (*settings_for_executor).clone()),
        platform_actions: Some(platform_actions),
        ime: MockIme::new(events.clone()),
        run_command: Some(run_command),
        report_error: None,
        repeat: RepeatConfig {
            delay_ms: 5_000,
            interval_ms: 5_000,
        },
    });
    executor.handle_key(RemoteKey::Ok, EdgeKind::Down);
    executor.handle_key(RemoteKey::VolumeUp, EdgeKind::Down);
    executor.handle_key(RemoteKey::Home, EdgeKind::Down);
    executor.handle_key(RemoteKey::Mute, EdgeKind::Down);
    executor.handle_key(RemoteKey::Power, EdgeKind::Down);
    executor.flush().await.expect("flush");
    let recorded = lock(&events).clone();
    assert_eq!(
        recorded,
        vec![
            "inject:KeyA".to_string(),
            "inject:AudioVolumeUp".to_string(),
            "ime:toggle".to_string(),
            "command".to_string(),
            "launch:app".to_string(),
        ]
    );
    for key in [
        RemoteKey::Ok,
        RemoteKey::VolumeUp,
        RemoteKey::Home,
        RemoteKey::Mute,
        RemoteKey::Power,
    ] {
        executor.handle_key(key, EdgeKind::Up);
    }
    executor.dispose();
}

#[tokio::test]
async fn executor_repeats_shortcut_until_release() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let settings = settings_with_bindings(vec![(
        RemoteKey::Ok,
        RemoteKeyBinding {
            takeover: true,
            action: Some(RemoteAction::Shortcut {
                chord: "Ctrl+A".to_string(),
            }),
        },
    )]);
    let platform_actions = Arc::new(PlatformActions {
        platform: "mock".to_string(),
        keyboard: Arc::new(MockKeyboard {
            events: events.clone(),
            delay_ms: 0,
        }),
        launcher: Arc::new(MockLauncher {
            events: events.clone(),
        }),
    });
    let settings_for_executor = settings.clone();
    let executor = RemoteActionExecutor::new(RemoteActionExecutorOptions {
        settings: Arc::new(move || settings_for_executor.clone()),
        platform_actions: Some(platform_actions),
        ime: MockIme::new(events.clone()),
        run_command: None,
        report_error: None,
        repeat: RepeatConfig {
            delay_ms: 20,
            interval_ms: 10,
        },
    });
    executor.handle_key(RemoteKey::Ok, EdgeKind::Down);
    tokio::time::sleep(Duration::from_millis(70)).await;
    executor.handle_key(RemoteKey::Ok, EdgeKind::Up);
    executor.flush().await.expect("flush");
    let count = lock(&events).len();
    assert!(count >= 3, "expected repeat, got {count}");
    tokio::time::sleep(Duration::from_millis(40)).await;
    executor.flush().await.expect("flush after release");
    assert_eq!(lock(&events).len(), count, "repeat must stop on key up");
    executor.dispose();
}

#[tokio::test]
async fn key_source_folds_snapshots_without_duplicate_edges() {
    let mut source = KeySource::new();
    let events = source.accept(&[0x41, 0x00]);
    assert_eq!(events.len(), 1);
    assert!(source.accept(&[0x41, 0x00]).is_empty());
    let edges = source.accept(&[0x42, 0x00]);
    assert_eq!(edges.len(), 2);
    let empty = source.accept(&[0x00, 0x00]);
    assert_eq!(empty.len(), 1);
    assert!(source.held_keys().is_empty());
}

struct MockVoiceSink {
    busy: Arc<AtomicBool>,
    started: Mutex<Vec<u64>>,
    finished: Mutex<Vec<(u64, Vec<u8>)>>,
    cancelled: Mutex<Vec<u64>>,
    cancel_active: AtomicUsize,
}

impl MockVoiceSink {
    fn new(busy: Arc<AtomicBool>) -> Arc<Self> {
        Arc::new(Self {
            busy,
            started: Mutex::new(Vec::new()),
            finished: Mutex::new(Vec::new()),
            cancelled: Mutex::new(Vec::new()),
            cancel_active: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl RemoteVoiceSink for MockVoiceSink {
    fn start(&self, id: u64) -> bool {
        if self.busy.load(Ordering::SeqCst) {
            return false;
        }
        lock(&self.started).push(id);
        true
    }

    async fn finish(&self, id: u64, wav: Vec<u8>) -> Result<(), String> {
        lock(&self.finished).push((id, wav));
        Ok(())
    }

    fn cancel(&self, id: u64) {
        lock(&self.cancelled).push(id);
    }

    fn cancel_active(&self) {
        self.cancel_active.fetch_add(1, Ordering::SeqCst);
    }
}

struct SlowFirmware {
    address: String,
    started: Arc<Semaphore>,
    release: Arc<Semaphore>,
}

struct MockBackend {
    platform: String,
    listed: Vec<Remote>,
    access: AccessState,
    open_voice_calls: Mutex<Vec<String>>,
    open_keys_calls: Mutex<Vec<String>>,
    voices: Mutex<HashMap<String, Arc<MockVoiceTransport>>>,
    keys: Mutex<HashMap<String, Arc<MockKeyTransport>>>,
    slow_firmware: Mutex<Option<SlowFirmware>>,
    firmware_value: Option<String>,
}

impl MockBackend {
    fn new(platform: &str) -> Arc<Self> {
        Arc::new(Self {
            platform: platform.to_string(),
            listed: Vec::new(),
            access: ready(),
            open_voice_calls: Mutex::new(Vec::new()),
            open_keys_calls: Mutex::new(Vec::new()),
            voices: Mutex::new(HashMap::new()),
            keys: Mutex::new(HashMap::new()),
            slow_firmware: Mutex::new(None),
            firmware_value: Some("26.5".to_string()),
        })
    }

    fn voice_for(&self, address: &str) -> Option<Arc<MockVoiceTransport>> {
        lock(&self.voices).get(address).cloned()
    }
}

#[async_trait]
impl Backend for MockBackend {
    fn platform(&self) -> &str {
        &self.platform
    }

    async fn open_voice(
        &self,
        address: &str,
        handlers: VoiceHandlers,
    ) -> Result<Arc<dyn VoiceTransport>, String> {
        lock(&self.open_voice_calls).push(address.to_string());
        let transport = Arc::new(MockVoiceTransport::new(handlers));
        lock(&self.voices).insert(address.to_string(), transport.clone());
        Ok(transport)
    }

    async fn open_keys(
        &self,
        address: &str,
        _handlers: KeyHandlers,
    ) -> Result<Arc<dyn KeyTransport>, String> {
        lock(&self.open_keys_calls).push(address.to_string());
        let transport = Arc::new(MockKeyTransport {
            signal: EndSignal::new(),
        });
        lock(&self.keys).insert(address.to_string(), transport.clone());
        Ok(transport)
    }

    async fn access(&self, _address: Option<&str>, _options: AccessOptions) -> AccessState {
        self.access.clone()
    }

    async fn list(&self, _options: ListOptions) -> Vec<Remote> {
        self.listed.clone()
    }

    async fn choose(&self, _chosen: Option<&str>) -> Option<String> {
        None
    }

    async fn firmware(&self, address: &str) -> Option<String> {
        let slow = {
            let guard = lock(&self.slow_firmware);
            guard.as_ref().map(|item| {
                (
                    item.address.clone(),
                    item.started.clone(),
                    item.release.clone(),
                )
            })
        };
        if let Some((slow_address, started, release)) = slow {
            if slow_address == address {
                started.add_permits(1);
                let _permit = release.acquire().await;
            }
        }
        self.firmware_value.clone()
    }
}

type LoaderFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Option<Arc<dyn Backend>>> + Send>> + Send + Sync>;

fn controller_loader(backend: Arc<MockBackend>) -> LoaderFn {
    Arc::new(move || {
        let backend = backend.clone();
        Box::pin(async move { Some(backend as Arc<dyn Backend>) })
    })
}

fn controller_options(
    environment: HashMap<String, String>,
    backend: Arc<MockBackend>,
    sink: Option<Arc<MockVoiceSink>>,
    ime: Arc<dyn RemoteImeActions>,
) -> RemoteControllerOptions {
    let load_actions: Arc<dyn Fn() -> Option<Arc<PlatformActions>> + Send + Sync> =
        Arc::new(|| -> Option<Arc<PlatformActions>> { None });
    RemoteControllerOptions {
        environment,
        platform: "linux".to_string(),
        live: true,
        ime,
        remote_voice: sink.map(|sink| sink as Arc<dyn RemoteVoiceSink>),
        report_error: None,
        load_backend: Some(controller_loader(backend)),
        load_platform_actions: Some(load_actions),
    }
}

async fn enable_remote(controller: &RemoteController, address: &str) -> RemoteControllerState {
    let value = json!({
        "schemaVersion": 1,
        "enabled": true,
        "address": address,
        "keys": {}
    });
    controller
        .update_settings(&value)
        .await
        .expect("update settings")
}

#[tokio::test]
async fn controller_skips_short_presses_and_busy_remote_voice_keys() {
    let temp = TempDir::new("controller-short");
    let env = config_env(&temp.path.join("remote.json"));
    let backend = MockBackend::new("linux");
    let busy = Arc::new(AtomicBool::new(false));
    let sink = MockVoiceSink::new(busy.clone());
    let ime_events = Arc::new(Mutex::new(Vec::new()));
    let controller = RemoteController::new(controller_options(
        env,
        backend.clone(),
        Some(sink.clone()),
        MockIme::new(ime_events),
    ));
    controller.init().await;
    let state = enable_remote(&controller, "AA:BB:CC:DD:EE:FF").await;
    assert!(state.status.active);
    assert_eq!(state.status.address.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
    let transport = wait_for(
        || backend.voice_for("AA:BB:CC:DD:EE:FF"),
        "controller voice transport",
    )
    .await;
    wait_for(
        || (!transport.written().is_empty()).then_some(()),
        "capabilities",
    )
    .await;
    let selected = RemoteFrameSource::new("AA:BB:CC:DD:EE:FF");
    transport.emit(&reply_capabilities(), Some(&selected));
    tokio::time::sleep(Duration::from_millis(20)).await;

    transport.emit(&[0x04, 0x01, 0x02, 0x01], Some(&selected));
    transport.emit(&[0x11u8; 120], Some(&selected));
    transport.emit(&[0x00, 0x01], Some(&selected));
    wait_for(
        || (!lock(&sink.cancelled).is_empty()).then_some(()),
        "short press cancellation",
    )
    .await;
    assert!(lock(&sink.finished).is_empty());
    assert!(lock(&sink.started).contains(&1));

    busy.store(true, Ordering::SeqCst);
    transport.emit(&[0x04, 0x01, 0x02, 0x02], Some(&selected));
    transport.emit(&[0x00, 0x01], Some(&selected));
    wait_for(
        || {
            controller
                .current_status()
                .last_error
                .as_deref()
                .is_some_and(|message| message.contains("busy"))
                .then_some(())
        },
        "busy status",
    )
    .await;

    busy.store(false, Ordering::SeqCst);
    transport.emit(&[0x04, 0x01, 0x02, 0x03], Some(&selected));
    for _ in 0..25 {
        transport.emit(&[0x22u8; 120], Some(&selected));
    }
    transport.emit(&[0x00, 0x01], Some(&selected));
    let finished = wait_for(
        || {
            let guard = lock(&sink.finished);
            guard.first().cloned()
        },
        "long capture finish",
    )
    .await;
    assert_eq!(finished.0, 3);
    assert!(finished.1.starts_with(b"RIFF"));
    assert!(finished.1.len() > 44);

    controller.dispose().await;
    assert!(sink.cancel_active.load(Ordering::SeqCst) >= 1);
}

#[tokio::test]
async fn controller_hot_reloads_settings_without_reopening_link() {
    let temp = TempDir::new("controller-hot");
    let env = config_env(&temp.path.join("remote.json"));
    let backend = MockBackend::new("linux");
    let sink = MockVoiceSink::new(Arc::new(AtomicBool::new(false)));
    let controller = RemoteController::new(controller_options(
        env,
        backend.clone(),
        Some(sink),
        MockIme::new(Arc::new(Mutex::new(Vec::new()))),
    ));
    controller.init().await;
    enable_remote(&controller, "AA:BB:CC:DD:EE:FF").await;
    wait_for(
        || backend.voice_for("AA:BB:CC:DD:EE:FF"),
        "initial voice transport",
    )
    .await;
    let first_opens = lock(&backend.open_voice_calls).len();
    let state = controller
        .update_settings(&json!({
            "schemaVersion": 1,
            "enabled": true,
            "address": "AA:BB:CC:DD:EE:FF",
            "keys": {
                "ok": { "takeover": true, "action": { "kind": "ime", "command": "toggle-dictation" } }
            }
        }))
        .await
        .expect("hot reload");
    assert_eq!(lock(&backend.open_voice_calls).len(), first_opens);
    assert!(state.status.active);
    assert!(state.settings.keys.contains_key(&RemoteKey::Ok));
    controller.dispose().await;
}

#[tokio::test]
async fn controller_switch_race_drops_the_old_generation() {
    let temp = TempDir::new("controller-race");
    let env = config_env(&temp.path.join("remote.json"));
    let backend = MockBackend::new("linux");
    let started = Arc::new(Semaphore::new(0));
    let release = Arc::new(Semaphore::new(0));
    *lock(&backend.slow_firmware) = Some(SlowFirmware {
        address: "AA:AA:AA:AA:AA:AA".to_string(),
        started: started.clone(),
        release: release.clone(),
    });
    let controller = Arc::new(RemoteController::new(controller_options(
        env,
        backend.clone(),
        None,
        MockIme::new(Arc::new(Mutex::new(Vec::new()))),
    )));
    controller.init().await;
    let slow_controller = controller.clone();
    let slow_task = tokio::spawn(async move {
        let value = json!({
            "schemaVersion": 1,
            "enabled": true,
            "address": "AA:AA:AA:AA:AA:AA",
            "keys": {}
        });
        slow_controller.update_settings(&value).await
    });
    let _permit = started.acquire().await.expect("firmware started");
    enable_remote(&controller, "BB:BB:BB:BB:BB:BB").await;
    wait_for(
        || backend.voice_for("BB:BB:BB:BB:BB:BB"),
        "new generation transport",
    )
    .await;
    release.add_permits(1);
    let slow_result = slow_task.await.expect("slow task");
    assert!(slow_result.is_ok());
    assert!(backend.voice_for("AA:AA:AA:AA:AA:AA").is_none());
    let calls = lock(&backend.open_voice_calls).clone();
    assert_eq!(calls, vec!["BB:BB:BB:BB:BB:BB".to_string()]);
    let state = controller.current_status();
    assert_eq!(state.address.as_deref(), Some("BB:BB:BB:BB:BB:BB"));
    assert!(state.active);
    controller.dispose().await;
}

#[test]
fn frame_dedupe_is_per_channel_and_windowed() {
    let mut dedupe = create_frame_dedupe();
    assert!(dedupe.accept("audio", "aabb", 1_000));
    assert!(!dedupe.accept("audio", "aabb", 1_010));
    assert!(dedupe.accept("control", "aabb", 1_011));
    assert!(dedupe.accept("audio", "aabb", 1_031));
    let mut custom = FrameDedupe::new(10);
    assert!(custom.accept("x", "01", 100));
    assert!(!custom.accept("x", "01", 109));
    assert!(custom.accept("x", "01", 110));
}

#[tokio::test]
async fn end_signal_is_one_shot() {
    let signal = EndSignal::new();
    assert!(!signal.is_ended());
    let waiter = signal.clone();
    let task = tokio::spawn(async move {
        waiter.wait().await;
        true
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    signal.end();
    signal.end();
    assert!(task.await.expect("join"));
    assert!(signal.is_ended());
    signal.wait().await;
}
