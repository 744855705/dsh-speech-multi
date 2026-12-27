//! Builds the pinned CrispASR runtime from source and stages it atomically.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};

use speech_assets::{asset_for, extract_zip, fetch_archive, PrepareConfig, ProgressCallback};
use speech_gpu::{amd_gpu_targets, backend_flags, cuda_architecture, host_profile_for};
use speech_platform::{
    acquire_prepare_lock, hidden_tokio_command, ConfigureContext, PlatformProfile,
    PrepareLockOptions, PrepareWaitCallback,
};
use speech_protocol::{AssetManifest, CancellationToken, GpuBackend, PlatformId, SharedConfig};
use tokio::io::AsyncReadExt as _;

use crate::spec::mimo_binary_path;

/// CrispASR release this plugin's runtime build is pinned to.
pub const CRISPASR_VERSION: &str = "0.8.60";

/// One pinned source archive and where its single root directory is unpacked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MimoSourceArchive {
    pub name: &'static str,
    pub path: &'static str,
}

/// Release archives for CrispASR v0.8.60 and its two pinned submodules.
pub const MIMO_SOURCE_ARCHIVES: &[MimoSourceArchive] = &[
    MimoSourceArchive {
        name: "crispasr-v0.8.60.zip",
        path: "",
    },
    MimoSourceArchive {
        name: "ggml-b2c04a7.zip",
        path: "ggml",
    },
    MimoSourceArchive {
        name: "c2pa-audio-e40329b.zip",
        path: "third_party/c2pa-audio",
    },
];

/// Backends CrispASR can be compiled for by this plugin.
#[must_use]
pub fn supports_crisp_source_build(backend: GpuBackend) -> bool {
    matches!(
        backend,
        GpuBackend::Hip | GpuBackend::Cuda | GpuBackend::Vulkan
    )
}

/// Working root for source and compiler output.
#[must_use]
pub fn mimo_work_directory(config: &SharedConfig) -> PathBuf {
    Path::new(&config.data_root).join("crisp-work")
}

/// Directory holding the unpacked pinned source.
#[must_use]
pub fn mimo_source_directory(config: &SharedConfig) -> PathBuf {
    mimo_work_directory(config).join(format!("source-{CRISPASR_VERSION}"))
}

/// CMake build directory for one backend.
#[must_use]
pub fn mimo_build_directory(config: &SharedConfig, backend: GpuBackend) -> PathBuf {
    mimo_work_directory(config).join(format!(
        "build-{CRISPASR_VERSION}-{}",
        speech_gpu::build::backend_name(backend)
    ))
}

/// Default runtime directory managed by the plugin.
#[must_use]
pub fn mimo_runtime_directory(config: &SharedConfig) -> PathBuf {
    Path::new(&config.data_root).join("crisp")
}

/// Whether a binary is a runnable image for this platform.
#[must_use]
pub fn is_usable_crisp_binary(path: &Path, platform: &PlatformProfile) -> bool {
    path.is_file()
        && std::fs::metadata(path)
            .map(|metadata| metadata.len() > 0)
            .unwrap_or(false)
        && platform.is_runnable_image(path)
}

/// Build phase callback.
pub type StepCallback = Arc<dyn Fn(&str) + Send + Sync>;
/// Build notice callback.
pub type NoticeCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// Options for one local CrispASR build.
pub struct CrispBuildInput {
    pub config: SharedConfig,
    pub backend: GpuBackend,
    pub device_name: Option<String>,
    pub cancellation: CancellationToken,
    pub manifest: Option<AssetManifest>,
    pub on_step: Option<StepCallback>,
    pub on_progress: Option<ProgressCallback>,
    pub on_notice: Option<NoticeCallback>,
}

fn emit_step(input: &CrispBuildInput, step: &str) {
    if let Some(callback) = &input.on_step {
        callback(step);
    }
}

fn waiting_callback(on_notice: Option<NoticeCallback>) -> Option<PrepareWaitCallback> {
    on_notice.map(|notice| {
        let callback: PrepareWaitCallback = Arc::new(move |owner, _path| {
            let purpose = owner
                .and_then(|item| item.purpose.as_deref())
                .unwrap_or("another CrispASR preparation");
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

fn executable_name(platform: &PlatformProfile) -> String {
    format!("crispasr{}", platform.executable_suffix())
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

fn source_ready(source: &Path) -> bool {
    source.join("CMakeLists.txt").exists()
        && source.join("ggml").join("CMakeLists.txt").exists()
        && source
            .join("third_party")
            .join("c2pa-audio")
            .join("CMakeLists.txt")
            .exists()
}

async fn unpack_source(archive: &Path, destination: &Path, work: &Path) -> Result<(), String> {
    let suffix = speech_protocol::state_file::random_hex(6).map_err(|error| error.to_string())?;
    let temporary = work.join(format!(".unpack-{}-{suffix}", std::process::id()));
    if temporary.exists() {
        let _ = tokio::fs::remove_dir_all(&temporary).await;
    }
    tokio::fs::create_dir_all(&temporary)
        .await
        .map_err(|error| error.to_string())?;
    let result = async {
        extract_zip(archive, &temporary).map_err(|error| error.to_string())?;
        let mut entries = tokio::fs::read_dir(&temporary)
            .await
            .map_err(|error| error.to_string())?;
        let mut roots = Vec::new();
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|error| error.to_string())?
        {
            if entry
                .file_type()
                .await
                .map(|kind| kind.is_dir())
                .unwrap_or(false)
            {
                roots.push(entry.path());
            }
        }
        if roots.len() != 1 {
            return Err(format!(
                "speech-multi CrispASR source archive {} did not contain one root directory",
                archive.display()
            ));
        }
        if destination.exists() {
            tokio::fs::remove_dir_all(destination)
                .await
                .map_err(|error| error.to_string())?;
        }
        if let Some(parent) = destination.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| error.to_string())?;
        }
        copy_tree(&roots[0], destination).map_err(|error| error.to_string())?;
        Ok::<(), String>(())
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&temporary).await;
    result
}

async fn prepare_source(input: &CrispBuildInput, source: &Path) -> Result<(), String> {
    if source_ready(source) {
        return Ok(());
    }
    let manifest = input.manifest.as_ref().ok_or_else(|| {
        String::from(
            "speech-multi cannot download the CrispASR source: the release manifest is unavailable",
        )
    })?;
    let work = mimo_work_directory(&input.config);
    tokio::fs::create_dir_all(&work)
        .await
        .map_err(|error| error.to_string())?;
    tokio::fs::create_dir_all(Path::new(&input.config.data_root).join(".cache"))
        .await
        .map_err(|error| error.to_string())?;
    emit_step(input, "download");
    let prepare_config = PrepareConfig {
        data_root: PathBuf::from(&input.config.data_root),
        base_url: input.config.release_base_url.clone(),
        manifest: manifest.clone(),
        cancellation: input.cancellation.clone(),
        progress_interval_ms: input.config.progress_interval_ms,
        segments: Some(input.config.download_segments),
        on_progress: input.on_progress.clone(),
        on_notice: input.on_notice.clone(),
    };
    let mut files = Vec::new();
    for archive in MIMO_SOURCE_ARCHIVES {
        let record = asset_for(manifest, archive.name).map_err(|error| error.to_string())?;
        let file = fetch_archive(&prepare_config, archive.name, record)
            .await
            .map_err(|error| error.to_string())?;
        files.push((*archive, file));
    }
    emit_step(input, "extract");
    if source.exists() {
        let _ = tokio::fs::remove_dir_all(source).await;
    }
    for (archive, file) in files {
        if input.cancellation.is_cancelled() {
            return Err(String::from("speech-multi build cancelled"));
        }
        let destination = if archive.path.is_empty() {
            source.to_path_buf()
        } else {
            source.join(archive.path)
        };
        unpack_source(&file, &destination, &work).await?;
    }
    if !source_ready(source) {
        return Err(String::from(
            "speech-multi CrispASR source unpack is incomplete",
        ));
    }
    Ok(())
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
    environment: &BTreeMap<String, String>,
) -> Result<(), String> {
    if cancellation.is_cancelled() {
        return Err(String::from("speech-multi build cancelled"));
    }
    let mut child = hidden_tokio_command(command)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .envs(environment)
        .kill_on_drop(true)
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
            .take(1_200)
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

fn find_binary(build: &Path, platform: &PlatformProfile) -> Option<PathBuf> {
    let name = executable_name(platform);
    let candidates = [
        build.join("bin"),
        build.join("bin").join("Release"),
        build.join("bin").join("RelWithDebInfo"),
        build.join("bin").join("Debug"),
        build.to_path_buf(),
    ];
    candidates
        .into_iter()
        .map(|directory| directory.join(&name))
        .find(|candidate| candidate.exists())
}

fn collect_libraries(
    build: &Path,
    platform: &PlatformProfile,
    binary_directory: &Path,
) -> Vec<PathBuf> {
    let is_library = |name: &str| {
        if platform.id() == PlatformId::Windows {
            name.to_ascii_lowercase().ends_with(".dll")
        } else {
            name.starts_with("lib") && name.contains(".so")
        }
    };
    let mut found = Vec::new();
    for directory in [
        binary_directory.to_path_buf(),
        build.join("src"),
        build.join("ggml").join("src"),
    ] {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if let Some(name) = path.file_name().and_then(|value| value.to_str()) {
                    if is_library(name) {
                        found.push(path);
                    }
                }
            }
        }
    }
    found
}

pub async fn discard_old_crisp_work(config: &SharedConfig) -> Vec<String> {
    let work = mimo_work_directory(config);
    let current_source = format!("source-{CRISPASR_VERSION}");
    let current_build = format!("build-{CRISPASR_VERSION}-");
    let mut removed = Vec::new();
    let Ok(mut entries) = tokio::fs::read_dir(&work).await else {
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
        let old_source = name.starts_with("source-") && name != current_source;
        let old_build = name.starts_with("build-") && !name.starts_with(&current_build);
        if (old_source || old_build) && tokio::fs::remove_dir_all(entry.path()).await.is_ok() {
            removed.push(name);
        }
    }
    removed
}

async fn install_runtime(
    input: &CrispBuildInput,
    build: &Path,
    binary: &Path,
    platform: &PlatformProfile,
) -> Result<PathBuf, String> {
    let work = mimo_work_directory(&input.config);
    let backend = speech_gpu::build::backend_name(input.backend);
    let staging = work.join(format!("runtime-{CRISPASR_VERSION}-{backend}-staging"));
    if staging.exists() {
        let _ = tokio::fs::remove_dir_all(&staging).await;
    }
    tokio::fs::create_dir_all(&staging)
        .await
        .map_err(|error| error.to_string())?;
    let name = executable_name(platform);
    let staged_binary = staging.join(&name);
    tokio::fs::copy(binary, &staged_binary)
        .await
        .map_err(|error| error.to_string())?;
    if let Some(directory) = binary.parent() {
        for library in collect_libraries(build, platform, directory) {
            if let Some(file_name) = library.file_name() {
                let target = staging.join(file_name);
                if tokio::fs::copy(&library, &target).await.is_err() {
                    return Err(format!(
                        "speech-multi could not stage CrispASR library {}",
                        library.display()
                    ));
                }
            }
        }
    }
    if !is_usable_crisp_binary(&staged_binary, platform) {
        return Err(format!(
            "speech-multi CrispASR build finished without a runnable binary at {}",
            staged_binary.display()
        ));
    }
    let runtime = mimo_runtime_directory(&input.config);
    let previous = work.join(format!("runtime-{CRISPASR_VERSION}-{backend}-previous"));
    if previous.exists() {
        let _ = tokio::fs::remove_dir_all(&previous).await;
    }
    let had_runtime = runtime.exists();
    if had_runtime {
        tokio::fs::rename(&runtime, &previous)
            .await
            .map_err(|error| error.to_string())?;
    }
    if let Err(error) = tokio::fs::rename(&staging, &runtime).await {
        if had_runtime {
            let _ = tokio::fs::rename(&previous, &runtime).await;
        }
        return Err(error.to_string());
    }
    if had_runtime {
        let _ = tokio::fs::remove_dir_all(&previous).await;
    }
    let _ = discard_old_crisp_work(&input.config).await;
    Ok(runtime.join(name))
}

async fn build_once(input: &CrispBuildInput) -> Result<PathBuf, String> {
    let platform = host_profile_for(&input.config);
    if platform.id() == PlatformId::Darwin || platform.id() == PlatformId::Android {
        return Err(String::from(
            "speech-multi cannot build CrispASR on this host; set mimoBinary to a compatible runtime",
        ));
    }
    if input.backend == GpuBackend::Hip && platform.rocm_bin().is_none() {
        return Err(String::from(
            "speech-multi needs ROCm (rocmBin/hipconfig) to build CrispASR with HIP",
        ));
    }
    if input.backend == GpuBackend::Cuda && platform.cuda_bin().is_none() {
        return Err(String::from(
            "speech-multi needs the CUDA toolkit to build CrispASR with CUDA",
        ));
    }
    if input.backend == GpuBackend::Vulkan && platform.vulkan_tools().glslc.is_none() {
        return Err(String::from(
            "speech-multi needs glslc (Vulkan SDK) to build CrispASR with Vulkan",
        ));
    }
    if input.cancellation.is_cancelled() {
        return Err(String::from("speech-multi build cancelled"));
    }
    let work = mimo_work_directory(&input.config);
    tokio::fs::create_dir_all(&work)
        .await
        .map_err(|error| error.to_string())?;
    let source = mimo_source_directory(&input.config);
    prepare_source(input, &source).await?;
    if input.cancellation.is_cancelled() {
        return Err(String::from("speech-multi build cancelled"));
    }
    let environment_base = platform.build_environment();
    let mut environment: BTreeMap<String, String> = std::env::vars().collect();
    if let Some(overrides) = &environment_base {
        for (key, value) in overrides {
            environment.insert(key.clone(), value.clone());
        }
    }
    if input.backend == GpuBackend::Hip && platform.id() == PlatformId::Linux {
        if let Some(bin) = platform.rocm_bin() {
            environment.insert(String::from("HIP_PATH"), bin.to_string_lossy().into_owned());
        }
    }
    let generator = platform
        .generator_arguments(environment_base.as_ref())
        .ok_or_else(|| {
            String::from(
                "speech-multi needs ninja or nmake to build CrispASR on Windows; install one and prepare again",
            )
        })?;
    let build = mimo_build_directory(&input.config, input.backend);
    let toolchain = platform
        .toolchain(&work.join("toolchain"))
        .map_err(|error| error.to_string())?;
    let targets = if input.backend == GpuBackend::Hip {
        amd_gpu_targets(&platform, input.device_name.as_deref())
    } else {
        None
    };
    let cuda = if input.backend == GpuBackend::Cuda {
        cuda_architecture()
    } else {
        None
    };
    let hipcc = platform.rocm_bin().map(|bin| {
        bin.join(format!("hipcc{}", platform.executable_suffix()))
            .to_string_lossy()
            .into_owned()
    });
    let mut configure: Vec<String> = vec![
        String::from("-S"),
        source.to_string_lossy().into_owned(),
        String::from("-B"),
        build.to_string_lossy().into_owned(),
    ];
    configure.extend(generator);
    configure.extend(
        [
            "-DCMAKE_BUILD_TYPE=Release",
            "-DBUILD_SHARED_LIBS=ON",
            "-DGGML_BACKEND_DL=ON",
            "-DGGML_NATIVE=OFF",
            "-DGGML_CPU_ALL_VARIANTS=ON",
            "-DCRISPASR_BUILD_TESTS=OFF",
            "-DCRISPASR_BUILD_EXAMPLES=ON",
            "-DCRISPASR_BUILD_SERVER=OFF",
            "-DCRISPASR_OPUS=OFF",
            "-DCRISPASR_AMR=OFF",
            "-DCRISPASR_C2PA_FETCH=OFF",
        ]
        .iter()
        .map(|flag| (*flag).to_string()),
    );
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
        amd_targets: targets,
        hipcc,
        cuda_architecture: cuda,
        msvc: environment_base.is_some(),
    }));
    if input.backend == GpuBackend::Hip && platform.id() == PlatformId::Linux {
        if let Some(bin) = platform.rocm_bin() {
            if let Some(root) = bin.parent() {
                configure.push(format!("-DCMAKE_PREFIX_PATH={}", root.display()));
            }
        }
    }
    emit_step(input, "compile");
    run_command("cmake", &configure, &input.cancellation, &environment).await?;
    let mut build_args: Vec<String> = vec![
        String::from("--build"),
        build.to_string_lossy().into_owned(),
        String::from("-j"),
        input.config.build_jobs.to_string(),
        String::from("--target"),
        String::from("crispasr-cli"),
    ];
    build_args.extend(platform.build_arguments());
    run_command("cmake", &build_args, &input.cancellation, &environment).await?;
    let binary = find_binary(&build, &platform).ok_or_else(|| {
        format!(
            "speech-multi CrispASR build finished without producing {}",
            executable_name(&platform)
        )
    })?;
    let installed = install_runtime(input, &build, &binary, &platform).await?;
    emit_step(input, "done");
    Ok(installed)
}

/// Compile CrispASR once and stage the installed runtime.
pub async fn ensure_crisp_binary(input: &CrispBuildInput) -> Result<PathBuf, String> {
    if let Some(binary) = &input.config.mimo_binary {
        let path = PathBuf::from(binary);
        if !path.exists() {
            return Err(format!(
                "speech-multi CrispASR binary not found: {}",
                path.display()
            ));
        }
        return Ok(path);
    }
    if !supports_crisp_source_build(input.backend) {
        return Err(format!(
            "speech-multi cannot build CrispASR for the {} backend; set mimoBinary to a compatible runtime",
            speech_gpu::build::backend_name(input.backend)
        ));
    }
    let platform = host_profile_for(&input.config);
    let runtime = mimo_binary_path(&input.config);
    if is_usable_crisp_binary(&runtime, &platform) {
        return Ok(runtime);
    }
    let _guard = build_mutex().lock().await;
    if is_usable_crisp_binary(&runtime, &platform) {
        return Ok(runtime);
    }
    let lock_name = format!("crisp-{}", CRISPASR_VERSION.replace(['.', '+'], "_"));
    let lock = acquire_prepare_lock(
        Path::new(&input.config.data_root),
        &lock_name,
        PrepareLockOptions {
            purpose: Some(format!(
                "build CrispASR {CRISPASR_VERSION} ({})",
                speech_gpu::build::backend_name(input.backend)
            )),
            fields: BTreeMap::from([
                (
                    String::from("provider"),
                    serde_json::Value::String(String::from("crispasr")),
                ),
                (
                    String::from("backend"),
                    serde_json::Value::String(
                        speech_gpu::build::backend_name(input.backend).to_string(),
                    ),
                ),
                (
                    String::from("version"),
                    serde_json::Value::String(CRISPASR_VERSION.to_string()),
                ),
            ]),
            cancellation: Some(input.cancellation.clone()),
            on_waiting: waiting_callback(input.on_notice.clone()),
            poll_ms: None,
        },
    )
    .await
    .map_err(|error| error.to_string())?;
    let result = build_once(input).await;
    lock.release().await;
    result
}
