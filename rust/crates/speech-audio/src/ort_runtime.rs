//! Shared ONNX Runtime dynamic-library loading for the native VAD detectors.
//!
//! `ort` is compiled with `load-dynamic`; this module locates the companion `libonnxruntime`
//! next to the sherpa-onnx C API (or an explicit directory) and builds the single process-wide
//! [`ort::environment::Environment`] that sessions need.

use std::env;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use ort::environment::Environment;

use crate::error::AudioError;

/// File name of the ONNX Runtime shared library for the current platform.
pub fn onnxruntime_library_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "onnxruntime.dll"
    } else if cfg!(target_os = "macos") {
        "libonnxruntime.dylib"
    } else {
        "libonnxruntime.so"
    }
}

static ENVIRONMENT: OnceLock<Environment> = OnceLock::new();
static INIT_LOCK: Mutex<()> = Mutex::new(());

fn env_search_dir() -> Option<PathBuf> {
    env::var_os("DSH_SHERPA_LIB_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Resolve the ONNX Runtime shared library path.
///
/// An explicit `search_dir` is authoritative (a missing file there is an error); otherwise
/// `DSH_SHERPA_LIB_DIR` and the directory of the current executable are tried in order.
pub fn resolve_onnxruntime_library(search_dir: Option<&Path>) -> Result<PathBuf, AudioError> {
    let dir = match search_dir {
        Some(dir) => dir.to_path_buf(),
        None => env_search_dir()
            .or_else(|| {
                env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(Path::to_path_buf))
            })
            .ok_or_else(|| {
                AudioError::OrtLibraryMissing(
                    "no search directory (pass one or set DSH_SHERPA_LIB_DIR)".to_string(),
                )
            })?,
    };
    let candidate = dir.join(onnxruntime_library_name());
    if candidate.is_file() {
        Ok(candidate)
    } else {
        Err(AudioError::OrtLibraryMissing(format!(
            "{} (expected {})",
            dir.display(),
            onnxruntime_library_name()
        )))
    }
}

/// Build or reuse the process-wide ONNX Runtime environment.
///
/// The environment is created only after the dynamic library has been resolved and loaded, so a
/// missing file produces a clear [`AudioError::OrtLibraryMissing`] instead of an opaque panic.
pub fn ensure_ort_environment(
    search_dir: Option<&Path>,
) -> Result<&'static Environment, AudioError> {
    if let Some(environment) = ENVIRONMENT.get() {
        return Ok(environment);
    }
    let guard = INIT_LOCK
        .lock()
        .map_err(|_| AudioError::Ort("onnxruntime initialization lock was poisoned".to_string()))?;
    if let Some(environment) = ENVIRONMENT.get() {
        return Ok(environment);
    }
    let library = resolve_onnxruntime_library(search_dir)?;
    let path = library.display().to_string();
    let builder = ort::init_from(&library).map_err(|error| AudioError::OrtLoad {
        path: path.clone(),
        reason: error.to_string(),
    })?;
    let environment = builder.build().map_err(|error| AudioError::OrtLoad {
        path: path.clone(),
        reason: error.to_string(),
    })?;
    let _ = ENVIRONMENT.set(environment);
    drop(guard);
    ENVIRONMENT.get().ok_or_else(|| {
        AudioError::Ort("failed to initialize the onnxruntime environment".to_string())
    })
}
