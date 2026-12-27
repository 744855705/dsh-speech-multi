//! Conditional real-model inference with the local VAD ONNX files and companion libonnxruntime.

use std::path::PathBuf;

use speech_audio::detect::{detect_regions, DetectionOptions, FireRedVad, FsmnVad};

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

fn vad_model_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home)
        .join(".dsh")
        .join("speech-to-text")
        .join("multi")
        .join("vad");
    let required = ["fsmn.onnx", "vad.mvn", "firered.onnx", "cmvn.json"];
    if required.iter().all(|name| dir.join(name).is_file()) {
        Some(dir)
    } else {
        None
    }
}

#[test]
fn real_fsmn_and_firered_models_run() {
    let Some(library_dir) = find_library_dir() else {
        eprintln!("skipping real VAD inference: local sherpa-onnx libraries not found");
        return;
    };
    let Some(model_dir) = vad_model_dir() else {
        eprintln!("skipping real VAD inference: ~/.dsh/speech-to-text/multi/vad is incomplete");
        return;
    };
    let options = DetectionOptions {
        threshold: 0.5,
        min_silence_seconds: 0.8,
        min_speech_seconds: 0.1,
        max_speech_seconds: 29.45,
        threads: 1,
    };
    let mut samples = vec![0.0f32; 32_000];
    for (index, sample) in samples.iter_mut().enumerate().skip(8_000).take(16_000) {
        *sample = 0.4 * (2.0 * std::f64::consts::PI * 440.0 * index as f64 / 16_000.0).sin() as f32;
    }

    let mut fsmn = FsmnVad::load(&model_dir, Some(&library_dir), 1).expect("load fsmn.onnx");
    let regions = fsmn.detect(&samples, &options).expect("run FSMN-VAD");
    for region in &regions {
        assert!(region.start < region.end);
        assert!(region.end <= samples.len());
    }
    for pair in regions.windows(2) {
        assert!(pair[0].end <= pair[1].start);
    }

    let mut firered =
        FireRedVad::load(&model_dir, Some(&library_dir), 1).expect("load firered.onnx");
    let regions = firered.detect(&samples, &options).expect("run FireRedVad");
    for region in &regions {
        assert!(region.start < region.end);
        assert!(region.end <= samples.len());
    }

    let fallback = detect_regions(
        &samples,
        16_000,
        Some(&model_dir),
        Some(&library_dir),
        &options,
    );
    assert!(
        !fallback.is_empty(),
        "detect_regions must find the tone via neural or energy VAD"
    );
    for pair in fallback.windows(2) {
        assert!(pair[0].end <= pair[1].start);
    }
}
