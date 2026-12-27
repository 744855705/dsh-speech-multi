//! GPU backend detection aligned with `src/gpu/backend.ts`.

use std::collections::{BTreeMap, HashMap};
use std::io::Read as _;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use speech_platform::{hidden_command, PlatformProfile, RuntimePreference};
use speech_protocol::{GpuBackend, PlatformId};

use crate::spec::DeviceCapabilities;

/// What kind of device a probe found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    Discrete,
    Integrated,
    Software,
}

/// One device as a driver reported it, before any filtering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDevice {
    pub name: String,
    pub vram_bytes: u64,
    pub kind: Option<DeviceKind>,
}

impl RawDevice {
    #[must_use]
    pub fn kind(&self) -> DeviceKind {
        self.kind.unwrap_or_else(|| kind_from_name(&self.name))
    }
}

/// Which class of device a machine may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceClass {
    Auto,
    Discrete,
    Integrated,
}

/// A usable GPU selected by detection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuDevice {
    pub backend: GpuBackend,
    pub name: String,
    pub vram_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<DeviceCapabilities>,
}

const INTEGRATED_PATTERNS: [&str; 10] = [
    "ryzen",
    "processor",
    "apu",
    "radeon(tm) graphics",
    "radeon graphics",
    "vega ",
    "uhd",
    "iris",
    "adreno",
    "mali",
];

/// Whether a device name belongs to an integrated GPU.
#[must_use]
pub fn is_integrated_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    INTEGRATED_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
}

/// Class implied by a name.
#[must_use]
pub fn kind_from_name(name: &str) -> DeviceKind {
    if is_integrated_name(name) {
        DeviceKind::Integrated
    } else {
        DeviceKind::Discrete
    }
}

fn usable_device_memory(reported: u64, system_memory_bytes: u64, integrated: bool) -> u64 {
    if reported > 0 {
        return reported;
    }
    if integrated {
        system_memory_bytes / 2
    } else {
        0
    }
}

/// Choose one device out of what the probes found.
#[must_use]
pub fn pick_device(
    devices: &[RawDevice],
    preference: DeviceClass,
    system_memory_bytes: u64,
) -> Option<RawDevice> {
    let normalized: Vec<RawDevice> = devices
        .iter()
        .filter(|device| device.kind() != DeviceKind::Software)
        .map(|device| RawDevice {
            name: device.name.clone(),
            vram_bytes: usable_device_memory(
                device.vram_bytes,
                system_memory_bytes,
                device.kind() == DeviceKind::Integrated,
            ),
            kind: Some(device.kind()),
        })
        .filter(|device| device.vram_bytes > 0)
        .collect();
    let largest = |list: &[RawDevice]| -> Option<RawDevice> {
        list.iter().max_by_key(|device| device.vram_bytes).cloned()
    };
    match preference {
        DeviceClass::Discrete => largest(
            &normalized
                .iter()
                .filter(|device| device.kind() == DeviceKind::Discrete)
                .cloned()
                .collect::<Vec<_>>(),
        ),
        DeviceClass::Integrated => largest(
            &normalized
                .iter()
                .filter(|device| device.kind() == DeviceKind::Integrated)
                .cloned()
                .collect::<Vec<_>>(),
        ),
        DeviceClass::Auto => {
            let discrete = normalized
                .iter()
                .filter(|device| device.kind() == DeviceKind::Discrete)
                .cloned()
                .collect::<Vec<_>>();
            if let Some(device) = largest(&discrete) {
                return Some(device);
            }
            let integrated = normalized
                .iter()
                .filter(|device| device.kind() == DeviceKind::Integrated)
                .cloned()
                .collect::<Vec<_>>();
            largest(&integrated)
        }
    }
}

fn probe(program: &Path, args: &[&str], environment: &BTreeMap<String, String>) -> Option<String> {
    let mut command = hidden_command(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (key, value) in environment {
        command.env(key, value);
    }
    let mut child = command.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let mut stdout = stdout;
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };
    let text = reader.join().ok()?;
    status.success().then_some(text)
}

fn number_field(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

fn rocm_devices(platform: &PlatformProfile) -> Option<Vec<RawDevice>> {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Some(bin) = platform.rocm_bin() {
        candidates.push(bin.join("rocm-smi"));
    }
    candidates.push(std::path::PathBuf::from("rocm-smi"));
    let mut stdout = None;
    for candidate in candidates {
        if let Some(text) = probe(
            &candidate,
            &["--showmeminfo", "vram", "--showproductname", "--json"],
            &BTreeMap::new(),
        ) {
            stdout = Some(text);
            break;
        }
    }
    let parsed: serde_json::Value = serde_json::from_str(stdout.as_deref()?).ok()?;
    let object = parsed.as_object()?;
    let mut devices = Vec::new();
    for value in object.values() {
        let Some(record) = value.as_object() else {
            continue;
        };
        let Some(vram) = record.get("VRAM Total Memory (B)").and_then(number_field) else {
            continue;
        };
        if vram == 0 {
            continue;
        }
        let name = record
            .get("Card Series")
            .and_then(serde_json::Value::as_str)
            .filter(|text| !text.is_empty())
            .unwrap_or("AMD GPU")
            .to_string();
        let kind = kind_from_name(&name);
        devices.push(RawDevice {
            name,
            vram_bytes: vram,
            kind: Some(kind),
        });
    }
    (!devices.is_empty()).then_some(devices)
}

/// Parse the device blocks `hipInfo` prints.
#[must_use]
pub fn parse_hip_info(stdout: &str) -> Option<Vec<RawDevice>> {
    let mut devices = Vec::new();
    for block in stdout.split("device#").skip(1) {
        let mut name = None;
        let mut vram = None;
        for line in block.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("Name:") {
                name = Some(rest.trim().to_string());
            } else if let Some(rest) = trimmed.strip_prefix("totalGlobalMem:") {
                let number = rest
                    .split_whitespace()
                    .next()
                    .and_then(|text| text.parse::<f64>().ok());
                if let Some(gb) = number {
                    if gb > 0.0 {
                        vram = Some((gb * 1024.0 * 1024.0 * 1024.0).round() as u64);
                    }
                }
            }
        }
        if let (Some(name), Some(bytes)) = (name, vram) {
            let kind = kind_from_name(&name);
            devices.push(RawDevice {
                name,
                vram_bytes: bytes,
                kind: Some(kind),
            });
        }
    }
    (!devices.is_empty()).then_some(devices)
}

fn windows_hip_devices(platform: &PlatformProfile) -> Option<Vec<RawDevice>> {
    let bin = platform.rocm_bin()?;
    let stdout = probe(&bin.join("hipInfo.exe"), &[], &BTreeMap::new())?;
    parse_hip_info(&stdout)
}

fn cuda_devices(platform: &PlatformProfile) -> Option<Vec<RawDevice>> {
    platform.cuda_bin()?;
    let stdout = probe(
        Path::new("nvidia-smi"),
        &[
            "--query-gpu=name,memory.total",
            "--format=csv,noheader,nounits",
        ],
        &BTreeMap::new(),
    )?;
    let mut devices = Vec::new();
    for line in stdout.trim().lines() {
        let mut parts = line.split(',').map(str::trim);
        let Some(name) = parts.next() else {
            continue;
        };
        let Some(mib) = parts.next().and_then(|text| text.parse::<u64>().ok()) else {
            continue;
        };
        if name.is_empty() || mib == 0 {
            continue;
        }
        let kind = kind_from_name(name);
        devices.push(RawDevice {
            name: name.to_string(),
            vram_bytes: mib * 1024 * 1024,
            kind: Some(kind),
        });
    }
    (!devices.is_empty()).then_some(devices)
}

fn parse_mib_max(block: &str) -> u64 {
    let tokens: Vec<&str> = block.split_whitespace().collect();
    let mut largest = 0u64;
    for window in tokens.windows(2) {
        if window[1].starts_with("MiB") {
            if let Ok(value) = window[0]
                .trim_matches(|c: char| !c.is_ascii_digit())
                .parse::<u64>()
            {
                largest = largest.max(value * 1024 * 1024);
            }
        }
    }
    largest
}

fn vulkan_devices(platform: &PlatformProfile) -> Option<Vec<RawDevice>> {
    let tool = platform.vulkan_tools().vulkaninfo?;
    let text = probe(
        &tool,
        &["--summary"],
        &platform.probe_environment(platform.config().gpu_runtime_dir.as_deref()),
    )?;
    let mut blocks: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("GPU") && trimmed.trim_end().ends_with(':') && !current.is_empty() {
            blocks.push(std::mem::take(&mut current));
        }
        current.push_str(line);
        current.push('\n');
    }
    if !current.is_empty() {
        blocks.push(current);
    }
    let mut devices = Vec::new();
    for block in blocks {
        let mut name = None;
        let mut device_type = String::new();
        for line in block.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("deviceName") {
                if let Some(value) = rest.split_once('=') {
                    name = Some(value.1.trim().to_string());
                }
            } else if let Some(rest) = trimmed.strip_prefix("deviceType") {
                if let Some(value) = rest.split_once('=') {
                    device_type = value.1.trim().to_string();
                }
            }
        }
        let Some(name) = name else {
            continue;
        };
        let kind = if device_type.contains("INTEGRATED") {
            DeviceKind::Integrated
        } else if device_type.contains("CPU") {
            DeviceKind::Software
        } else {
            DeviceKind::Discrete
        };
        let mut vram = parse_mib_max(&block);
        if vram == 0 && kind == DeviceKind::Discrete {
            vram = platform.vulkan_heap_bytes(tool.to_str());
        }
        devices.push(RawDevice {
            name,
            vram_bytes: vram,
            kind: Some(kind),
        });
    }
    (!devices.is_empty()).then_some(devices)
}

/// Parse the device list llama.cpp prints for its OpenCL backend.
#[must_use]
pub fn parse_opencl_devices(stdout: &str) -> Option<Vec<RawDevice>> {
    let mut devices = Vec::new();
    for line in stdout.lines() {
        let Some(index) = line.find("GPUOpenCL:") else {
            continue;
        };
        let rest = line[index + "GPUOpenCL:".len()..].trim();
        let Some((name, tail)) = rest.rsplit_once('(') else {
            continue;
        };
        let Some(mib_part) = tail.split(',').next() else {
            continue;
        };
        let Some(mib) = mib_part
            .trim()
            .strip_suffix("MiB")
            .and_then(|text| text.trim().parse::<u64>().ok())
        else {
            continue;
        };
        if mib == 0 || name.trim().is_empty() {
            continue;
        }
        let name = name.trim().to_string();
        let kind = kind_from_name(&name);
        devices.push(RawDevice {
            name,
            vram_bytes: mib * 1024 * 1024,
            kind: Some(kind),
        });
    }
    (!devices.is_empty()).then_some(devices)
}

fn opencl_devices(platform: &PlatformProfile, binary: Option<&Path>) -> Option<Vec<RawDevice>> {
    let binary = binary?;
    let text = probe(
        binary,
        &["--list-devices"],
        &platform.probe_environment(platform.config().gpu_runtime_dir.as_deref()),
    )?;
    parse_opencl_devices(&text)
}

/// Parse the memory string the macOS profiler prints, such as `4 GB` or `1536 MB`.
#[must_use]
pub fn parse_mac_memory(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    let (number, unit) = trimmed.split_once(' ')?;
    let number = number.parse::<f64>().ok()?;
    let scale = match unit.to_ascii_uppercase().as_str() {
        "GB" => 1024.0 * 1024.0 * 1024.0,
        "MB" => 1024.0 * 1024.0,
        _ => return None,
    };
    Some((number * scale).round() as u64)
}

/// Parse GPUs as macOS reports them.
#[must_use]
pub fn parse_mac_devices(
    stdout: &str,
    unified: bool,
    system_memory_bytes: u64,
) -> Option<Vec<RawDevice>> {
    let parsed: serde_json::Value = serde_json::from_str(stdout).ok()?;
    let entries = parsed.get("SPDisplaysDataType")?.as_array()?;
    let mut devices = Vec::new();
    for entry in entries {
        let Some(record) = entry.as_object() else {
            continue;
        };
        let Some(name) = record
            .get("sppci_model")
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        let nominal = record
            .get("spdisplays_vram")
            .or_else(|| record.get("_spdisplays_vram"))
            .and_then(serde_json::Value::as_str)
            .and_then(parse_mac_memory)
            .unwrap_or(0);
        let vram_bytes = if unified {
            (system_memory_bytes as f64 * 0.9).floor() as u64
        } else {
            (nominal as f64 * 0.9).floor() as u64
        };
        let shared = record.contains_key("spdisplays_vram_shared");
        let builtin = record.get("sppci_bus").and_then(serde_json::Value::as_str)
            == Some("spdisplays_builtin");
        let kind = if unified || shared || builtin {
            DeviceKind::Integrated
        } else {
            DeviceKind::Discrete
        };
        devices.push(RawDevice {
            name: name.to_string(),
            vram_bytes,
            kind: Some(kind),
        });
    }
    (!devices.is_empty()).then_some(devices)
}

fn metal_devices() -> Option<Vec<RawDevice>> {
    let text = probe(
        Path::new("system_profiler"),
        &["SPDisplaysDataType", "-json"],
        &BTreeMap::new(),
    )?;
    let unified = cfg!(all(target_os = "macos", target_arch = "aarch64"));
    let memory = total_system_memory();
    parse_mac_devices(&text, unified, memory)
}

fn total_system_memory() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    if let Some(kb) = rest
                        .split_whitespace()
                        .next()
                        .and_then(|value| value.parse::<u64>().ok())
                    {
                        return kb * 1024;
                    }
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(text) = probe(Path::new("sysctl"), &["-n", "hw.memsize"], &BTreeMap::new()) {
            if let Ok(value) = text.trim().parse::<u64>() {
                if value > 0 {
                    return value;
                }
            }
        }
    }
    0
}

/// Compute capability of the first NVIDIA card, in the form CMake wants.
#[must_use]
pub fn cuda_architecture() -> Option<String> {
    let stdout = probe(
        Path::new("nvidia-smi"),
        &["--query-gpu=compute_cap", "--format=csv,noheader"],
        &BTreeMap::new(),
    )?;
    let value = stdout.trim().lines().next()?.trim().to_string();
    let valid = value.split_once('.').is_some_and(|(left, right)| {
        !left.is_empty()
            && !right.is_empty()
            && left.chars().all(|c| c.is_ascii_digit())
            && right.chars().all(|c| c.is_ascii_digit())
    });
    valid.then_some(value)
}

/// The GPU architectures a ROCm build must target.
#[must_use]
pub fn amd_gpu_targets(platform: &PlatformProfile, device_name: Option<&str>) -> Option<String> {
    let bin = platform.rocm_bin()?;
    if platform.id() == PlatformId::Windows {
        let stdout = probe(&bin.join("hipInfo.exe"), &[], &BTreeMap::new())?;
        let mut found: Vec<String> = Vec::new();
        for block in stdout.split("device#").skip(1) {
            if let Some(wanted) = device_name {
                if !block.contains(wanted) {
                    continue;
                }
            }
            for line in block.lines() {
                if let Some(rest) = line.trim().strip_prefix("gcnArchName:") {
                    let arch = rest.trim();
                    if arch.starts_with("gfx") && !found.iter().any(|item| item == arch) {
                        found.push(arch.to_string());
                    }
                }
            }
        }
        return (!found.is_empty()).then(|| found.join(";"));
    }
    let mut found: Vec<String> = Vec::new();
    for program in [bin.join("rocm_agent_enumerator"), bin.join("rocminfo")] {
        let Some(text) = probe(&program, &[], &BTreeMap::new()) else {
            continue;
        };
        for line in text.lines() {
            let trimmed = line.trim();
            let candidate = trimmed
                .strip_prefix("Name:")
                .map(str::trim)
                .unwrap_or(trimmed);
            if candidate.starts_with("gfx")
                && candidate.chars().all(|c| c.is_ascii_alphanumeric())
                && !found.iter().any(|item| item == candidate)
            {
                found.push(candidate.to_string());
            }
        }
        if !found.is_empty() {
            break;
        }
    }
    (!found.is_empty()).then(|| found.join(";"))
}

fn gpu_for_backend(
    backend: GpuBackend,
    prefer: Option<GpuBackend>,
    platform: &PlatformProfile,
    device_class: DeviceClass,
    system_memory_bytes: u64,
    opencl_binary: Option<&Path>,
) -> Option<GpuDevice> {
    let devices: Vec<RawDevice> = match backend {
        GpuBackend::Metal => {
            if platform.id() != PlatformId::Darwin {
                return None;
            }
            metal_devices()?
        }
        GpuBackend::Hip => {
            if platform.id() == PlatformId::Darwin || platform.rocm_bin().is_none() {
                return None;
            }
            if platform.id() == PlatformId::Windows {
                windows_hip_devices(platform)?
            } else {
                rocm_devices(platform)?
            }
        }
        GpuBackend::Cuda => {
            if platform.id() == PlatformId::Darwin {
                return None;
            }
            cuda_devices(platform)?
        }
        GpuBackend::Vulkan => {
            if platform.runtime_preference() == RuntimePreference::BuildFirst {
                return None;
            }
            let tools = platform.vulkan_tools();
            tools.vulkaninfo.as_ref()?;
            // A source build needs glslc; a supplied runtime carries its backend already built.
            if tools.glslc.is_none() && platform.config().gpu_runtime_dir.is_none() {
                return None;
            }
            vulkan_devices(platform)?
        }
        GpuBackend::OpenCl => opencl_devices(platform, opencl_binary)?,
    };
    let _ = prefer;
    let picked = pick_device(&devices, device_class, system_memory_bytes)?;
    let capabilities = if backend == GpuBackend::Vulkan {
        platform
            .vulkan_integer_dot_product(
                platform
                    .vulkan_tools()
                    .vulkaninfo
                    .as_ref()
                    .and_then(|path| path.to_str()),
            )
            .map(|value| DeviceCapabilities {
                integer_dot_product: Some(value),
            })
    } else {
        None
    };
    Some(GpuDevice {
        backend,
        name: picked.name,
        vram_bytes: picked.vram_bytes,
        capabilities,
    })
}

/// Probe the machine for a usable GPU.
#[must_use]
pub fn detect_gpu(
    prefer: Option<GpuBackend>,
    platform: &PlatformProfile,
    device_class: DeviceClass,
    system_memory_bytes: u64,
    opencl_binary: Option<&Path>,
) -> Option<GpuDevice> {
    let mut order: Vec<GpuBackend> = Vec::new();
    if let Some(preferred) = prefer {
        order.push(preferred);
    }
    for backend in [
        GpuBackend::Metal,
        GpuBackend::Hip,
        GpuBackend::Cuda,
        GpuBackend::Vulkan,
        GpuBackend::OpenCl,
    ] {
        if !order.contains(&backend) {
            order.push(backend);
        }
    }
    for backend in order {
        if let Some(device) = gpu_for_backend(
            backend,
            prefer,
            platform,
            device_class,
            system_memory_bytes,
            opencl_binary,
        ) {
            return Some(device);
        }
    }
    None
}

fn detection_cache() -> &'static Mutex<HashMap<String, Option<GpuDevice>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<GpuDevice>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clear the detection cache (tests and explicit re-probes).
pub fn reset_detection_cache() {
    if let Ok(mut cache) = detection_cache().lock() {
        cache.clear();
    }
}

/// Cached GPU detection so one startup probes the machine only once.
#[must_use]
pub fn detect_gpu_cached(
    prefer: Option<GpuBackend>,
    platform: &PlatformProfile,
    device_class: DeviceClass,
    system_memory_bytes: u64,
    opencl_binary: Option<&Path>,
) -> Option<GpuDevice> {
    let key = format!(
        "{prefer:?}|{:?}|{device_class:?}|{system_memory_bytes}|{opencl_binary:?}",
        platform.id()
    );
    if let Ok(cache) = detection_cache().lock() {
        if let Some(value) = cache.get(&key) {
            return value.clone();
        }
    }
    let detected = detect_gpu(
        prefer,
        platform,
        device_class,
        system_memory_bytes,
        opencl_binary,
    );
    if let Ok(mut cache) = detection_cache().lock() {
        cache.insert(key, detected.clone());
    }
    detected
}
