//! `libloading` loader for `sherpa-onnx-c-api` and its companion `onnxruntime`.

use std::env;
use std::ffi::c_char;
use std::path::{Path, PathBuf};

use libloading::Library;

use crate::error::SherpaError;
use crate::ffi::*;

/// Names of the C API entry points bound by [`SherpaApi`].
pub const REQUIRED_SYMBOLS: &[&str] = &[
    "SherpaOnnxCreateOfflineRecognizer",
    "SherpaOnnxDestroyOfflineRecognizer",
    "SherpaOnnxCreateOfflineStream",
    "SherpaOnnxCreateOfflineStreamWithHotwords",
    "SherpaOnnxDestroyOfflineStream",
    "SherpaOnnxAcceptWaveformOffline",
    "SherpaOnnxDecodeOfflineStream",
    "SherpaOnnxGetOfflineStreamResult",
    "SherpaOnnxDestroyOfflineRecognizerResult",
];

/// File name of the sherpa-onnx C API library for the current platform.
pub fn sherpa_library_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "sherpa-onnx-c-api.dll"
    } else if cfg!(target_os = "macos") {
        "libsherpa-onnx-c-api.dylib"
    } else {
        "libsherpa-onnx-c-api.so"
    }
}

/// File name of the companion ONNX Runtime library for the current platform.
pub fn onnxruntime_library_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "onnxruntime.dll"
    } else if cfg!(target_os = "macos") {
        "libonnxruntime.dylib"
    } else {
        "libonnxruntime.so"
    }
}

fn env_search_dir() -> Option<PathBuf> {
    env::var_os("DSH_SHERPA_LIB_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Resolve the sherpa-onnx C API library path.
///
/// An explicit `search_dir` is authoritative (a missing file there is an error); otherwise
/// `DSH_SHERPA_LIB_DIR` and then the current executable's directory are tried.
pub fn resolve_sherpa_library(search_dir: Option<&Path>) -> Result<PathBuf, SherpaError> {
    let dir = match search_dir {
        Some(dir) => dir.to_path_buf(),
        None => env_search_dir()
            .or_else(|| {
                env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(Path::to_path_buf))
            })
            .ok_or_else(|| {
                SherpaError::LibraryMissing(
                    "no search directory (pass one or set DSH_SHERPA_LIB_DIR)".to_string(),
                )
            })?,
    };
    let candidate = dir.join(sherpa_library_name());
    if candidate.is_file() {
        Ok(candidate)
    } else {
        Err(SherpaError::LibraryMissing(format!(
            "{} (expected {})",
            dir.display(),
            sherpa_library_name()
        )))
    }
}

/// Locate the `onnxruntime` shared library sitting next to the sherpa-onnx C API library.
pub fn resolve_companion_onnxruntime(library_path: &Path) -> Option<PathBuf> {
    let candidate = library_path.parent()?.join(onnxruntime_library_name());
    candidate.is_file().then_some(candidate)
}

pub type CreateOfflineRecognizerFn = unsafe extern "C" fn(
    *const SherpaOnnxOfflineRecognizerConfig,
) -> *const SherpaOnnxOfflineRecognizer;
pub type DestroyOfflineRecognizerFn = unsafe extern "C" fn(*const SherpaOnnxOfflineRecognizer);
pub type CreateOfflineStreamFn =
    unsafe extern "C" fn(*const SherpaOnnxOfflineRecognizer) -> *const SherpaOnnxOfflineStream;
pub type CreateOfflineStreamWithHotwordsFn = unsafe extern "C" fn(
    *const SherpaOnnxOfflineRecognizer,
    *const c_char,
)
    -> *const SherpaOnnxOfflineStream;
pub type DestroyOfflineStreamFn = unsafe extern "C" fn(*const SherpaOnnxOfflineStream);
pub type AcceptWaveformOfflineFn =
    unsafe extern "C" fn(*const SherpaOnnxOfflineStream, i32, *const f32, i32);
pub type DecodeOfflineStreamFn =
    unsafe extern "C" fn(*const SherpaOnnxOfflineRecognizer, *const SherpaOnnxOfflineStream);
pub type GetOfflineStreamResultFn =
    unsafe extern "C" fn(
        *const SherpaOnnxOfflineStream,
    ) -> *const SherpaOnnxOfflineRecognizerResult;
pub type DestroyOfflineRecognizerResultFn =
    unsafe extern "C" fn(*const SherpaOnnxOfflineRecognizerResult);

/// Loaded sherpa-onnx library plus the resolved C API function table.
pub struct SherpaApi {
    _library: Library,
    _companion: Option<Library>,
    library_path: PathBuf,
    companion_path: Option<PathBuf>,
    pub(crate) create_offline_recognizer: CreateOfflineRecognizerFn,
    pub(crate) destroy_offline_recognizer: DestroyOfflineRecognizerFn,
    pub(crate) create_offline_stream: CreateOfflineStreamFn,
    pub(crate) create_offline_stream_with_hotwords: CreateOfflineStreamWithHotwordsFn,
    pub(crate) destroy_offline_stream: DestroyOfflineStreamFn,
    pub(crate) accept_waveform_offline: AcceptWaveformOfflineFn,
    pub(crate) decode_offline_stream: DecodeOfflineStreamFn,
    pub(crate) get_offline_stream_result: GetOfflineStreamResultFn,
    pub(crate) destroy_offline_recognizer_result: DestroyOfflineRecognizerResultFn,
}

fn load_symbol<T: Copy>(library: &Library, name: &'static [u8]) -> Result<T, SherpaError> {
    // SAFETY: callers request the exact C signature of the named symbol from the pinned 1.13.8 ABI.
    match unsafe { library.get::<T>(name) } {
        Ok(symbol) => Ok(*symbol),
        Err(_) => {
            let text = String::from_utf8_lossy(name)
                .trim_end_matches('\0')
                .to_string();
            Err(SherpaError::MissingSymbol(text))
        }
    }
}

impl SherpaApi {
    /// Load the C API from `search_dir` (or `DSH_SHERPA_LIB_DIR` / the executable directory).
    pub fn load(search_dir: Option<&Path>) -> Result<Self, SherpaError> {
        let library_path = resolve_sherpa_library(search_dir)?;
        let companion_path = resolve_companion_onnxruntime(&library_path);
        let companion = match companion_path.as_ref() {
            Some(path) => Some(
                // SAFETY: preloading the exact companion library keeps one ORT instance in the process.
                unsafe { Library::new(path) }.map_err(|error| SherpaError::Load {
                    path: path.display().to_string(),
                    reason: error.to_string(),
                })?,
            ),
            None => None,
        };
        // SAFETY: the resolved path exists and is the sherpa-onnx C API shared library.
        let library =
            unsafe { Library::new(&library_path) }.map_err(|error| SherpaError::Load {
                path: library_path.display().to_string(),
                reason: error.to_string(),
            })?;
        let create_offline_recognizer: CreateOfflineRecognizerFn =
            load_symbol(&library, b"SherpaOnnxCreateOfflineRecognizer\0")?;
        let destroy_offline_recognizer: DestroyOfflineRecognizerFn =
            load_symbol(&library, b"SherpaOnnxDestroyOfflineRecognizer\0")?;
        let create_offline_stream: CreateOfflineStreamFn =
            load_symbol(&library, b"SherpaOnnxCreateOfflineStream\0")?;
        let create_offline_stream_with_hotwords: CreateOfflineStreamWithHotwordsFn =
            load_symbol(&library, b"SherpaOnnxCreateOfflineStreamWithHotwords\0")?;
        let destroy_offline_stream: DestroyOfflineStreamFn =
            load_symbol(&library, b"SherpaOnnxDestroyOfflineStream\0")?;
        let accept_waveform_offline: AcceptWaveformOfflineFn =
            load_symbol(&library, b"SherpaOnnxAcceptWaveformOffline\0")?;
        let decode_offline_stream: DecodeOfflineStreamFn =
            load_symbol(&library, b"SherpaOnnxDecodeOfflineStream\0")?;
        let get_offline_stream_result: GetOfflineStreamResultFn =
            load_symbol(&library, b"SherpaOnnxGetOfflineStreamResult\0")?;
        let destroy_offline_recognizer_result: DestroyOfflineRecognizerResultFn =
            load_symbol(&library, b"SherpaOnnxDestroyOfflineRecognizerResult\0")?;
        Ok(Self {
            _library: library,
            _companion: companion,
            library_path,
            companion_path,
            create_offline_recognizer,
            destroy_offline_recognizer,
            create_offline_stream,
            create_offline_stream_with_hotwords,
            destroy_offline_stream,
            accept_waveform_offline,
            decode_offline_stream,
            get_offline_stream_result,
            destroy_offline_recognizer_result,
        })
    }

    /// Resolved path of the loaded `sherpa-onnx-c-api` library.
    pub fn library_path(&self) -> &Path {
        &self.library_path
    }

    /// Resolved path of the preloaded companion `onnxruntime` library, when present.
    pub fn companion_path(&self) -> Option<&Path> {
        self.companion_path.as_deref()
    }

    /// Symbol names required by this wrapper (all were resolved if `load` succeeded).
    pub fn bound_symbols(&self) -> &'static [&'static str] {
        REQUIRED_SYMBOLS
    }
}
