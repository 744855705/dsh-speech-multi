//! Missing ONNX Runtime library must produce a clear error, never a panic or silent fallback.

use std::path::Path;

use speech_audio::ort_runtime::{ensure_ort_environment, resolve_onnxruntime_library};

#[test]
fn missing_ort_library_reports_clear_error() {
    let missing = Path::new("/nonexistent/dsh-speech-multi/onnxruntime-dir");
    match resolve_onnxruntime_library(Some(missing)) {
        Ok(path) => panic!(
            "expected missing library error, resolved {}",
            path.display()
        ),
        Err(error) => {
            let message = error.to_string();
            assert!(
                message.contains("onnxruntime dynamic library not found"),
                "unexpected message: {message}"
            );
            assert!(
                message.contains("onnxruntime-dir"),
                "message lacks searched path: {message}"
            );
        }
    }
    match ensure_ort_environment(Some(missing)) {
        Ok(_) => panic!("expected runtime load error for a missing directory"),
        Err(error) => {
            let message = error.to_string();
            assert!(
                message.contains("onnxruntime dynamic library not found"),
                "unexpected runtime error: {message}"
            );
        }
    }
}
