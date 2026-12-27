use std::path::{Path, PathBuf};

use speech_engine::catalog::{
    all_providers, catalog_json, classify_tier, find_provider_descriptor, visible_providers,
    HIDDEN_PROVIDER_IDS,
};
use speech_engine::gpu_ledger::{
    precheck_vram, read_vram_reservations, release_exact, reserve_instance,
};
use speech_engine::local_inspect::inspect_provider_local;
use speech_engine::selection::{
    read_selections, release_selection, selection_holders, set_selection, set_selection_with_pid,
    switch_selection, SelectionEntry,
};
use speech_protocol::{default_shared_config, GpuDeviceClass, HostFacts, SharedConfig};

fn temp_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "dsh-engine-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&root).expect("temp root");
    root
}

fn host_facts() -> HostFacts {
    HostFacts {
        cpus: 8,
        total_mem_bytes: 12 * 1024 * 1024 * 1024,
    }
}

fn config(root: &Path) -> SharedConfig {
    let mut shared = default_shared_config(&root.to_string_lossy(), &host_facts());
    shared.gpu_enabled = false;
    shared.mimo_enabled = false;
    shared
}

#[test]
fn catalog_hides_withdrawn_providers_and_offers_x_asr() {
    let root = temp_root("catalog");
    let shared = config(&root);
    let visible = visible_providers(&host_facts(), &shared);
    let ids: Vec<&str> = visible
        .all
        .iter()
        .map(|provider| provider.descriptor.id.as_str())
        .collect();
    assert!(ids.contains(&"multi-xasr"));
    for hidden in HIDDEN_PROVIDER_IDS {
        assert!(!ids.contains(&hidden), "hidden provider leaked: {hidden}");
        assert!(find_provider_descriptor(hidden).is_some());
    }
    assert_eq!(
        visible.default_ime_provider_id.as_deref(),
        Some("multi-xasr")
    );
    assert_eq!(visible.tier, "standard");
    assert_eq!(visible.max_recording_seconds, 120);
    assert_eq!(classify_tier(4 * 1024 * 1024 * 1024), "light");
    assert_eq!(classify_tier(20 * 1024 * 1024 * 1024), "large");
    assert!(all_providers().len() > 8);
    let catalog = catalog_json(&host_facts(), &shared, None);
    assert_eq!(catalog["tier"], "standard");
    assert_eq!(catalog["maxRecordingSeconds"], 120);
    assert_eq!(catalog["defaultImeProviderId"], "multi-xasr");
    let all = catalog["all"].as_array().expect("all");
    assert!(!all.is_empty());
    let entry = all
        .iter()
        .find(|item| item["descriptor"]["id"] == "multi-xasr")
        .expect("multi-xasr entry");
    assert!(entry.get("info").is_some());
    assert!(entry.get("device").is_some());
    assert!(entry.get("capabilities").is_some());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn local_inspection_never_downloads() {
    let root = temp_root("inspect");
    let shared = config(&root);
    let visible = visible_providers(&host_facts(), &shared);
    let resolved = visible
        .all
        .iter()
        .find(|provider| provider.descriptor.id == "multi-xasr")
        .expect("multi-xasr visible")
        .clone();
    let state = inspect_provider_local(&resolved.descriptor, &shared, &resolved);
    assert_eq!(state["phase"], "unprepared");
    let model_root = root.join(
        resolved.descriptor.model.as_ref().expect("model")["root"]
            .as_str()
            .expect("root"),
    );
    std::fs::create_dir_all(&model_root).expect("model root");
    std::fs::write(model_root.join("tokens.txt"), b"tokens").expect("marker");
    let state = inspect_provider_local(&resolved.descriptor, &shared, &resolved);
    assert_eq!(state["phase"], "standby");
    assert_eq!(state["steps"][3]["status"], "pending");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn selections_include_expected_gpu_bytes_and_switch_checks_vram() {
    let root = temp_root("selection");
    let first = set_selection(&root, "client:1", "plugin", "multi-xasr", 0)
        .await
        .expect("set selection");
    assert!(first.is_none());
    let second = set_selection(&root, "client:1", "plugin", "multi-gpu-qwen3-06b-q8", 2010)
        .await
        .expect("reset selection");
    assert_eq!(
        second.map(|entry| entry.provider_id),
        Some(String::from("multi-xasr"))
    );
    let raw =
        std::fs::read_to_string(root.join("gpu").join("selections.json")).expect("selection file");
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("selection json");
    assert_eq!(parsed["version"], 1);
    assert_eq!(parsed["entries"][0]["expectedGpuBytes"], 2010);
    let entries: Vec<SelectionEntry> = read_selections(&root).await.expect("read selections");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].client_id, "client:1");
    assert_eq!(
        selection_holders(&root, "multi-gpu-qwen3-06b-q8")
            .await
            .expect("holders")
            .len(),
        1
    );

    let holder = reserve_instance(&root, "other-provider", 900, 1000, "instance-other")
        .await
        .expect("holder reservation");
    let outcome = switch_selection(
        &root,
        "client:1",
        "plugin",
        "multi-gpu-qwen3-06b-q8",
        200,
        Some((200, 1000)),
    )
    .await
    .expect("switch");
    assert!(!outcome.ok);
    assert_eq!(outcome.code.as_deref(), Some("insufficient-vram"));
    assert!(outcome
        .error
        .unwrap_or_default()
        .contains("insufficient GPU memory"));
    let precheck = precheck_vram(&root, "multi-gpu-qwen3-06b-q8", 200, 1000).await;
    assert!(!precheck.fits);

    release_exact(&root, &holder.entry.id).await;
    let healed = switch_selection(
        &root,
        "client:1",
        "plugin",
        "multi-gpu-qwen3-06b-q8",
        200,
        Some((200, 1000)),
    )
    .await
    .expect("healed switch");
    assert!(
        healed.ok,
        "released reservation must heal the TOCTOU pre-check"
    );
    let entries = read_selections(&root).await.expect("read healed");
    assert_eq!(entries[0].provider_id, "multi-gpu-qwen3-06b-q8");
    assert_eq!(entries[0].expected_gpu_bytes, 200);
    let released = release_selection(&root, "client:1").await.expect("release");
    assert!(released.is_some());
    assert!(read_selections(&root).await.expect("empty").is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn explicit_pid_selection_holds_survive_other_clients() {
    let root = temp_root("selection-pid");
    let owner = std::process::id();
    let first = set_selection_with_pid(&root, "plugin:1", "plugin", "multi-xasr", 0, Some(owner))
        .await
        .expect("set plugin selection");
    assert!(first.is_none());
    let second = set_selection_with_pid(&root, "ime:1", "ime", "multi-xasr", 0, Some(owner))
        .await
        .expect("set ime selection");
    assert!(second.is_none());
    let raw =
        std::fs::read_to_string(root.join("gpu").join("selections.json")).expect("selections");
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("selection json");
    assert_eq!(parsed["entries"].as_array().expect("entries").len(), 2);
    let entries = read_selections(&root).await.expect("read selections");
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|entry| entry.pid == owner));
    let released = release_selection(&root, "plugin:1").await.expect("release");
    assert!(released.is_some());
    let remaining = read_selections(&root).await.expect("read remaining");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].client_id, "ime:1");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn repeated_vram_reservations_do_not_leak_entries() {
    let root = temp_root("vram");
    let first = reserve_instance(&root, "multi-gpu-qwen3-06b-q8", 500, 1000, "server-1")
        .await
        .expect("first reserve");
    assert!(!first.reused);
    let again = reserve_instance(&root, "multi-gpu-qwen3-06b-q8", 500, 1000, "server-1")
        .await
        .expect("reuse reserve");
    assert!(again.reused);
    assert_eq!(again.entry.id, first.entry.id);
    assert_eq!(read_vram_reservations(&root).await.len(), 1);
    let rotated = reserve_instance(&root, "multi-gpu-qwen3-06b-q8", 500, 1000, "server-2")
        .await
        .expect("rotated reserve");
    let entries = read_vram_reservations(&root).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, rotated.entry.id);
    assert_ne!(rotated.entry.id, first.entry.id);
    let blocked = reserve_instance(&root, "other-provider", 600, 1000, "server-3").await;
    assert!(blocked.is_err(), "capacity must reject overcommit loudly");
    release_exact(&root, &rotated.entry.id).await;
    assert!(read_vram_reservations(&root).await.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn device_class_override_is_represented() {
    let root = temp_root("class");
    let mut shared = config(&root);
    shared.gpu_device_class = GpuDeviceClass::Integrated;
    let visible = visible_providers(&host_facts(), &shared);
    assert!(visible
        .all
        .iter()
        .any(|provider| provider.descriptor.id == "multi-xasr"));
    let _ = std::fs::remove_dir_all(&root);
}
