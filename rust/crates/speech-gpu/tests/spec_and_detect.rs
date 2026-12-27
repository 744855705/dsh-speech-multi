use std::path::Path;

use serde_json::Value;
use speech_gpu::detect::{
    is_integrated_name, parse_hip_info, parse_mac_devices, parse_mac_memory, parse_opencl_devices,
    pick_device, DeviceClass, DeviceKind, RawDevice,
};
use speech_gpu::{
    context_for, runnable_gpu_models, GpuInferenceProtocol, GpuQuant, CONTEXT_LONG, CONTEXT_SHORT,
    GPU_MODELS,
};

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/catalog_and_assets.json");
    let text = std::fs::read_to_string(path).expect("fixture readable");
    serde_json::from_str(&text).expect("fixture json")
}

#[test]
fn gpu_models_match_golden_fixture() {
    let fixture = fixture();
    let models = fixture["gpu"]["models"].as_array().expect("gpu models");
    assert_eq!(models.len(), GPU_MODELS.len());
    for (expected, actual) in models.iter().zip(GPU_MODELS.iter()) {
        assert_eq!(expected["id"], actual.id);
        assert_eq!(expected["label"], actual.label);
        assert_eq!(expected["archive"], actual.archive);
        assert_eq!(expected["modelFile"], actual.model_file);
        assert_eq!(expected["mmprojFile"], actual.mmproj_file);
        assert_eq!(expected["quant"], actual.quant.as_str());
        assert_eq!(expected["protocol"], actual.protocol.as_str());
        assert_eq!(expected["supportsHotwords"], actual.supports_hotwords);
        assert_eq!(expected["requiredBytes"], actual.required_bytes);
        assert_eq!(
            expected["expectedMemoryBytes"],
            actual.expected_memory_bytes
        );
        assert_eq!(
            expected["recommendedDiskBytes"],
            actual.recommended_disk_bytes
        );
        let expected_languages: Vec<&str> = expected["languages"]
            .as_array()
            .expect("languages")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(expected_languages, actual.languages);
    }
    let constants = &fixture["gpu"]["constants"];
    assert_eq!(constants["contextShort"], CONTEXT_SHORT);
    assert_eq!(constants["contextLong"], CONTEXT_LONG);
    assert_eq!(constants["shortRecordingSeconds"], 120.0);
    assert_eq!(
        constants["cohereLanguages"].as_array().map(Vec::len),
        Some(15)
    );
    assert_eq!(GPU_MODELS[0].quant, GpuQuant::Bf16);
    assert_eq!(
        GPU_MODELS[0].protocol,
        GpuInferenceProtocol::OpenaiTranscription
    );
    assert_eq!(
        GPU_MODELS[1].protocol,
        GpuInferenceProtocol::Qwen3Completion
    );
    assert!(GPU_MODELS[1].supports_hotwords);
    assert!(!GPU_MODELS[0].supports_hotwords);
}

#[test]
fn runnable_models_respect_memory_and_integer_dot_product() {
    let five_gb = runnable_gpu_models(5_000_000_000, None);
    let ids: Vec<&str> = five_gb.iter().map(|spec| spec.id).collect();
    assert!(ids.contains(&"multi-gpu-qwen3-1.7b-bf16"));
    assert!(ids.contains(&"multi-gpu-qwen3-1.7b-q8"));
    assert!(!ids.contains(&"multi-gpu-cohere2-bf16"));
    let no_dot = runnable_gpu_models(
        5_000_000_000,
        Some(&speech_gpu::DeviceCapabilities {
            integer_dot_product: Some(false),
        }),
    );
    assert!(no_dot
        .iter()
        .all(|spec| matches!(spec.quant, GpuQuant::Bf16 | GpuQuant::F16)));
    assert!(no_dot
        .iter()
        .any(|spec| spec.id == "multi-gpu-qwen3-1.7b-bf16"));
    assert!(runnable_gpu_models(1_000_000_000, None).is_empty());
}

#[test]
fn context_switches_at_120_seconds() {
    assert_eq!(context_for(120.0), CONTEXT_SHORT);
    assert_eq!(context_for(120.1), CONTEXT_LONG);
    assert_eq!(context_for(0.0), CONTEXT_SHORT);
}

#[test]
fn device_classification_and_selection() {
    assert!(is_integrated_name("AMD Ryzen 7 9700X 8-Core Processor"));
    assert!(is_integrated_name("AMD Radeon(TM) Graphics"));
    assert!(is_integrated_name("Adreno (TM) 740"));
    assert!(!is_integrated_name("AMD Radeon RX 7900 XTX"));
    assert!(!is_integrated_name("NVIDIA GeForce RTX 4090"));

    let devices = vec![
        RawDevice {
            name: String::from("llvmpipe (LLVM 18.1.8, 256 bits)"),
            vram_bytes: 64 * 1024 * 1024 * 1024,
            kind: Some(DeviceKind::Software),
        },
        RawDevice {
            name: String::from("AMD Radeon(TM) Graphics"),
            vram_bytes: 0,
            kind: None,
        },
        RawDevice {
            name: String::from("AMD Radeon RX 7900 XTX"),
            vram_bytes: 24_000_000_000,
            kind: None,
        },
    ];
    let auto = pick_device(&devices, DeviceClass::Auto, 16 * 1024 * 1024 * 1024).expect("auto");
    assert_eq!(auto.name, "AMD Radeon RX 7900 XTX");
    let integrated = pick_device(&devices, DeviceClass::Integrated, 16 * 1024 * 1024 * 1024)
        .expect("integrated");
    assert_eq!(integrated.name, "AMD Radeon(TM) Graphics");
    assert_eq!(integrated.vram_bytes, 8 * 1024 * 1024 * 1024);
    let software_only = vec![devices[0].clone()];
    assert!(pick_device(&software_only, DeviceClass::Auto, 16 * 1024 * 1024 * 1024).is_none());
}

#[test]
fn parses_hip_opencl_and_mac_reports() {
    let hip = "device#0\n  Name: AMD Radeon RX 7900 XTX\n  totalGlobalMem: 25.77 GB\ngpu-id: 0\ndevice#1\n  Name: AMD Radeon Graphics\n  totalGlobalMem: 0.5 GB\n";
    let devices = parse_hip_info(hip).expect("hip devices");
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[0].kind(), DeviceKind::Discrete);
    assert!(devices[0].vram_bytes > 25_000_000_000);
    assert_eq!(devices[1].kind(), DeviceKind::Integrated);

    let opencl = "  Device 0: GPUOpenCL: AMD Radeon RX 7900 XTX (24560 MiB, 24000 MiB free)\n  Device 1: CPUOpenCL: CPU (16000 MiB, 15000 MiB free)\n";
    let devices = parse_opencl_devices(opencl).expect("opencl devices");
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, "AMD Radeon RX 7900 XTX");
    assert_eq!(devices[0].vram_bytes, 24560 * 1024 * 1024);

    assert_eq!(parse_mac_memory("4 GB"), Some(4 * 1024 * 1024 * 1024));
    assert_eq!(parse_mac_memory("1536 MB"), Some(1536 * 1024 * 1024));
    assert_eq!(parse_mac_memory("unknown"), None);
    let profiler = r#"{"SPDisplaysDataType":[{"sppci_model":"Apple M3 Max","spdisplays_vram":"36 GB"},{"sppci_model":"AMD Radeon Pro 5500M","spdisplays_vram":"4 GB"}]}"#;
    let devices = parse_mac_devices(profiler, true, 64 * 1024 * 1024 * 1024).expect("mac devices");
    assert_eq!(devices.len(), 2);
    assert!(devices
        .iter()
        .all(|device| device.kind() == DeviceKind::Integrated));
    let expected_unified = ((64u64 * 1024 * 1024 * 1024) as f64 * 0.9).floor() as u64;
    assert_eq!(devices[0].vram_bytes, expected_unified);
    let intel = r#"{"SPDisplaysDataType":[{"sppci_model":"Intel UHD Graphics 630","spdisplays_vram_shared":"1536 MB","sppci_bus":"spdisplays_builtin"},{"sppci_model":"AMD Radeon Pro 5500M","spdisplays_vram":"4 GB"}]}"#;
    let devices = parse_mac_devices(intel, false, 64 * 1024 * 1024 * 1024).expect("intel");
    assert_eq!(devices[0].kind(), DeviceKind::Integrated);
    assert_eq!(devices[1].kind(), DeviceKind::Discrete);
    assert_eq!(devices[1].vram_bytes, (4u64 * 1024 * 1024 * 1024 * 9) / 10);
}
