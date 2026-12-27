//! Builds llama.cpp v1.2.0 from source per backend, with shared locks and old-tree cleanup.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};

use speech_assets::{asset_for, extract_zip, fetch_archive, PrepareConfig, ProgressCallback};
use speech_platform::{
    acquire_prepare_lock, hidden_command, hidden_tokio_command, ConfigureContext, PlatformProfile,
    PrepareLockOptions, PrepareWaitCallback, RuntimePreference,
};
use speech_protocol::{AssetManifest, CancellationToken, GpuBackend, SharedConfig};
use tokio::io::AsyncReadExt as _;

use crate::detect::{amd_gpu_targets, cuda_architecture};
use crate::host::host_profile_for;

/// Pinned runtime source, published beside the models.
pub const LLAMA_SOURCE_ARCHIVE: &str = "llama.cpp-1.2.0.zip";
/// Prefix of every directory this module owns inside the data root.
const SOURCE_PREFIX: &str = "llama.cpp-";

/// Version of the pinned runtime, taken from the archive name.
#[must_use]
pub fn llama_version() -> &'static str {
    "1.2.0"
}

/// Which runtime binary a build produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeKind {
    Server,
    Batch,
}

impl RuntimeKind {
    fn stem(self) -> &'static str {
        match self {
            Self::Server => "llama-server",
            Self::Batch => "llama-mtmd-cli",
        }
    }
}

/// Backend label used in directory names.
#[must_use]
pub fn backend_name(backend: GpuBackend) -> &'static str {
    match backend {
        GpuBackend::Metal => "metal",
        GpuBackend::Hip => "hip",
        GpuBackend::Cuda => "cuda",
        GpuBackend::Vulkan => "vulkan",
        GpuBackend::OpenCl => "opencl",
    }
}

/// Directory holding the extracted source for this version.
#[must_use]
pub fn source_directory(config: &SharedConfig) -> PathBuf {
    Path::new(&config.data_root)
        .join("gpu")
        .join(format!("{SOURCE_PREFIX}{}", llama_version()))
}

/// CMAKE build directory for one backend.
#[must_use]
pub fn build_directory(config: &SharedConfig, backend: GpuBackend) -> PathBuf {
    Path::new(&config.data_root).join("gpu").join(format!(
        "build-{}-{}",
        llama_version(),
        backend_name(backend)
    ))
}

const OUTPUT_DIRECTORIES: [&[&str]; 7] = [
    &["bin"],
    &["bin", "Release"],
    &["bin", "RelWithDebInfo"],
    &["bin", "Debug"],
    &["Release", "bin"],
    &["RelWithDebInfo", "bin"],
    &["Debug", "bin"],
];

/// Every path a runtime may have been written to.
#[must_use]
pub fn runtime_paths(
    config: &SharedConfig,
    backend: GpuBackend,
    kind: RuntimeKind,
) -> Vec<PathBuf> {
    let root = build_directory(config, backend);
    let file = format!(
        "{}{}",
        kind.stem(),
        host_profile_for(config).executable_suffix()
    );
    OUTPUT_DIRECTORIES
        .iter()
        .map(|segments| {
            let mut path = root.clone();
            for segment in segments.iter() {
                path.push(segment);
            }
            path.push(&file);
            path
        })
        .collect()
}

/// First candidate that exists, without touching the network.
#[must_use]
pub fn find_runtime_sync(
    config: &SharedConfig,
    backend: GpuBackend,
    kind: RuntimeKind,
) -> Option<PathBuf> {
    runtime_paths(config, backend, kind)
        .into_iter()
        .find(|candidate| candidate.exists())
}

async fn is_usable_binary(path: &Path, platform: &PlatformProfile) -> bool {
    let Ok(metadata) = tokio::fs::metadata(path).await else {
        return false;
    };
    metadata.is_file() && metadata.len() > 0 && platform.is_runnable_image(path)
}

async fn resolve_built_runtime(
    config: &SharedConfig,
    backend: GpuBackend,
    kind: RuntimeKind,
) -> Option<PathBuf> {
    let platform = host_profile_for(config);
    for candidate in runtime_paths(config, backend, kind) {
        if is_usable_binary(&candidate, &platform).await {
            return Some(candidate);
        }
    }
    None
}

/// Everything a runtime may be, in the order it should be tried.
#[must_use]
pub fn runtime_candidates(
    config: &SharedConfig,
    backend: GpuBackend,
    kind: RuntimeKind,
) -> Vec<PathBuf> {
    let profile = host_profile_for(config);
    let suffix = profile.executable_suffix();
    let stem = kind.stem();
    let from_build = runtime_paths(config, backend, kind);
    let mut from_offer = Vec::new();
    if let Some(binary) = &config.gpu_binary {
        from_offer.push(PathBuf::from(binary));
    }
    if let Some(runtime) = &config.gpu_runtime_dir {
        from_offer.push(
            Path::new(runtime)
                .join("bin")
                .join(format!("{stem}{suffix}")),
        );
    }
    if profile.runtime_preference() == RuntimePreference::BuildFirst {
        let mut all = from_build;
        all.extend(from_offer);
        all
    } else {
        let mut all = from_offer;
        all.extend(from_build);
        all
    }
}

/// Resolve the runtime binary, preferring any built or supplied one.
pub async fn resolve_runtime(
    config: &SharedConfig,
    backend: GpuBackend,
    kind: RuntimeKind,
) -> Option<PathBuf> {
    let platform = host_profile_for(config);
    for candidate in runtime_candidates(config, backend, kind) {
        if is_usable_binary(&candidate, &platform).await {
            return Some(candidate);
        }
    }
    None
}

/// CMake flags per backend.
#[must_use]
pub fn backend_flags(backend: GpuBackend) -> &'static [&'static str] {
    match backend {
        GpuBackend::Metal => &["-DGGML_METAL=ON", "-DCMAKE_BUILD_RPATH_USE_ORIGIN=ON"],
        GpuBackend::Hip => &["-DGGML_HIP=ON"],
        GpuBackend::Cuda => &["-DGGML_CUDA=ON"],
        GpuBackend::Vulkan => &["-DGGML_VULKAN=ON"],
        GpuBackend::OpenCl => &["-DGGML_OPENCL=ON", "-DGGML_VULKAN=OFF"],
    }
}

/// Build phase callback.
pub type StepCallback = Arc<dyn Fn(&str) + Send + Sync>;
/// Build notice callback.
pub type NoticeCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// Inputs for resolving the runtime binary.
pub struct BuildInput {
    pub config: SharedConfig,
    pub manifest: AssetManifest,
    pub backend: GpuBackend,
    pub device_name: Option<String>,
    pub cancellation: CancellationToken,
    pub on_step: Option<StepCallback>,
    pub on_progress: Option<ProgressCallback>,
    pub on_notice: Option<NoticeCallback>,
}

fn emit_step(input: &BuildInput, step: &str) {
    if let Some(callback) = &input.on_step {
        callback(step);
    }
}

fn waiting_callback(
    on_notice: Option<NoticeCallback>,
    fallback: &'static str,
) -> Option<PrepareWaitCallback> {
    on_notice.map(|notice| {
        let callback: PrepareWaitCallback = Arc::new(move |owner, _path| {
            let purpose = owner
                .and_then(|item| item.purpose.as_deref())
                .unwrap_or(fallback);
            let pid = owner
                .map(|item| item.pid.to_string())
                .unwrap_or_else(|| String::from("unknown"));
            notice(&format!(
                "speech-multi is waiting for {purpose} (pid {pid})"
            ));
        });
        callback
    })
}

fn build_mutex() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Resolve the runtime binary, compiling it when needed.
pub async fn ensure_llama_binary(input: &BuildInput) -> Result<PathBuf, String> {
    if let Some(binary) = &input.config.gpu_binary {
        return Ok(PathBuf::from(binary));
    }
    let profile = host_profile_for(&input.config);
    if profile.runtime_preference() != RuntimePreference::BuildFirst {
        if let Some(existing) =
            resolve_runtime(&input.config, input.backend, RuntimeKind::Server).await
        {
            return Ok(existing);
        }
    }
    if let (Some(server), Some(_batch)) = (
        resolve_built_runtime(&input.config, input.backend, RuntimeKind::Server).await,
        resolve_built_runtime(&input.config, input.backend, RuntimeKind::Batch).await,
    ) {
        return Ok(server);
    }
    let _guard = build_mutex().lock().await;
    if let (Some(server), Some(_batch)) = (
        resolve_built_runtime(&input.config, input.backend, RuntimeKind::Server).await,
        resolve_built_runtime(&input.config, input.backend, RuntimeKind::Batch).await,
    ) {
        return Ok(server);
    }
    let lock_name = format!("llama-{}", llama_version().replace(['.', '+'], "_"));
    let lock = acquire_prepare_lock(
        Path::new(&input.config.data_root),
        &lock_name,
        PrepareLockOptions {
            purpose: Some(format!(
                "build llama.cpp {} ({})",
                llama_version(),
                backend_name(input.backend)
            )),
            fields: BTreeMap::from([
                (
                    String::from("provider"),
                    serde_json::Value::String(String::from("llama.cpp")),
                ),
                (
                    String::from("backend"),
                    serde_json::Value::String(backend_name(input.backend).to_string()),
                ),
                (
                    String::from("version"),
                    serde_json::Value::String(llama_version().to_string()),
                ),
            ]),
            cancellation: Some(input.cancellation.clone()),
            on_waiting: waiting_callback(input.on_notice.clone(), "another llama.cpp preparation"),
            poll_ms: None,
        },
    )
    .await
    .map_err(|error| error.to_string())?;
    let result = compile_runtime(input).await;
    lock.release().await;
    match result {
        Ok(binary) => Ok(binary),
        Err(error) => {
            if profile.runtime_preference() != RuntimePreference::BuildFirst
                || input.cancellation.is_cancelled()
            {
                return Err(error);
            }
            if let Some(supplied) =
                resolve_runtime(&input.config, input.backend, RuntimeKind::Server).await
            {
                if let Some(notice) = &input.on_notice {
                    notice(&format!(
                        "speech-multi could not build the GPU runtime, using the supplied one: {error}"
                    ));
                }
                Ok(supplied)
            } else {
                Err(error)
            }
        }
    }
}

fn has_metal_compiler() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    hidden_command("xcrun")
        .args(["-sdk", "macosx", "-f", "metal"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

async fn forget_incompatible_cache(build: &Path, generator: &[String]) {
    let Ok(text) = tokio::fs::read_to_string(build.join("CMakeCache.txt")).await else {
        return;
    };
    let previous = text.lines().find_map(|line| {
        line.strip_prefix("CMAKE_GENERATOR:INTERNAL=")
            .map(str::trim)
            .map(str::to_string)
    });
    let Some(previous) = previous else {
        return;
    };
    let mut requested = String::from("Unix Makefiles");
    for index in 0..generator.len() {
        if generator[index] == "-G" {
            if let Some(value) = generator.get(index + 1) {
                requested = value.clone();
            }
            break;
        }
    }
    if previous != requested {
        let _ = tokio::fs::remove_dir_all(build).await;
    }
}

async fn read_tail<R: tokio::io::AsyncRead + Unpin>(mut reader: R) -> String {
    let mut tail = String::new();
    let mut buffer = [0u8; 4096];
    while let Ok(count) = reader.read(&mut buffer).await {
        if count == 0 {
            break;
        }
        tail.push_str(&String::from_utf8_lossy(&buffer[..count]));
        if tail.len() > 4000 {
            let mut cut = tail.len() - 4000;
            while !tail.is_char_boundary(cut) {
                cut += 1;
            }
            let trimmed = tail[cut..].to_string();
            tail = trimmed;
        }
    }
    tail
}

async fn wait_or_terminate(
    child: &mut tokio::process::Child,
    cancellation: &CancellationToken,
    cancelled_message: &str,
) -> Result<std::process::ExitStatus, String> {
    let pid = child.id();
    let wait = child.wait();
    tokio::pin!(wait);
    let termination = async {
        cancellation.cancelled().await;
        if let Some(pid) = pid {
            let platform = speech_platform::host_profile(None);
            let _ = platform.terminate_tree(pid, 5_000).await;
        }
    };
    tokio::pin!(termination);
    let mut terminated = false;
    let status = loop {
        tokio::select! {
            result = &mut wait => break result.map_err(|error| error.to_string())?,
            _ = &mut termination, if !terminated => { terminated = true; }
        }
    };
    if cancellation.is_cancelled() {
        Err(cancelled_message.to_string())
    } else {
        Ok(status)
    }
}

async fn run_command(
    command: &str,
    args: &[String],
    cancellation: &CancellationToken,
    environment: Option<&BTreeMap<String, String>>,
) -> Result<(), String> {
    if cancellation.is_cancelled() {
        return Err(String::from("speech-multi build cancelled"));
    }
    let mut process = hidden_tokio_command(command);
    process
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(environment) = environment {
        process.envs(environment);
    }
    let mut child = process
        .spawn()
        .map_err(|error| format!("speech-multi could not run {command}: {error}"))?;
    let stdout_task = child
        .stdout
        .take()
        .map(|reader| tokio::spawn(read_tail(reader)));
    let stderr_task = child
        .stderr
        .take()
        .map(|reader| tokio::spawn(read_tail(reader)));
    let status =
        wait_or_terminate(&mut child, cancellation, "speech-multi build cancelled").await?;
    let stdout = match stdout_task {
        Some(task) => task.await.unwrap_or_default(),
        None => String::new(),
    };
    let stderr = match stderr_task {
        Some(task) => task.await.unwrap_or_default(),
        None => String::new(),
    };
    if !status.success() {
        let tail = if stderr.trim().is_empty() {
            stdout
        } else {
            stderr
        };
        let excerpt: String = tail
            .trim()
            .chars()
            .rev()
            .take(1200)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        return Err(format!(
            "speech-multi {command} {} failed: {excerpt}",
            args.iter().take(3).cloned().collect::<Vec<_>>().join(" ")
        ));
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Move the unpacked source tree to the directory the build expects.
pub async fn adopt_source(root: &Path, source: &Path) -> Result<(), String> {
    let mut entries = tokio::fs::read_dir(root)
        .await
        .map_err(|error| error.to_string())?;
    let mut candidates = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| error.to_string())?
    {
        if !entry
            .file_type()
            .await
            .map(|kind| kind.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        let candidate = entry.path();
        if candidate.join("CMakeLists.txt").exists() {
            candidates.push(candidate);
        }
    }
    if candidates.is_empty() {
        return Err(format!(
            "{LLAMA_SOURCE_ARCHIVE} did not contain a directory with CMakeLists.txt"
        ));
    }
    if candidates.len() > 1 {
        return Err(format!(
            "{LLAMA_SOURCE_ARCHIVE} contains several source trees"
        ));
    }
    let candidate = candidates.remove(0);
    if candidate == source {
        return Ok(());
    }
    if source.exists() {
        tokio::fs::remove_dir_all(source)
            .await
            .map_err(|error| error.to_string())?;
    }
    copy_tree(&candidate, source).map_err(|error| error.to_string())?;
    let _ = tokio::fs::remove_dir_all(&candidate).await;
    if !source.join("CMakeLists.txt").exists() {
        return Err(format!(
            "speech-multi could not place the {LLAMA_SOURCE_ARCHIVE} sources at {}",
            source.display()
        ));
    }
    Ok(())
}

/// Remove builds and sources left over from a previous version.
pub async fn discard_other_versions(config: &SharedConfig) -> Vec<String> {
    let root = Path::new(&config.data_root).join("gpu");
    let current_source = format!("{SOURCE_PREFIX}{}", llama_version());
    let current_build = format!("build-{}-", llama_version());
    let mut removed = Vec::new();
    let Ok(mut entries) = tokio::fs::read_dir(&root).await else {
        return removed;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(file_type) = entry.file_type().await else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let owned = name.starts_with(SOURCE_PREFIX) || name.starts_with("build-");
        if !owned || name == current_source || name.starts_with(&current_build) {
            continue;
        }
        if tokio::fs::remove_dir_all(entry.path()).await.is_ok() {
            removed.push(name);
        }
    }
    removed
}

async fn compile_runtime(input: &BuildInput) -> Result<PathBuf, String> {
    if let Some(binary) = &input.config.gpu_binary {
        return Ok(PathBuf::from(binary));
    }
    let server = resolve_built_runtime(&input.config, input.backend, RuntimeKind::Server).await;
    let batch = resolve_built_runtime(&input.config, input.backend, RuntimeKind::Batch).await;
    if let (Some(server), Some(_)) = (server, batch) {
        return Ok(server);
    }
    if input.cancellation.is_cancelled() {
        return Err(String::from("speech-multi build cancelled"));
    }
    let root = Path::new(&input.config.data_root).join("gpu");
    tokio::fs::create_dir_all(&root)
        .await
        .map_err(|error| error.to_string())?;
    tokio::fs::create_dir_all(Path::new(&input.config.data_root).join(".cache"))
        .await
        .map_err(|error| error.to_string())?;
    let source = source_directory(&input.config);
    if !source.join("CMakeLists.txt").exists() {
        emit_step(input, "download");
        let record =
            asset_for(&input.manifest, LLAMA_SOURCE_ARCHIVE).map_err(|error| error.to_string())?;
        let prepare_config = PrepareConfig {
            data_root: PathBuf::from(&input.config.data_root),
            base_url: input.config.release_base_url.clone(),
            manifest: input.manifest.clone(),
            cancellation: input.cancellation.clone(),
            progress_interval_ms: input.config.progress_interval_ms,
            segments: Some(input.config.download_segments),
            on_progress: input.on_progress.clone(),
            on_notice: input.on_notice.clone(),
        };
        let archive = fetch_archive(&prepare_config, LLAMA_SOURCE_ARCHIVE, record)
            .await
            .map_err(|error| error.to_string())?;
        emit_step(input, "extract");
        if source.exists() {
            let _ = tokio::fs::remove_dir_all(&source).await;
        }
        extract_zip(&archive, &root).map_err(|error| error.to_string())?;
        adopt_source(&root, &source).await?;
    }
    if input.cancellation.is_cancelled() {
        return Err(String::from("speech-multi build cancelled"));
    }
    emit_step(input, "compile");
    if input.backend == GpuBackend::Metal && !has_metal_compiler() {
        return Err(String::from(
            "speech-multi needs the Metal shader compiler: install Xcode, then prepare again",
        ));
    }
    let build = build_directory(&input.config, input.backend);
    let platform = host_profile_for(&input.config);
    let environment = platform.build_environment();
    let generator = platform
        .generator_arguments(environment.as_ref())
        .ok_or_else(|| {
            String::from(
                "speech-multi needs ninja or nmake to build the GPU runtime on Windows; install one and prepare again",
            )
        })?;
    forget_incompatible_cache(&build, &generator).await;
    let toolchain = platform
        .toolchain(&root.join("toolchain"))
        .map_err(|error| error.to_string())?;
    let amd_targets = if input.backend == GpuBackend::Hip {
        amd_gpu_targets(&platform, input.device_name.as_deref())
    } else {
        None
    };
    let hipcc = platform.rocm_bin().map(|bin| {
        bin.join(format!("hipcc{}", platform.executable_suffix()))
            .to_string_lossy()
            .into_owned()
    });
    let cuda = if input.backend == GpuBackend::Cuda {
        cuda_architecture()
    } else {
        None
    };
    let mut configure: Vec<String> = vec![
        String::from("-S"),
        source.to_string_lossy().into_owned(),
        String::from("-B"),
        build.to_string_lossy().into_owned(),
    ];
    configure.extend(generator);
    configure.push(String::from("-DCMAKE_BUILD_TYPE=Release"));
    configure.push(String::from("-DLLAMA_CURL=OFF"));
    if let Some(toolchain) = &toolchain {
        configure.push(format!(
            "-DCMAKE_TOOLCHAIN_FILE={}",
            toolchain.toolchain_file.display()
        ));
    }
    configure.extend(
        backend_flags(input.backend)
            .iter()
            .map(|flag| (*flag).to_string()),
    );
    configure.extend(platform.configure_arguments(&ConfigureContext {
        backend: input.backend,
        amd_targets,
        hipcc,
        cuda_architecture: cuda,
        msvc: environment.is_some(),
    }));
    run_command(
        "cmake",
        &configure,
        &input.cancellation,
        environment.as_ref(),
    )
    .await?;
    let mut build_args: Vec<String> = vec![
        String::from("--build"),
        build.to_string_lossy().into_owned(),
        String::from("-j"),
        input.config.build_jobs.to_string(),
        String::from("--target"),
        String::from("llama-server"),
        String::from("llama-mtmd-cli"),
    ];
    build_args.extend(platform.build_arguments());
    run_command(
        "cmake",
        &build_args,
        &input.cancellation,
        environment.as_ref(),
    )
    .await?;
    let produced = resolve_built_runtime(&input.config, input.backend, RuntimeKind::Server).await;
    let Some(produced) = produced else {
        return Err(format!(
            "llama.cpp build finished without producing any of: {}",
            runtime_paths(&input.config, input.backend, RuntimeKind::Server)
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    };
    if resolve_built_runtime(&input.config, input.backend, RuntimeKind::Batch)
        .await
        .is_none()
    {
        return Err(format!(
            "llama.cpp build finished without producing any of: {}",
            runtime_paths(&input.config, input.backend, RuntimeKind::Batch)
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if let Some(parent) = produced.parent() {
        let _ = platform.after_build(parent);
    }
    let _ = discard_other_versions(&input.config).await;
    emit_step(input, "done");
    Ok(produced)
}
