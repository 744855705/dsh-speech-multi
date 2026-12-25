//! Conditional real X-ASR recognizer test using the local sherpa model when present.

use std::path::PathBuf;
use std::sync::Arc;

use speech_audio::chunking::{ChunkingPolicy, Span};
use speech_sherpa::{
    decode_recording, strategy_for, DecodeRequest, Family, FamilyOptions, ModelPaths,
    OfflineRecognizer, SherpaApi,
};

fn find_library_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("DSH_SHERPA_LIB_DIR") {
        let path = PathBuf::from(dir);
        if path.join("libonnxruntime.so").is_file() {
            return Some(path);
        }
    }
    let mut current = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        let candidate = current
            .join("node_modules")
            .join(".pnpm")
            .join("sherpa-onnx-linux-x64@1.13.8")
            .join("node_modules")
            .join("sherpa-onnx-linux-x64");
        if candidate.join("libonnxruntime.so").is_file() {
            return Some(candidate);
        }
        if !current.pop() {
            break;
        }
    }
    None
}

fn xasr_model_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home)
        .join(".dsh")
        .join("speech-to-text")
        .join("multi")
        .join("sherpa-onnx-x-asr-zipformer-transducer-zh-en-punct-int8-2026-06-03");
    let required = [
        "encoder-epoch-99-avg-1.int8.onnx",
        "decoder-epoch-99-avg-1.onnx",
        "joiner-epoch-99-avg-1.int8.onnx",
        "tokens.txt",
    ];
    if required.iter().all(|name| dir.join(name).is_file()) {
        Some(dir)
    } else {
        None
    }
}

#[test]
fn real_xasr_model_decodes_one_recording() {
    let Some(library_dir) = find_library_dir() else {
        eprintln!("skipping real X-ASR decode: local sherpa-onnx libraries not found");
        return;
    };
    let Some(model_dir) = xasr_model_dir() else {
        eprintln!("skipping real X-ASR decode: local X-ASR model files are absent");
        return;
    };
    let api = Arc::new(SherpaApi::load(Some(&library_dir)).expect("load sherpa-onnx C API"));
    let spec = strategy_for(Family::Xasr).engine(
        &ModelPaths::new(&model_dir),
        &FamilyOptions {
            threads: 1,
            audio_seconds: 1.0,
            hotwords: Vec::new(),
        },
    );
    let recognizer =
        OfflineRecognizer::create(Arc::clone(&api), &spec).expect("create X-ASR recognizer");
    let samples = vec![0.0f32; 16_000];
    let policy = ChunkingPolicy {
        block_seconds: 34.0,
        min_block_seconds: 20.0,
        hard_cap_seconds: 38.0,
    };
    let segments = [Span {
        start: 0,
        end: samples.len(),
    }];
    let request = DecodeRequest {
        model_id: "multi-xasr",
        policy: &policy,
        samples: &samples,
        sample_rate: 16_000,
        hotwords: None,
        segments: &segments,
    };
    let result = decode_recording(&recognizer, &request).expect("real X-ASR decode must succeed");
    assert_eq!(result.blocks, 1);
    assert!((result.audio_seconds - 1.0).abs() < 1e-12);
    assert!((result.speech_seconds - 1.0).abs() < 1e-12);
    assert!(result.inference_seconds >= 0.0);
    eprintln!(
        "real X-ASR decode completed: {} chars",
        result.text.chars().count()
    );
}
