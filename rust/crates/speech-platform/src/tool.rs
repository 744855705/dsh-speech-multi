//! Command lookup, tool location and platform environment helpers.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use speech_protocol::PlatformId;

use crate::process::probe;
#[cfg(windows)]
use crate::process::hidden_command;

/// Environment entries worth taking from a developer command prompt.
const BUILD_VARIABLES: [&str; 6] = [
    "PATH",
    "INCLUDE",
    "LIB",
    "LIBPATH",
    "VCToolsInstallDir",
    "WindowsSdkDir",
];

fn get_case_insensitive<'map>(
    environment: &'map BTreeMap<String, String>,
    key: &str,
) -> Option<&'map String> {
    environment
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value)
}

/// Names a command can have on a platform.
#[must_use]
pub fn executable_names(
    command: &str,
    environment: &BTreeMap<String, String>,
    platform: PlatformId,
) -> Vec<String> {
    if platform != PlatformId::Windows {
        return vec![command.to_string()];
    }
    let path_ext = get_case_insensitive(environment, "PATHEXT")
        .map(String::as_str)
        .unwrap_or(".EXE;.CMD;.BAT;.COM");
    path_ext
        .split(';')
        .filter(|extension| !extension.is_empty())
        .map(|extension| format!("{command}{}", extension.to_ascii_lowercase()))
        .collect()
}

/// Look a command up the way the shell would.
#[must_use]
pub fn which(
    command: &str,
    environment: &BTreeMap<String, String>,
    platform: PlatformId,
) -> Option<PathBuf> {
    let extensions = executable_names(command, environment, platform);
    let path_value = get_case_insensitive(environment, "PATH")?;
    let separator = if platform == PlatformId::Windows {
        ';'
    } else {
        ':'
    };
    for directory in path_value.split(separator) {
        if directory.is_empty() {
            continue;
        }
        for name in &extensions {
            let candidate = Path::new(directory).join(name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

/// How to find one external tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolSearch {
    /// File name without an extension.
    pub command: String,
    /// Environment variables holding the install root and the subdirectory the binary lives in.
    pub roots: Vec<ToolRoot>,
    /// Roots whose children are versioned installs, newest first.
    pub versioned_roots: Vec<VersionedRoot>,
    /// Conventional bin directories, tried last.
    pub conventional: Vec<PathBuf>,
}

/// One install-root search entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRoot {
    pub variable: String,
    pub subdirectory: String,
}

impl ToolRoot {
    /// Build a root search entry.
    #[must_use]
    pub fn new(variable: &str, subdirectory: &str) -> Self {
        Self {
            variable: variable.to_string(),
            subdirectory: subdirectory.to_string(),
        }
    }
}

/// One versioned-root search entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionedRoot {
    pub path: PathBuf,
    pub subdirectory: String,
}

/// Locate an external tool wherever the platform hides it.
#[must_use]
pub fn locate_tool(
    search: &ToolSearch,
    environment: &BTreeMap<String, String>,
    platform: PlatformId,
) -> Option<PathBuf> {
    let names = executable_names(&search.command, environment, platform);
    let first_under = |directory: &Path| -> Option<PathBuf> {
        names
            .iter()
            .map(|name| directory.join(name))
            .find(|candidate| candidate.exists())
    };
    for root in &search.roots {
        let Some(value) = environment.get(&root.variable) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        if let Some(found) = first_under(&Path::new(value).join(&root.subdirectory)) {
            return Some(found);
        }
    }
    if let Some(found) = which(&search.command, environment, platform) {
        return Some(found);
    }
    for root in &search.versioned_roots {
        let Ok(entries) = std::fs::read_dir(&root.path) else {
            continue;
        };
        let mut versions: Vec<String> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        versions.sort_by(|left, right| compare_versions(left, right));
        versions.reverse();
        for version in versions {
            if let Some(found) = first_under(&root.path.join(version).join(&root.subdirectory)) {
                return Some(found);
            }
        }
    }
    for directory in &search.conventional {
        if let Some(found) = first_under(directory) {
            return Some(found);
        }
    }
    None
}

/// Conventional locations per platform, tried only after the environment and PATH say nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConventionalLocations {
    pub rocm: Vec<PathBuf>,
    pub cuda: Vec<PathBuf>,
    pub vulkan: Vec<PathBuf>,
    pub rocm_versioned: Vec<PathBuf>,
}

/// Conventional tool locations for one platform.
#[must_use]
pub fn conventional_for(platform: PlatformId) -> ConventionalLocations {
    match platform {
        PlatformId::Windows => ConventionalLocations {
            rocm: Vec::new(),
            cuda: Vec::new(),
            vulkan: Vec::new(),
            rocm_versioned: vec![PathBuf::from(r"C:\Program Files\AMD\ROCm")],
        },
        PlatformId::Darwin => ConventionalLocations::default(),
        PlatformId::Linux | PlatformId::Android => ConventionalLocations {
            rocm: vec![PathBuf::from("/opt/rocm/bin")],
            cuda: vec![
                PathBuf::from("/usr/local/cuda/bin"),
                PathBuf::from("/opt/cuda/bin"),
            ],
            vulkan: vec![PathBuf::from("/usr/bin"), PathBuf::from("/usr/local/bin")],
            rocm_versioned: Vec::new(),
        },
    }
}

/// Find the directory holding the ROCm tools.
#[must_use]
pub fn rocm_bin(environment: &BTreeMap<String, String>, platform: PlatformId) -> Option<PathBuf> {
    let conventional = conventional_for(platform);
    let hipcc = locate_tool(
        &ToolSearch {
            command: String::from("hipcc"),
            roots: vec![
                ToolRoot::new("HIP_PATH", "bin"),
                ToolRoot::new("ROCM_PATH", "bin"),
                ToolRoot::new("VIRTUAL_ENV", "Scripts"),
                ToolRoot::new("VIRTUAL_ENV", "bin"),
            ],
            versioned_roots: conventional
                .rocm_versioned
                .iter()
                .map(|path| VersionedRoot {
                    path: path.clone(),
                    subdirectory: String::from("bin"),
                })
                .collect(),
            conventional: conventional.rocm.clone(),
        },
        environment,
        platform,
    )?;
    hipcc.parent().map(Path::to_path_buf)
}

/// Find the CUDA toolkit binary directory.
#[must_use]
pub fn cuda_bin(environment: &BTreeMap<String, String>, platform: PlatformId) -> Option<PathBuf> {
    let conventional = conventional_for(platform);
    let nvcc = locate_tool(
        &ToolSearch {
            command: String::from("nvcc"),
            roots: vec![
                ToolRoot::new("CUDA_PATH", "bin"),
                ToolRoot::new("CUDA_HOME", "bin"),
            ],
            versioned_roots: Vec::new(),
            conventional: conventional.cuda,
        },
        environment,
        platform,
    )?;
    nvcc.parent().map(Path::to_path_buf)
}

/// Paths to the Vulkan tools a source build needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VulkanTools {
    pub glslc: Option<PathBuf>,
    pub vulkaninfo: Option<PathBuf>,
}

/// Locate the Vulkan tools a source build needs.
#[must_use]
pub fn vulkan_tools(environment: &BTreeMap<String, String>, platform: PlatformId) -> VulkanTools {
    let conventional = conventional_for(platform);
    let search = |command: &str| -> Option<PathBuf> {
        locate_tool(
            &ToolSearch {
                command: command.to_string(),
                roots: vec![ToolRoot::new("VULKAN_SDK", "bin")],
                versioned_roots: Vec::new(),
                conventional: conventional.vulkan.clone(),
            },
            environment,
            platform,
        )
    };
    VulkanTools {
        glslc: search("glslc"),
        vulkaninfo: search("vulkaninfo"),
    }
}

/// Compare two version-like directory names numerically.
#[must_use]
pub fn compare_versions(left: &str, right: &str) -> Ordering {
    fn parse_part(part: &str) -> Option<i64> {
        let digits: String = part
            .chars()
            .take_while(|character| character.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            None
        } else {
            digits.parse::<i64>().ok()
        }
    }
    let parts = |value: &str| -> Vec<Option<i64>> {
        value.split(['.', '-', '_']).map(parse_part).collect()
    };
    let left_parts = parts(left);
    let right_parts = parts(right);
    let length = left_parts.len().max(right_parts.len());
    for index in 0..length {
        let a = left_parts.get(index).copied().unwrap_or(Some(0));
        let b = right_parts.get(index).copied().unwrap_or(Some(0));
        if let (Some(a), Some(b)) = (a, b) {
            if a != b {
                return a.cmp(&b);
            }
        }
    }
    left.cmp(right)
}

/// Largest device-local heap a full vulkaninfo run reports.
#[must_use]
pub fn parse_vulkan_heaps(stdout: &str) -> Option<u64> {
    let mut largest: Option<u64> = None;
    for block in stdout.split("memoryHeaps[").skip(1) {
        let Some((index_text, rest)) = block.split_once("]:") else {
            continue;
        };
        if index_text.is_empty()
            || !index_text
                .chars()
                .all(|character| character.is_ascii_digit())
        {
            continue;
        }
        if !rest.contains("DEVICE_LOCAL") {
            continue;
        }
        let Some(position) = rest.find("size") else {
            continue;
        };
        let after = rest[position + 4..].trim_start();
        let Some(after_equals) = after.strip_prefix('=') else {
            continue;
        };
        let digits: String = after_equals
            .trim_start()
            .chars()
            .take_while(|character| character.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            continue;
        }
        let Ok(bytes) = digits.parse::<u64>() else {
            continue;
        };
        if bytes > 0 && largest.is_none_or(|current| bytes > current) {
            largest = Some(bytes);
        }
    }
    largest
}

/// Device memory from the detailed Vulkan report.
#[must_use]
pub fn vulkan_heap_bytes(tool: Option<&str>, environment: &BTreeMap<String, String>) -> u64 {
    let command = tool.unwrap_or("vulkaninfo");
    let args: [String; 0] = [];
    probe(command, &args, Some(environment))
        .and_then(|stdout| parse_vulkan_heaps(&stdout))
        .unwrap_or(0)
}

/// Read the integer-dot-product feature of the Vulkan device.
#[must_use]
pub fn vulkan_integer_dot_product(
    tool: Option<&str>,
    environment: &BTreeMap<String, String>,
) -> Option<bool> {
    let command = tool.unwrap_or("vulkaninfo");
    let args: [String; 0] = [];
    let stdout = probe(command, &args, Some(environment))?;
    let lowered = stdout.to_ascii_lowercase();
    let marker = "shaderintegerdotproduct";
    let position = lowered.find(marker)?;
    let after = &lowered[position + marker.len()..];
    let equals = after.find('=')?;
    let value: String = after[equals + 1..]
        .trim_start()
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric())
        .collect();
    match value.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

#[cfg(windows)]
fn probe_cmd_call(batch: &Path, environment: &BTreeMap<String, String>) -> Option<String> {
    use std::os::windows::process::CommandExt as _;
    let mut command = hidden_command("cmd.exe");
    command.raw_arg(format!(
        "/c call \"{}\" -arch=amd64 -host_arch=amd64 && set",
        batch.display()
    ));
    command.stdin(std::process::Stdio::null());
    command.stderr(std::process::Stdio::null());
    command.envs(environment);
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(not(windows))]
fn probe_cmd_call(batch: &Path, environment: &BTreeMap<String, String>) -> Option<String> {
    probe(
        "cmd.exe",
        &[
            String::from("/c"),
            format!(
                "call \"{}\" -arch=amd64 -host_arch=amd64 && set",
                batch.display()
            ),
        ],
        Some(environment),
    )
}

/// Import the MSVC environment, if this machine has Visual Studio.
#[must_use]
pub fn windows_build_environment(
    environment: &BTreeMap<String, String>,
) -> Option<BTreeMap<String, String>> {
    let program_files = get_case_insensitive(environment, "ProgramFiles(x86)")
        .cloned()
        .unwrap_or_else(|| String::from(r"C:\Program Files (x86)"));
    let vswhere = Path::new(&program_files)
        .join("Microsoft Visual Studio")
        .join("Installer")
        .join("vswhere.exe");
    if !vswhere.exists() {
        return None;
    }
    let install = probe(
        &vswhere.to_string_lossy(),
        &[
            String::from("-latest"),
            String::from("-products"),
            String::from("*"),
            String::from("-property"),
            String::from("installationPath"),
        ],
        Some(environment),
    )?
    .trim()
    .to_string();
    if install.is_empty() {
        return None;
    }
    let command = Path::new(&install)
        .join("Common7")
        .join("Tools")
        .join("VsDevCmd.bat");
    if !command.exists() {
        return None;
    }
    let stdout = probe_cmd_call(&command, environment)?;
    let mut merged = BTreeMap::new();
    for line in stdout.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.is_empty() {
            continue;
        }
        let Some(wanted) = BUILD_VARIABLES
            .iter()
            .find(|variable| variable.eq_ignore_ascii_case(key))
        else {
            continue;
        };
        let existing = environment
            .keys()
            .find(|name| name.eq_ignore_ascii_case(wanted))
            .cloned()
            .unwrap_or_else(|| (*wanted).to_string());
        merged.insert(existing, value.to_string());
    }
    if merged.is_empty() {
        None
    } else {
        Some(merged)
    }
}
