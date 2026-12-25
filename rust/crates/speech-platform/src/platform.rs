//! What each operating system needs the GPU path to do differently.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use speech_protocol::{GpuBackend, PlatformId};

use crate::android::{
    android_library_path, is_android_host, link_android_libraries, prepare_bionic_toolchain,
    toolchain_root_for, ANDROID_LIBRARY_DIRECTORIES,
};
use crate::image::is_usable_binary as image_is_usable_binary;
use crate::process::{
    list_processes as process_list_processes, process_command_line,
    terminate_tree as process_terminate_tree, ProcessEntry,
};
use crate::tool::{self, VulkanTools};

/// Host facts the GPU path may point at an unpacked runtime and toolchain.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_runtime_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_toolchain_root: Option<PathBuf>,
}

/// Whether a runtime is compiled here or supplied ready-made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeSource {
    Build,
    External,
}

/// Which runtime wins when both a supplied one and a build are available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimePreference {
    SuppliedFirst,
    BuildFirst,
}

/// Arguments the resident server takes beyond the ones every platform gets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerTuning {
    pub ubatch: Option<u32>,
    pub warmup: Option<bool>,
    pub mmproj_offload: Option<bool>,
    pub parallel: Option<u32>,
}

/// What a configure step needs to know about the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigureContext {
    pub backend: GpuBackend,
    pub amd_targets: Option<String>,
    pub hipcc: Option<String>,
    pub cuda_architecture: Option<String>,
    pub msvc: bool,
}

/// A compiler that targets a different runtime than the one running the build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossToolchain {
    pub cc: PathBuf,
    pub cxx: PathBuf,
    pub toolchain_file: PathBuf,
    pub root: PathBuf,
}

/// The host OS family without Android folding.
pub(crate) fn host_os_platform() -> PlatformId {
    if cfg!(target_os = "windows") {
        PlatformId::Windows
    } else if cfg!(target_os = "macos") {
        PlatformId::Darwin
    } else {
        PlatformId::Linux
    }
}

/// The platform id of the current host, folding Android PRoot to Android.
#[must_use]
pub fn current_platform_id() -> PlatformId {
    let base = host_os_platform();
    if base == PlatformId::Linux && is_android_host() {
        PlatformId::Android
    } else {
        base
    }
}

fn current_environment() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

/// Everything the GPU path needs from the operating system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformProfile {
    id: PlatformId,
    config: PlatformConfig,
}

impl PlatformProfile {
    /// Build a profile for a platform with default configuration.
    #[must_use]
    pub fn new(id: PlatformId) -> Self {
        Self {
            id,
            config: PlatformConfig::default(),
        }
    }

    /// Build a profile for a platform with explicit configuration.
    #[must_use]
    pub fn with_config(id: PlatformId, config: PlatformConfig) -> Self {
        Self { id, config }
    }

    /// Detect the profile for the host this process is running on.
    #[must_use]
    pub fn detect() -> Self {
        Self::detect_with_config(PlatformConfig::default())
    }

    /// Detect the host profile and attach configuration.
    #[must_use]
    pub fn detect_with_config(config: PlatformConfig) -> Self {
        let id = current_platform_id();
        Self { id, config }
    }

    /// Platform id, for logs and tests.
    #[must_use]
    pub fn id(&self) -> PlatformId {
        self.id
    }

    /// Configuration carried by this profile.
    #[must_use]
    pub fn config(&self) -> &PlatformConfig {
        &self.config
    }

    /// Whether a runtime is compiled here or supplied ready-made.
    #[must_use]
    pub fn runtime_source(&self) -> RuntimeSource {
        RuntimeSource::Build
    }

    /// Which runtime wins when both a supplied one and a build are available.
    #[must_use]
    pub fn runtime_preference(&self) -> RuntimePreference {
        if self.id == PlatformId::Android {
            RuntimePreference::BuildFirst
        } else {
            RuntimePreference::SuppliedFirst
        }
    }

    /// Suffix an executable carries here.
    #[must_use]
    pub fn executable_suffix(&self) -> &'static str {
        if self.id == PlatformId::Windows {
            ".exe"
        } else {
            ""
        }
    }

    /// Environment variable name holding the shared-library search path.
    #[must_use]
    pub fn library_path_var(&self) -> &'static str {
        match self.id {
            PlatformId::Windows => "PATH",
            PlatformId::Darwin => "DYLD_LIBRARY_PATH",
            PlatformId::Linux | PlatformId::Android => "LD_LIBRARY_PATH",
        }
    }

    /// Environment entries that let a runtime find its own libraries.
    #[must_use]
    pub fn library_environment(
        &self,
        binary_dir: &Path,
        extra_dirs: &[PathBuf],
    ) -> BTreeMap<String, String> {
        let key = self.library_path_var();
        let existing = std::env::var(key).ok();
        self.library_environment_with(existing.as_deref(), binary_dir, extra_dirs)
    }

    /// Library environment with an explicitly supplied existing value (for tests).
    #[must_use]
    pub fn library_environment_with(
        &self,
        existing: Option<&str>,
        binary_dir: &Path,
        extra_dirs: &[PathBuf],
    ) -> BTreeMap<String, String> {
        let key = self.library_path_var();
        let mut entries: Vec<String> = Vec::new();
        if !binary_dir.as_os_str().is_empty() {
            entries.push(binary_dir.to_string_lossy().into_owned());
        }
        for directory in extra_dirs {
            if !directory.as_os_str().is_empty() {
                entries.push(directory.to_string_lossy().into_owned());
            }
        }
        if let Some(runtime) = &self.config.gpu_runtime_dir {
            let runtime_lib = runtime.join("lib").to_string_lossy().into_owned();
            if !entries.contains(&runtime_lib) {
                entries.push(runtime_lib);
            }
        }
        if self.id == PlatformId::Android {
            entries.extend(
                ANDROID_LIBRARY_DIRECTORIES
                    .iter()
                    .map(|entry| (*entry).to_string()),
            );
        }
        if let Some(existing) = existing {
            if !existing.is_empty() {
                entries.push(existing.to_string());
            }
        }
        let separator = if self.id == PlatformId::Windows {
            ";"
        } else {
            ":"
        };
        BTreeMap::from([(key.to_string(), entries.join(separator))])
    }

    /// Extra environment for probe commands.
    #[must_use]
    pub fn probe_environment(&self, runtime_directory: Option<&Path>) -> BTreeMap<String, String> {
        if self.id != PlatformId::Android {
            return BTreeMap::new();
        }
        let runtime = runtime_directory.or(self.config.gpu_runtime_dir.as_deref());
        let existing = std::env::var("LD_LIBRARY_PATH").ok();
        android_library_path(runtime, existing.as_deref(), None)
    }

    /// Extra arguments for the resident server.
    #[must_use]
    pub fn server_tuning(&self) -> ServerTuning {
        match self.id {
            PlatformId::Linux | PlatformId::Windows => ServerTuning {
                parallel: Some(2),
                ..ServerTuning::default()
            },
            PlatformId::Darwin => ServerTuning {
                parallel: Some(1),
                ..ServerTuning::default()
            },
            PlatformId::Android => ServerTuning {
                ubatch: Some(128),
                warmup: Some(false),
                mmproj_offload: Some(false),
                parallel: Some(2),
            },
        }
    }

    /// Terms to actually send to a model.
    #[must_use]
    pub fn hotword_limit(&self, terms: &[String]) -> Vec<String> {
        if self.id == PlatformId::Android {
            terms.iter().take(32).cloned().collect()
        } else {
            terms.to_vec()
        }
    }

    /// Locate a command the way the target platform's shell would.
    #[must_use]
    pub fn which(&self, command: &str, environment: &BTreeMap<String, String>) -> Option<PathBuf> {
        tool::which(command, environment, self.id)
    }

    /// Command line of one process.
    #[must_use]
    pub fn command_line(&self, pid: u32) -> Option<String> {
        process_command_line(pid, self.id)
    }

    /// Processes whose executable matches a name.
    #[must_use]
    pub fn processes(&self, executable: &str) -> Vec<ProcessEntry> {
        process_list_processes(executable, self.id)
    }

    /// Stop a process and its children.
    pub async fn terminate_tree(&self, pid: u32, grace_ms: u64) -> bool {
        process_terminate_tree(pid, grace_ms).await
    }

    /// Whether a file is a runnable image for this platform.
    #[must_use]
    pub fn is_usable_binary(&self, path: &Path) -> bool {
        image_is_usable_binary(path, self.id)
    }

    /// Alias matching the baseline profile method name.
    #[must_use]
    pub fn is_runnable_image(&self, path: &Path) -> bool {
        self.is_usable_binary(path)
    }

    /// The cross-compiler a host cannot build with its own compiler needs.
    pub fn toolchain(&self, scratch_directory: &Path) -> io::Result<Option<CrossToolchain>> {
        if self.id != PlatformId::Android {
            return Ok(None);
        }
        let environment = current_environment();
        let root = toolchain_root_for(Some(&self.config), &environment);
        Ok(Some(prepare_bionic_toolchain(scratch_directory, &root)?))
    }

    /// Finish the runtime once it is built.
    pub fn after_build(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        if self.id != PlatformId::Android {
            return Ok(Vec::new());
        }
        let environment = current_environment();
        let root = toolchain_root_for(Some(&self.config), &environment);
        link_android_libraries(directory, &root, |path| path.exists())
    }

    /// Extra configure arguments for a backend build.
    #[must_use]
    pub fn configure_arguments(&self, context: &ConfigureContext) -> Vec<String> {
        match self.id {
            PlatformId::Windows => {
                let mut arguments = Vec::new();
                if context.backend == GpuBackend::Hip && context.hipcc.is_some() {
                    if let Some(hipcc) = &context.hipcc {
                        arguments.push(format!("-DCMAKE_C_COMPILER={hipcc}"));
                        arguments.push(format!("-DCMAKE_CXX_COMPILER={hipcc}"));
                    }
                } else if context.msvc {
                    arguments.push(String::from("-DCMAKE_C_COMPILER=cl"));
                    arguments.push(String::from("-DCMAKE_CXX_COMPILER=cl"));
                }
                if context.backend == GpuBackend::Hip {
                    if let Some(targets) = &context.amd_targets {
                        arguments.push(format!("-DAMDGPU_TARGETS={targets}"));
                        arguments.push(format!("-DGPU_TARGETS={targets}"));
                    }
                }
                if context.backend == GpuBackend::Cuda {
                    if let Some(architecture) = &context.cuda_architecture {
                        arguments.push(format!("-DCMAKE_CUDA_ARCHITECTURES={architecture}"));
                    }
                }
                arguments
            }
            PlatformId::Android => {
                if context.backend != GpuBackend::OpenCl {
                    return Vec::new();
                }
                let environment = current_environment();
                let root = toolchain_root_for(Some(&self.config), &environment);
                let toolchain_opencl = root.join("lib").join("libOpenCL.so");
                let library = if toolchain_opencl.exists() {
                    toolchain_opencl
                } else {
                    PathBuf::from("/vendor/lib64/libOpenCL.so")
                };
                let mut arguments = vec![format!("-DOpenCL_LIBRARY={}", library.display())];
                let include = root.join("include");
                if include.exists() {
                    arguments.push(format!("-DOpenCL_INCLUDE_DIR={}", include.display()));
                }
                arguments
            }
            PlatformId::Linux | PlatformId::Darwin => Vec::new(),
        }
    }

    /// Extra build arguments, such as the configuration a multi-config generator needs.
    #[must_use]
    pub fn build_arguments(&self) -> Vec<String> {
        if self.id == PlatformId::Windows {
            vec![String::from("--config"), String::from("Release")]
        } else {
            Vec::new()
        }
    }

    /// CMake arguments that select a generator capable of compiling GPU code.
    #[must_use]
    pub fn generator_arguments(
        &self,
        build_environment: Option<&BTreeMap<String, String>>,
    ) -> Option<Vec<String>> {
        if self.id != PlatformId::Windows {
            return Some(Vec::new());
        }
        let mut environment = current_environment();
        if let Some(overrides) = build_environment {
            for (key, value) in overrides {
                environment.insert(key.clone(), value.clone());
            }
        }
        let search_path = build_environment
            .and_then(|values| values.get("PATH").or_else(|| values.get("Path")))
            .cloned()
            .or_else(|| std::env::var("PATH").ok())
            .or_else(|| std::env::var("Path").ok());
        if let Some(path) = search_path {
            environment.insert(String::from("PATH"), path);
        }
        if tool::which("ninja", &environment, PlatformId::Windows).is_some() {
            return Some(vec![String::from("-G"), String::from("Ninja")]);
        }
        if tool::which("nmake", &environment, PlatformId::Windows).is_some() {
            return Some(vec![String::from("-G"), String::from("NMake Makefiles")]);
        }
        None
    }

    /// Environment a build needs, when the host process is not enough.
    #[must_use]
    pub fn build_environment(&self) -> Option<BTreeMap<String, String>> {
        if self.id != PlatformId::Windows {
            return None;
        }
        let environment = current_environment();
        tool::windows_build_environment(&environment)
    }

    /// Directory holding the ROCm tools, when this platform has them.
    #[must_use]
    pub fn rocm_bin(&self) -> Option<PathBuf> {
        let environment = current_environment();
        tool::rocm_bin(&environment, self.id)
    }

    /// Directory holding the CUDA tools, when this platform has them.
    #[must_use]
    pub fn cuda_bin(&self) -> Option<PathBuf> {
        let environment = current_environment();
        tool::cuda_bin(&environment, self.id)
    }

    /// Vulkan tools a source build needs.
    #[must_use]
    pub fn vulkan_tools(&self) -> VulkanTools {
        let environment = current_environment();
        tool::vulkan_tools(&environment, self.id)
    }

    /// Device memory from the detailed Vulkan report.
    #[must_use]
    pub fn vulkan_heap_bytes(&self, tool: Option<&str>) -> u64 {
        let environment = current_environment();
        tool::vulkan_heap_bytes(tool, &environment)
    }

    /// Read the integer-dot-product feature of the Vulkan device.
    #[must_use]
    pub fn vulkan_integer_dot_product(&self, tool: Option<&str>) -> Option<bool> {
        let environment = current_environment();
        tool::vulkan_integer_dot_product(tool, &environment)
    }
}
