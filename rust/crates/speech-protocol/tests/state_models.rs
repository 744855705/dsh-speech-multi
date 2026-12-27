use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use speech_protocol::{
    default_shared_config, parse_ime_ui_spec, parse_lock_record, parse_selection_entries,
    parse_server_records, parse_shared_config, parse_vram_ledger, plugin_only_keys,
    read_json_state, read_shared_config, selection_file_path, servers_ledger_path,
    shared_config_path, vram_ledger_path, write_json_atomic, write_json_atomic_sync,
    write_shared_config, AssetManifest, AssetManifestError, DeviceTier, HostFacts, PluginConfig,
    SelectionEntry, SelectionRole, SelectionsState, ServerRecord, ServersLedger, SharedConfig,
    SharedConfigError, VramLedger, VramReservationEntry,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn fixture() -> Result<Value, Box<dyn std::error::Error>> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/protocol_and_state.json");
    let text = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str(&text)?)
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "dsh-speech-protocol-{label}-{}-{}",
            std::process::id(),
            speech_protocol::random_hex(4)?
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn host_facts() -> HostFacts {
    HostFacts {
        cpus: 16,
        total_mem_bytes: 98_459_795_456,
    }
}

#[test]
fn shared_config_matches_golden_fixture() -> TestResult {
    let fixture = fixture()?;
    let shared = &fixture["sharedConfig"];
    let data_root = "/data/dsh-speech";
    let facts: HostFacts = serde_json::from_value(shared["hostFacts"].clone())?;
    assert_eq!(facts, host_facts());
    let default = default_shared_config(data_root, &facts);
    assert_eq!(&serde_json::to_value(&default)?, &shared["default"]);

    let mut plugin = PluginConfig::defaults(data_root, &facts);
    plugin.shared.release_base_url =
        String::from("https://example.invalid/releases/download/models-v1");
    plugin.shared.device_tier = DeviceTier::Standard;
    plugin.shared.threads = 6;
    plugin.shared.build_jobs = 4;
    plugin.shared.keep_alive_seconds = 0;
    plugin.shared.gpu_enabled = true;
    plugin.shared.mimo_enabled = false;
    plugin.shared.gpu_local_root = Some(String::from("/data/models/gpu"));
    plugin.shared.gpu_vram_override_bytes = Some(8_000_000_000);
    plugin.shared.mimo_local_root = Some(String::from("/data/models/mimo"));
    plugin.enabled_models = vec![String::from("multi-xasr"), String::from("multi-funasr")];
    plugin.lock_file = String::from("/home/test/.dsh/speech-multi-lock.json");
    plugin.hotwords = vec![String::from("热词"), String::from("custom")];
    plugin.hotwords_enabled = true;
    plugin.hotwords_models = vec![String::from("funasr")];
    let from_plugin = SharedConfig::from_plugin(&plugin);
    assert_eq!(&serde_json::to_value(&from_plugin)?, &shared["fromPlugin"]);
    let serialized = serde_json::to_value(&from_plugin)?;
    assert!(serialized.is_object());
    for key in plugin_only_keys() {
        assert!(
            serialized.get(key).is_none(),
            "plugin-only key {key} leaked"
        );
    }

    let migrated = default.to_plugin_config(None);
    let migrated_value = serde_json::to_value(&migrated)?;
    for key in [
        "dataRoot",
        "enabledModels",
        "hotwords",
        "hotwordsEnabled",
        "hotwordsModels",
    ] {
        assert_eq!(
            &migrated_value[key], &shared["sharedToConfigSelected"][key],
            "field {key}"
        );
    }
    assert_eq!(
        shared_config_path(Path::new(data_root)),
        PathBuf::from(
            shared["pathForDataRoot"]["path"]
                .as_str()
                .ok_or("shared path")?
        )
    );
    Ok(())
}

#[test]
fn persisted_state_paths_match_golden_fixture() -> TestResult {
    let fixture = fixture()?;
    let data_root = Path::new("/data/dsh-speech");
    assert_eq!(
        vram_ledger_path(data_root),
        PathBuf::from(
            fixture["vramLedger"]["ledgerPathForDataRoot"]
                .as_str()
                .ok_or("ledger path")?
        )
    );
    assert_eq!(
        selection_file_path(data_root),
        PathBuf::from(
            fixture["selection"]["pathForDataRoot"]
                .as_str()
                .ok_or("selection path")?
        )
    );
    assert_eq!(
        servers_ledger_path(data_root),
        data_root.join("gpu").join("servers.json")
    );
    assert_eq!(
        speech_protocol::gpu_state_directory(data_root),
        PathBuf::from(
            fixture["vramLedger"]["stateDirectoryForDataRoot"]
                .as_str()
                .ok_or("state directory")?
        )
    );
    Ok(())
}

#[tokio::test]
async fn atomic_state_files_roundtrip_and_reject_damage() -> TestResult {
    let dir = TempDir::new("state")?;
    let path = dir.path().join("nested").join("state.json");
    let first = json!({"a": 1, "b": "x"});
    write_json_atomic(&path, &first).await?;
    let text = tokio::fs::read_to_string(&path).await?;
    assert!(text.ends_with('\n'));
    assert_eq!(serde_json::from_str::<Value>(&text)?, first);
    let entries = std::fs::read_dir(dir.path().join("nested"))?.count();
    assert_eq!(entries, 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let second = json!({"a": 2});
    write_json_atomic(&path, &second).await?;
    assert_eq!(
        serde_json::from_str::<Value>(&tokio::fs::read_to_string(&path).await?)?,
        second
    );
    let third = json!({"a": 3});
    write_json_atomic_sync(&path, &third)?;
    assert_eq!(
        serde_json::from_str::<Value>(&std::fs::read_to_string(&path)?)?,
        third
    );
    let broken = dir.path().join("broken.json");
    tokio::fs::write(&broken, "{oops").await?;
    assert!(read_json_state::<Value>(&broken).await.is_none());
    assert!(read_json_state::<Value>(&dir.path().join("missing.json"))
        .await
        .is_none());
    Ok(())
}

#[tokio::test]
async fn shared_config_parse_merges_defaults_and_rejects_bad_files() -> TestResult {
    let dir = TempDir::new("shared")?;
    let facts = host_facts();
    let root_text = dir.path().to_string_lossy().into_owned();
    let default = default_shared_config(&root_text, &facts);
    write_shared_config(dir.path(), &default).await?;
    let read = read_shared_config(dir.path(), &facts).await?;
    assert_eq!(read, default);
    let raw: Value =
        serde_json::from_str(&std::fs::read_to_string(shared_config_path(dir.path()))?)?;
    assert_eq!(raw["schemaVersion"], 1);

    let merged = parse_shared_config(
        "{\"schemaVersion\":1,\"threads\":4,\"enabledModels\":[\"ignored\"],\"unknownKey\":1,\"dataRoot\":\"/elsewhere\"}",
        dir.path(),
        &facts,
    )?;
    assert_eq!(merged.threads, 4);
    assert_eq!(merged.data_root, root_text);
    let merged_value = serde_json::to_value(&merged)?;
    assert!(merged_value.get("unknownKey").is_none());
    assert!(merged_value.get("enabledModels").is_none());

    assert!(matches!(
        parse_shared_config("{oops", dir.path(), &facts),
        Err(SharedConfigError::InvalidJson { .. })
    ));
    assert!(matches!(
        parse_shared_config("[]", dir.path(), &facts),
        Err(SharedConfigError::NotObject { .. })
    ));
    match parse_shared_config("{}", dir.path(), &facts) {
        Err(SharedConfigError::SchemaVersion { version, .. }) => assert_eq!(version, "undefined"),
        _ => return Err("missing schemaVersion must be refused".into()),
    }
    match parse_shared_config("{\"schemaVersion\":2}", dir.path(), &facts) {
        Err(SharedConfigError::SchemaVersion { version, .. }) => assert_eq!(version, "2"),
        _ => return Err("future schemaVersion must be refused".into()),
    }
    assert!(matches!(
        parse_shared_config(
            "{\"schemaVersion\":1,\"threads\":\"many\"}",
            dir.path(),
            &facts
        ),
        Err(SharedConfigError::Invalid(_))
    ));
    assert!(matches!(
        parse_shared_config(
            "{\"schemaVersion\":1,\"vadThreshold\":2}",
            dir.path(),
            &facts
        ),
        Err(SharedConfigError::Invalid(_))
    ));
    Ok(())
}

#[test]
fn vram_ledger_matches_golden_fixture_and_filters_bad_entries() -> TestResult {
    let fixture = fixture()?;
    let seeded = fixture["vramLedger"]["seededEntries"]
        .as_array()
        .ok_or("seededEntries")?;
    let entries: Vec<VramReservationEntry> = seeded
        .iter()
        .map(|value| serde_json::from_value(value.clone()))
        .collect::<Result<_, _>>()?;
    let ledger = VramLedger::new(entries);
    assert_eq!(
        &serde_json::to_value(&ledger.entries)?,
        &fixture["vramLedger"]["seededEntries"]
    );
    let live = ledger.live_entries(|pid| pid == 1);
    assert_eq!(
        &serde_json::to_value(&live)?,
        &fixture["vramLedger"]["liveReservations"]
    );

    let raw = json!({
        "version": 1,
        "entries": [
            {"id": "a", "providerId": "p", "bytes": 10, "pid": 2, "startedAt": 1},
            {"id": 5},
            {"id": "b", "providerId": "p", "bytes": 0, "pid": 2},
            {"id": "c", "providerId": "p", "bytes": 5, "pid": 0},
            {"id": "d", "providerId": "p", "bytes": 7, "pid": 3}
        ]
    });
    let parsed = parse_vram_ledger(&raw);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[1].id, "d");
    assert_eq!(parsed[1].started_at, 0);
    assert!(parse_vram_ledger(&json!({"version": 2, "entries": []})).is_empty());
    assert!(parse_vram_ledger(&json!([])).is_empty());
    Ok(())
}

#[test]
fn selections_servers_and_locks_are_strong_and_tolerant() -> TestResult {
    let fixture = fixture()?;
    let fixture_entries = fixture["selection"]["entriesAfterSwitches"]
        .as_array()
        .ok_or("entriesAfterSwitches")?;
    let mut entries = Vec::new();
    for item in fixture_entries {
        let role = match item["role"].as_str().ok_or("role")? {
            "ime" => SelectionRole::Ime,
            "plugin" => SelectionRole::Plugin,
            _ => return Err("unexpected role".into()),
        };
        entries.push(SelectionEntry {
            client_id: item["clientId"].as_str().ok_or("clientId")?.to_string(),
            role,
            provider_id: item["providerId"].as_str().ok_or("providerId")?.to_string(),
            pid: 1,
            host: String::from("test-host"),
            started_at: 10,
        });
    }
    let state = SelectionsState::new(entries);
    let value = serde_json::to_value(&state)?;
    let projected: Vec<Value> = value["entries"]
        .as_array()
        .ok_or("entries")?
        .iter()
        .map(|entry| {
            json!({
                "clientId": entry["clientId"],
                "role": entry["role"],
                "providerId": entry["providerId"]
            })
        })
        .collect();
    assert_eq!(
        &Value::Array(projected),
        &fixture["selection"]["entriesAfterSwitches"]
    );
    let live = state.live_entries("test-host", |pid| pid == 1);
    assert_eq!(live.len(), 2);
    assert!(state.live_entries("other-host", |_| true).is_empty());

    let parsed = parse_selection_entries(&json!({
        "version": 1,
        "entries": [
            {"clientId": "a", "role": "ime", "providerId": "p", "pid": 1, "host": "h"},
            {"clientId": "b", "role": "bad", "providerId": "p", "pid": 1},
            {"clientId": "c", "role": "plugin", "providerId": "p", "pid": 0}
        ]
    }));
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].role, SelectionRole::Ime);

    let servers = ServersLedger {
        servers: vec![ServerRecord {
            pid: 12,
            port: 8080,
            provider_id: String::from("p"),
            owner_pid: None,
            owner_token: None,
            owner_host: None,
        }],
    };
    let server_value = serde_json::to_value(&servers)?;
    assert_eq!(server_value["servers"][0]["providerId"], "p");
    assert!(server_value["servers"][0].get("ownerPid").is_none());
    assert!(server_value["servers"][0].get("ownerToken").is_none());
    assert!(server_value["servers"][0].get("ownerHost").is_none());
    let parsed_servers = parse_server_records(&json!({
        "servers": [
            {"pid": 1, "port": 8080, "providerId": "p"},
            {"pid": "x", "port": 1},
            {"pid": 2, "port": 70000, "providerId": "q"},
            {"pid": 3, "port": 0}
        ]
    }));
    assert_eq!(parsed_servers.len(), 2);
    assert_eq!(parsed_servers[1].pid, 3);
    assert!(parsed_servers
        .iter()
        .all(|record| record.owner_pid.is_none()
            && record.owner_token.is_none()
            && record.owner_host.is_none()));
    let owned_servers = parse_server_records(&json!({
        "servers": [{
            "pid": 7,
            "port": 9000,
            "providerId": "p",
            "ownerPid": 42,
            "ownerToken": "owner-token",
            "ownerHost": "host-a"
        }]
    }));
    assert_eq!(owned_servers.len(), 1);
    assert_eq!(owned_servers[0].owner_pid, Some(42));
    assert_eq!(
        owned_servers[0].owner_token.as_deref(),
        Some("owner-token")
    );
    assert_eq!(owned_servers[0].owner_host.as_deref(), Some("host-a"));
    let owned_value = serde_json::to_value(&owned_servers[0])?;
    assert_eq!(owned_value["ownerPid"], 42);
    assert_eq!(owned_value["ownerToken"], "owner-token");
    assert_eq!(owned_value["ownerHost"], "host-a");
    let roundtripped: ServerRecord = serde_json::from_value(owned_value)?;
    assert_eq!(roundtripped, owned_servers[0]);

    let lock_json = r#"{"pid":42,"host":"h","startedAt":100,"token":"abc","command":"engine","purpose":"prepare","provider":"multi-xasr","archive":"x.tar.zst"}"#;
    let read = parse_lock_record(lock_json);
    assert!(!read.missing && !read.invalid);
    let owner = read.owner.ok_or("lock owner")?;
    assert_eq!(owner.pid, 42);
    assert_eq!(owner.token, "abc");
    assert_eq!(owner.extra.get("provider"), Some(&json!("multi-xasr")));
    let serialized = serde_json::to_value(&owner)?;
    assert_eq!(serialized["startedAt"], 100);
    assert_eq!(serialized["archive"], "x.tar.zst");
    let reparsed = parse_lock_record(&serde_json::to_string(&owner)?);
    assert_eq!(reparsed.owner, Some(owner));
    assert!(parse_lock_record("{oops").invalid);
    assert!(parse_lock_record(r#"{"pid":0,"token":"abc"}"#).invalid);
    assert!(parse_lock_record(r#"{"pid":1,"token":""}"#).invalid);
    assert!(parse_lock_record(r#"{"pid":1}"#).invalid);
    Ok(())
}

#[test]
fn manifest_validation_matches_runtime_assets() -> TestResult {
    let manifest_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../runtime/assets.json");
    let text = std::fs::read_to_string(manifest_path)?;
    let manifest = AssetManifest::parse(&text)?;
    assert!(manifest.version >= 1);
    assert!(!manifest.files.is_empty());
    for record in manifest.files.values() {
        record.validate()?;
    }
    let extra_field = r#"{"version":1,"files":{},"extra":true}"#;
    assert!(AssetManifest::parse(extra_field).is_err());
    let bad_sha = r#"{"version":1,"files":{"a.tar.zst":{"sha256":"xyz","bytes":1}}}"#;
    assert!(matches!(
        AssetManifest::parse(bad_sha),
        Err(AssetManifestError::Invalid(_))
    ));
    let bad_bytes = r#"{"version":1,"files":{"a.tar.zst":{"sha256":"0000000000000000000000000000000000000000000000000000000000000000","bytes":0}}}"#;
    assert!(matches!(
        AssetManifest::parse(bad_bytes),
        Err(AssetManifestError::Invalid(_))
    ));
    let empty_parts = r#"{"version":1,"files":{"a.tar.zst":{"sha256":"0000000000000000000000000000000000000000000000000000000000000000","bytes":1,"parts":[]}}}"#;
    assert!(matches!(
        AssetManifest::parse(empty_parts),
        Err(AssetManifestError::Invalid(_))
    ));
    let bad_part = r#"{"version":1,"files":{"a.tar.zst":{"sha256":"0000000000000000000000000000000000000000000000000000000000000000","bytes":1,"parts":[{"name":"","sha256":"xyz","bytes":0}]}}}"#;
    assert!(matches!(
        AssetManifest::parse(bad_part),
        Err(AssetManifestError::Invalid(_))
    ));
    Ok(())
}

#[test]
fn ui_spec_parses_real_file_and_rejects_damage() -> TestResult {
    let ui_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ime/shared/ui-spec.json");
    let text = std::fs::read_to_string(ui_path)?;
    let spec = parse_ime_ui_spec(&text)?;
    assert_eq!(spec.version, 1);
    assert_eq!(spec.floating_mic.states.len(), 6);
    assert!(spec.floating_mic.states.contains_key("recording"));
    assert!(spec.status_hud.states.contains_key("transcribing"));
    assert_eq!(spec.menu.header_title, "DSH 语音输入法");
    assert!(!spec.menu.items.is_empty());
    assert!(parse_ime_ui_spec("{oops").is_err());
    Ok(())
}
