use std::path::Path;

use serde_json::Value;
use speech_crisp::{
    discard_old_crisp_work, mimo_binary_path, mimo_language, mimo_paths, mimo_server_arguments,
    runnable_mimo_models, runnable_xasr_gpu_models, supports_crisp_source_build, xasr_language,
    xasr_paths, xasr_server_arguments, MimoPaths, XasrDevice, XasrPaths, MIMO_LANGUAGES,
    MIMO_MODELS, XASR_LANGUAGES, XASR_MODELS,
};
use speech_gpu::DeviceCapabilities;
use speech_protocol::{default_shared_config, GpuBackend, HostFacts};

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/catalog_and_assets.json");
    let text = std::fs::read_to_string(path).expect("fixture readable");
    serde_json::from_str(&text).expect("fixture json")
}

fn config(data_root: &str) -> speech_protocol::SharedConfig {
    default_shared_config(
        data_root,
        &HostFacts {
            cpus: 8,
            total_mem_bytes: 32 * 1024 * 1024 * 1024,
        },
    )
}

#[test]
fn mimo_and_xasr_specs_match_golden_fixture() {
    let fixture = fixture();
    let mimo = &fixture["mimo"];
    assert_eq!(
        mimo["languages"].as_array().map(Vec::len),
        Some(MIMO_LANGUAGES.len())
    );
    let models = mimo["models"].as_array().expect("mimo models");
    assert_eq!(models.len(), MIMO_MODELS.len());
    for (expected, actual) in models.iter().zip(MIMO_MODELS.iter()) {
        assert_eq!(expected["id"], actual.id);
        assert_eq!(expected["displayName"], actual.display_name);
        assert_eq!(expected["mainFile"], actual.main_file);
        assert_eq!(expected["tokenizerFile"], actual.tokenizer_file);
        assert_eq!(expected["archive"], actual.archive);
        assert_eq!(expected["requiredBytes"], actual.required_bytes);
    }
    for case in mimo["runnableCases"].as_array().expect("mimo cases") {
        let available = case["availableBytes"].as_u64().expect("bytes");
        let capabilities = case["capabilities"]
            .as_object()
            .map(|object| DeviceCapabilities {
                integer_dot_product: object.get("integerDotProduct").and_then(Value::as_bool),
            });
        let expected: Vec<&str> = case["runnableIds"]
            .as_array()
            .expect("runnable ids")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let actual: Vec<&str> = runnable_mimo_models(available, capabilities.as_ref())
            .iter()
            .map(|spec| spec.id)
            .collect();
        assert_eq!(expected, actual);
    }
    for case in mimo["languageCases"]
        .as_array()
        .expect("mimo language cases")
    {
        let input = case["input"].as_str().expect("input");
        let output = case["output"].as_str().expect("output");
        assert_eq!(mimo_language(input), output);
    }

    let xasr = &fixture["xasr"];
    assert_eq!(
        xasr["languages"].as_array().map(Vec::len),
        Some(XASR_LANGUAGES.len())
    );
    let models = xasr["models"].as_array().expect("xasr models");
    assert_eq!(models.len(), XASR_MODELS.len());
    for (expected, actual) in models.iter().zip(XASR_MODELS.iter()) {
        assert_eq!(expected["id"], actual.id);
        assert_eq!(expected["displayName"], actual.display_name);
        assert_eq!(expected["file"], actual.file);
        assert_eq!(
            expected["recommendedDiskBytes"],
            actual.recommended_disk_bytes
        );
        assert_eq!(
            expected.get("requiredBytes").and_then(Value::as_u64),
            actual.required_bytes
        );
    }
    for case in xasr["runnableCases"].as_array().expect("xasr cases") {
        let available = case["availableBytes"].as_u64().expect("bytes");
        let capabilities = case["capabilities"]
            .as_object()
            .map(|object| DeviceCapabilities {
                integer_dot_product: object.get("integerDotProduct").and_then(Value::as_bool),
            });
        let expected: Vec<&str> = case["runnableIds"]
            .as_array()
            .expect("runnable ids")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let actual: Vec<&str> = runnable_xasr_gpu_models(available, capabilities.as_ref())
            .iter()
            .map(|spec| spec.id)
            .collect();
        assert_eq!(expected, actual);
    }
    for case in xasr["languageCases"]
        .as_array()
        .expect("xasr language cases")
    {
        let input = case["input"].as_str().expect("input");
        let output = case["output"].as_str().expect("output");
        assert_eq!(xasr_language(input), output);
    }
}

#[test]
fn paths_and_server_arguments_match_baseline() {
    let config = config("/tmp/dsh-speech-test-root");
    assert_eq!(
        mimo_binary_path(&config),
        Path::new("/tmp/dsh-speech-test-root/crisp/crispasr")
    );
    let mimo_spec = &MIMO_MODELS[0];
    let paths = mimo_paths(&config, mimo_spec);
    assert_eq!(
        paths.main,
        Path::new("/tmp/dsh-speech-test-root/mimo/mimo-asr-q8_0.gguf")
    );
    assert_eq!(
        paths.tokenizer,
        Path::new("/tmp/dsh-speech-test-root/mimo/mimo-tokenizer-q8_0.gguf")
    );
    let args = mimo_server_arguments(&paths, 12345, 6);
    for expected in [
        "--server",
        "mimo-asr",
        "--codec-model",
        "--max-new-tokens",
        "4096",
        "--no-warmup",
    ] {
        assert!(args.contains(&String::from(expected)), "missing {expected}");
    }
    assert!(args.windows(2).any(|pair| pair == ["--port", "12345"]));
    assert!(args.windows(2).any(|pair| pair == ["-t", "6"]));

    let xasr_spec = &XASR_MODELS[1];
    let xasr = xasr_paths(&config, xasr_spec);
    assert_eq!(
        xasr.model,
        Path::new("/tmp/dsh-speech-test-root/xasr/x-asr-zh-en-q8_0.gguf")
    );
    let cpu_args = xasr_server_arguments(
        &XasrPaths {
            binary: xasr.binary.clone(),
            model: xasr.model.clone(),
        },
        9000,
        4,
        XasrDevice::Cpu,
    );
    assert!(cpu_args.contains(&String::from("--no-gpu")));
    assert!(cpu_args
        .windows(2)
        .any(|pair| pair == ["--backend", "xasr"]));
    let gpu_args = xasr_server_arguments(
        &XasrPaths {
            binary: xasr.binary.clone(),
            model: xasr.model.clone(),
        },
        9000,
        4,
        XasrDevice::Gpu,
    );
    assert!(!gpu_args.contains(&String::from("--no-gpu")));
    assert!(gpu_args.contains(&String::from("--no-warmup")));
    let _ = MimoPaths {
        binary: paths.binary.clone(),
        main: paths.main.clone(),
        tokenizer: paths.tokenizer.clone(),
    };
}

#[test]
fn source_build_support_matches_backends() {
    assert!(supports_crisp_source_build(GpuBackend::Hip));
    assert!(supports_crisp_source_build(GpuBackend::Cuda));
    assert!(supports_crisp_source_build(GpuBackend::Vulkan));
    assert!(!supports_crisp_source_build(GpuBackend::Metal));
    assert!(!supports_crisp_source_build(GpuBackend::OpenCl));
}

#[tokio::test]
async fn old_crisp_work_directories_are_cleaned() {
    let root = std::env::temp_dir().join(format!(
        "dsh-crisp-clean-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    let work = root.join("crisp-work");
    std::fs::create_dir_all(work.join("source-old")).expect("old source");
    std::fs::create_dir_all(work.join("build-old-hip")).expect("old build");
    std::fs::create_dir_all(work.join("source-0.8.60")).expect("current source");
    std::fs::create_dir_all(work.join("build-0.8.60-hip")).expect("current build");
    let config = config(&root.to_string_lossy());
    let removed = discard_old_crisp_work(&config).await;
    assert!(removed.contains(&String::from("source-old")));
    assert!(removed.contains(&String::from("build-old-hip")));
    assert!(work.join("source-0.8.60").exists());
    assert!(work.join("build-0.8.60-hip").exists());
    let _ = std::fs::remove_dir_all(&root);
}
