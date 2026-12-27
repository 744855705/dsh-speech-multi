//! Real libloading verification against the local sherpa-onnx 1.13.8 shared libraries.

use std::path::{Path, PathBuf};

use speech_sherpa::loader::{onnxruntime_library_name, sherpa_library_name};
use speech_sherpa::{resolve_companion_onnxruntime, SherpaApi, REQUIRED_SYMBOLS};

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

#[test]
fn loads_real_sherpa_c_api_and_companion_onnxruntime() {
    let library_dir = find_library_dir().expect(
        "local sherpa-onnx 1.13.8 libraries must exist under node_modules or DSH_SHERPA_LIB_DIR",
    );
    let api =
        SherpaApi::load(Some(&library_dir)).expect("loading real sherpa-onnx C API must succeed");
    assert_eq!(api.bound_symbols(), REQUIRED_SYMBOLS);
    assert_eq!(REQUIRED_SYMBOLS.len(), 9);
    for symbol in [
        "SherpaOnnxCreateOfflineRecognizer",
        "SherpaOnnxDestroyOfflineRecognizer",
        "SherpaOnnxCreateOfflineStream",
        "SherpaOnnxCreateOfflineStreamWithHotwords",
        "SherpaOnnxDestroyOfflineStream",
        "SherpaOnnxAcceptWaveformOffline",
        "SherpaOnnxDecodeOfflineStream",
        "SherpaOnnxGetOfflineStreamResult",
        "SherpaOnnxDestroyOfflineRecognizerResult",
    ] {
        assert!(
            REQUIRED_SYMBOLS.contains(&symbol),
            "missing symbol in binding list: {symbol}"
        );
    }
    let expected_library = library_dir.join(sherpa_library_name());
    assert_eq!(api.library_path(), expected_library.as_path());
    let expected_companion = library_dir.join(onnxruntime_library_name());
    assert_eq!(api.companion_path(), Some(expected_companion.as_path()));
    assert_eq!(
        resolve_companion_onnxruntime(api.library_path()),
        Some(expected_companion)
    );
}

#[test]
fn missing_library_directory_reports_clear_error() {
    let missing = Path::new("/nonexistent/dsh-speech-multi/sherpa-lib-dir");
    match SherpaApi::load(Some(missing)) {
        Ok(_) => panic!("expected missing library error"),
        Err(error) => {
            let message = error.to_string();
            assert!(
                message.contains("sherpa-onnx dynamic library not found"),
                "unexpected message: {message}"
            );
            assert!(
                message.contains("sherpa-lib-dir"),
                "message lacks searched path: {message}"
            );
        }
    }
}
