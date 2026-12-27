use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use speech_platform::{
    android_library_path, bionic_toolchain_file, compare_versions, current_command_marker,
    is_android_host_with, link_android_libraries, locate_tool, parse_vulkan_heaps,
    prepare_bionic_toolchain, process_alive, process_command_line,
    runtime_directory_from_environment, terminate_tree, windows_build_environment,
    with_supplied_runtime_for_host, ConfigureContext, PlatformConfig, PlatformId, PlatformProfile,
    ToolRoot, ToolSearch,
};
use speech_protocol::GpuBackend;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "dsh-speech-platform-{label}-{}-{}",
            std::process::id(),
            speech_protocol::random_hex(4)?
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn four_platforms_expose_expected_profile_values() {
    let linux = PlatformProfile::new(PlatformId::Linux);
    let darwin = PlatformProfile::new(PlatformId::Darwin);
    let windows = PlatformProfile::new(PlatformId::Windows);
    let android = PlatformProfile::new(PlatformId::Android);

    assert_eq!(linux.executable_suffix(), "");
    assert_eq!(windows.executable_suffix(), ".exe");
    assert_eq!(linux.library_path_var(), "LD_LIBRARY_PATH");
    assert_eq!(darwin.library_path_var(), "DYLD_LIBRARY_PATH");
    assert_eq!(windows.library_path_var(), "PATH");
    assert_eq!(android.library_path_var(), "LD_LIBRARY_PATH");
    assert_eq!(
        linux.runtime_preference(),
        speech_platform::RuntimePreference::SuppliedFirst
    );
    assert_eq!(
        android.runtime_preference(),
        speech_platform::RuntimePreference::BuildFirst
    );
    assert_eq!(linux.server_tuning().parallel, Some(2));
    assert_eq!(darwin.server_tuning().parallel, Some(1));
    let android_tuning = android.server_tuning();
    assert_eq!(android_tuning.ubatch, Some(128));
    assert_eq!(android_tuning.warmup, Some(false));
    assert_eq!(android_tuning.mmproj_offload, Some(false));
    let terms: Vec<String> = (0..40).map(|index| format!("term-{index}")).collect();
    assert_eq!(linux.hotword_limit(&terms).len(), 40);
    assert_eq!(android.hotword_limit(&terms).len(), 32);
}

#[test]
fn library_environment_orders_entries_with_platform_separator() {
    let linux = PlatformProfile::new(PlatformId::Linux);
    let environment = linux.library_environment_with(
        Some("/old/lib"),
        Path::new("/bin"),
        &[PathBuf::from("/extra/lib")],
    );
    assert_eq!(
        environment.get("LD_LIBRARY_PATH").map(String::as_str),
        Some("/bin:/extra/lib:/old/lib")
    );
    let windows = PlatformProfile::new(PlatformId::Windows);
    let environment = windows.library_environment_with(
        Some("C:\\old"),
        Path::new("C:\\bin"),
        &[PathBuf::from("C:\\extra")],
    );
    assert_eq!(
        environment.get("PATH").map(String::as_str),
        Some("C:\\bin;C:\\extra;C:\\old")
    );
    let android = PlatformProfile::with_config(
        PlatformId::Android,
        PlatformConfig {
            gpu_runtime_dir: Some(PathBuf::from("/runtime")),
            gpu_toolchain_root: None,
        },
    );
    let environment = android.library_environment_with(
        Some("/old"),
        Path::new("/bin"),
        &[PathBuf::from("/extra")],
    );
    assert_eq!(
        environment.get("LD_LIBRARY_PATH").map(String::as_str),
        Some("/bin:/extra:/runtime/lib:/system/lib64:/vendor/lib64:/vendor/lib64/hw:/old")
    );
    assert!(android
        .probe_environment(Some(Path::new("/runtime")))
        .contains_key("LD_LIBRARY_PATH"));
    assert!(linux.probe_environment(None).is_empty());
}

#[test]
fn which_handles_windows_case_insensitive_path_and_pathext() -> TestResult {
    let dir = TempDir::new("which")?;
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin)?;
    std::fs::write(bin.join("ninja.exe"), [])?;
    let windows = PlatformProfile::new(PlatformId::Windows);
    let environment = BTreeMap::from([
        (String::from("Path"), bin.to_string_lossy().into_owned()),
        (String::from("PATHEXT"), String::from(".EXE;.CMD")),
    ]);
    assert_eq!(
        windows.which("ninja", &environment),
        Some(bin.join("ninja.exe"))
    );
    let names = speech_platform::executable_names("ninja", &environment, PlatformId::Windows);
    assert_eq!(
        names,
        vec![String::from("ninja.exe"), String::from("ninja.cmd")]
    );
    let generator = windows.generator_arguments(Some(&environment));
    assert_eq!(
        generator,
        Some(vec![String::from("-G"), String::from("Ninja")])
    );
    let empty = TempDir::new("empty-which")?;
    let empty_env = BTreeMap::from([(
        String::from("Path"),
        empty.path().to_string_lossy().into_owned(),
    )]);
    assert_eq!(windows.which("ninja", &empty_env), None);
    assert_eq!(windows.generator_arguments(Some(&empty_env)), None);

    std::fs::write(bin.join("tool"), [])?;
    let linux = PlatformProfile::new(PlatformId::Linux);
    let linux_env = BTreeMap::from([(String::from("PATH"), bin.to_string_lossy().into_owned())]);
    assert_eq!(linux.which("tool", &linux_env), Some(bin.join("tool")));
    assert_eq!(linux.which("tool.exe", &linux_env), None);
    Ok(())
}

#[test]
fn with_supplied_runtime_only_folds_on_android() {
    let environment = BTreeMap::from([(
        String::from("DSH_GPU_RUNTIME"),
        String::from("/app/runtime"),
    )]);
    assert_eq!(
        runtime_directory_from_environment(&environment, false),
        None
    );
    assert_eq!(
        runtime_directory_from_environment(&environment, true),
        Some(PathBuf::from("/app/runtime"))
    );
    let folded = with_supplied_runtime_for_host(PlatformConfig::default(), &environment, true);
    assert_eq!(folded.gpu_runtime_dir, Some(PathBuf::from("/app/runtime")));
    let ignored = with_supplied_runtime_for_host(PlatformConfig::default(), &environment, false);
    assert_eq!(ignored.gpu_runtime_dir, None);
    let configured = PlatformConfig {
        gpu_runtime_dir: Some(PathBuf::from("/configured")),
        gpu_toolchain_root: None,
    };
    let kept = with_supplied_runtime_for_host(configured.clone(), &environment, true);
    assert_eq!(kept.gpu_runtime_dir, configured.gpu_runtime_dir);
    let empty = BTreeMap::from([(String::from("DSH_GPU_RUNTIME"), String::new())]);
    let unchanged = with_supplied_runtime_for_host(PlatformConfig::default(), &empty, true);
    assert_eq!(unchanged.gpu_runtime_dir, None);
}

fn write_elf_interpreter(path: &Path, interpreter: &str) -> TestResult {
    let mut data = vec![0u8; 64 + 56 + interpreter.len()];
    data[0..4].copy_from_slice(&[0x7f, 0x45, 0x4c, 0x46]);
    data[4] = 2;
    data[0x20..0x28].copy_from_slice(&64u64.to_le_bytes());
    data[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
    data[0x38..0x3a].copy_from_slice(&1u16.to_le_bytes());
    let ph = 64;
    data[ph..ph + 4].copy_from_slice(&3u32.to_le_bytes());
    data[ph + 8..ph + 16].copy_from_slice(&120u64.to_le_bytes());
    data[ph + 32..ph + 40].copy_from_slice(&(interpreter.len() as u64).to_le_bytes());
    data[120..120 + interpreter.len()].copy_from_slice(interpreter.as_bytes());
    std::fs::write(path, data)?;
    Ok(())
}

#[test]
fn binary_header_checks_have_no_size_floor() -> TestResult {
    let dir = TempDir::new("images")?;
    let elf = dir.path().join("tiny-elf");
    std::fs::write(&elf, [0x7f, 0x45, 0x4c, 0x46])?;
    let linux = PlatformProfile::new(PlatformId::Linux);
    let darwin = PlatformProfile::new(PlatformId::Darwin);
    let windows = PlatformProfile::new(PlatformId::Windows);
    let android = PlatformProfile::new(PlatformId::Android);
    assert!(linux.is_usable_binary(&elf));
    assert!(linux.is_runnable_image(&elf));
    assert!(!darwin.is_usable_binary(&elf));
    assert!(!android.is_usable_binary(&elf));

    let shebang = dir.path().join("script");
    std::fs::write(&shebang, b"#! /bin/sh\n")?;
    assert!(linux.is_usable_binary(&shebang));
    assert!(darwin.is_usable_binary(&shebang));
    assert!(!windows.is_usable_binary(&shebang));

    let macho = dir.path().join("macho");
    std::fs::write(&macho, [0xcf, 0xfa, 0xed, 0xfe])?;
    assert!(darwin.is_usable_binary(&macho));
    assert!(!linux.is_usable_binary(&macho));

    let pe = dir.path().join("tiny.exe");
    let mut pe_bytes = vec![0u8; 0x44];
    pe_bytes[0] = b'M';
    pe_bytes[1] = b'Z';
    pe_bytes[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
    pe_bytes[0x40..0x44].copy_from_slice(b"PE\0\0");
    std::fs::write(&pe, &pe_bytes)?;
    assert!(windows.is_usable_binary(&pe));
    assert!(!linux.is_usable_binary(&pe));
    let truncated = dir.path().join("truncated.exe");
    std::fs::write(&truncated, &pe_bytes[..0x40])?;
    assert!(!windows.is_usable_binary(&truncated));

    let android_elf = dir.path().join("android-elf");
    write_elf_interpreter(&android_elf, "/system/bin/linker64")?;
    assert!(android.is_usable_binary(&android_elf));
    assert!(linux.is_usable_binary(&android_elf));
    let glibc_elf = dir.path().join("glibc-elf");
    write_elf_interpreter(&glibc_elf, "/lib64/ld-linux-x86-64.so.2")?;
    assert!(!android.is_usable_binary(&glibc_elf));
    assert!(linux.is_usable_binary(&glibc_elf));
    assert!(std::fs::metadata(&android_elf).is_ok());
    Ok(())
}

#[test]
fn android_helpers_detect_host_paths_and_toolchain() -> TestResult {
    assert!(is_android_host_with(|path| {
        path == Path::new("/system/lib64/libc.so") || path == Path::new("/vendor/lib64/hw")
    }));
    assert!(!is_android_host_with(
        |path| path == Path::new("/system/lib64/libc.so")
    ));
    let environment = android_library_path(
        Some(Path::new("/runtime")),
        Some("/old"),
        Some(Path::new("/bin")),
    );
    assert_eq!(
        environment.get("LD_LIBRARY_PATH").map(String::as_str),
        Some("/bin:/runtime/lib:/system/lib64:/vendor/lib64:/vendor/lib64/hw:/old")
    );

    let dir = TempDir::new("android-toolchain")?;
    let toolchain_root = dir.path().join("termux");
    let scratch = dir.path().join("scratch");
    std::fs::create_dir_all(&scratch)?;
    let toolchain = prepare_bionic_toolchain(&scratch, &toolchain_root)?;
    assert_eq!(toolchain.root, toolchain_root);
    assert_eq!(toolchain.cc, scratch.join("tcbin").join("clang"));
    assert!(toolchain.cc.exists());
    assert!(toolchain.cxx.exists());
    let cmake = std::fs::read_to_string(&toolchain.toolchain_file)?;
    assert!(cmake.contains(&format!("set(TERMUX_PREFIX {})", toolchain_root.display())));
    assert!(cmake.contains("-DSUBPROCESS_SPAWN_VIA_FORK=1"));
    let expected = bionic_toolchain_file(&toolchain_root, &toolchain.cc, &toolchain.cxx);
    assert_eq!(cmake, expected);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&toolchain.cc)?.permissions().mode();
        assert_ne!(mode & 0o111, 0);
    }

    let profile = PlatformProfile::with_config(
        PlatformId::Android,
        PlatformConfig {
            gpu_runtime_dir: Some(dir.path().join("runtime")),
            gpu_toolchain_root: Some(toolchain_root.clone()),
        },
    );
    std::fs::create_dir_all(toolchain_root.join("lib"))?;
    std::fs::write(toolchain_root.join("lib").join("libOpenCL.so"), [])?;
    std::fs::create_dir_all(toolchain_root.join("include"))?;
    let context = ConfigureContext {
        backend: GpuBackend::OpenCl,
        amd_targets: None,
        hipcc: None,
        cuda_architecture: None,
        msvc: false,
    };
    let arguments = profile.configure_arguments(&context);
    assert!(arguments
        .iter()
        .any(|item| item.starts_with("-DOpenCL_LIBRARY=")));
    assert!(arguments
        .iter()
        .any(|item| item.starts_with("-DOpenCL_INCLUDE_DIR=")));
    let hip = ConfigureContext {
        backend: GpuBackend::Hip,
        ..context.clone()
    };
    assert!(profile.configure_arguments(&hip).is_empty());

    let libraries = dir.path().join("libraries");
    std::fs::create_dir_all(&libraries)?;
    std::fs::write(toolchain_root.join("lib").join("libc++_shared.so"), b"c")?;
    std::fs::write(toolchain_root.join("lib").join("libz.so.1.3"), b"z")?;
    let exists = |path: &Path| {
        matches!(
            path.to_str(),
            Some("/vendor/lib64/libOpenCL.so" | "/system/lib64/libc++.so")
        ) || path.exists()
    };
    let placed = link_android_libraries(&libraries, &toolchain_root, exists)?;
    assert!(placed.iter().any(|path| path.ends_with("libOpenCL.so")));
    assert!(placed.iter().any(|path| path.ends_with("libc++.so")));
    assert!(placed.iter().any(|path| path.ends_with("libc++_shared.so")));
    assert!(placed.iter().any(|path| path.ends_with("libz.so.1.3")));
    Ok(())
}

#[test]
fn windows_configure_and_generator_arguments_match_baseline() -> TestResult {
    let windows = PlatformProfile::new(PlatformId::Windows);
    let hip = ConfigureContext {
        backend: GpuBackend::Hip,
        amd_targets: Some(String::from("gfx1100")),
        hipcc: Some(String::from("C:\\ROCm\\bin\\hipcc")),
        cuda_architecture: None,
        msvc: true,
    };
    let arguments = windows.configure_arguments(&hip);
    assert_eq!(
        arguments,
        vec![
            String::from("-DCMAKE_C_COMPILER=C:\\ROCm\\bin\\hipcc"),
            String::from("-DCMAKE_CXX_COMPILER=C:\\ROCm\\bin\\hipcc"),
            String::from("-DAMDGPU_TARGETS=gfx1100"),
            String::from("-DGPU_TARGETS=gfx1100"),
        ]
    );
    let cuda = ConfigureContext {
        backend: GpuBackend::Cuda,
        amd_targets: None,
        hipcc: None,
        cuda_architecture: Some(String::from("89")),
        msvc: true,
    };
    assert_eq!(
        windows.configure_arguments(&cuda),
        vec![
            String::from("-DCMAKE_C_COMPILER=cl"),
            String::from("-DCMAKE_CXX_COMPILER=cl"),
            String::from("-DCMAKE_CUDA_ARCHITECTURES=89"),
        ]
    );
    assert_eq!(
        windows.build_arguments(),
        vec![String::from("--config"), String::from("Release")]
    );
    let linux = PlatformProfile::new(PlatformId::Linux);
    assert!(linux.build_arguments().is_empty());
    assert!(linux.configure_arguments(&cuda).is_empty());

    let dir = TempDir::new("nmake")?;
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin)?;
    std::fs::write(bin.join("nmake.exe"), [])?;
    let env = BTreeMap::from([(String::from("Path"), bin.to_string_lossy().into_owned())]);
    assert_eq!(
        windows.generator_arguments(Some(&env)),
        Some(vec![String::from("-G"), String::from("NMake Makefiles")])
    );
    assert_eq!(windows.build_environment(), None);
    Ok(())
}

#[test]
fn tool_location_vulkan_parsing_and_version_compare() -> TestResult {
    let dir = TempDir::new("tools")?;
    let root = dir.path().join("rocm");
    std::fs::create_dir_all(root.join("bin"))?;
    let hipcc = root.join("bin").join("hipcc");
    std::fs::write(&hipcc, [])?;
    let environment = BTreeMap::from([(
        String::from("HIP_PATH"),
        root.to_string_lossy().into_owned(),
    )]);
    let search = ToolSearch {
        command: String::from("hipcc"),
        roots: vec![ToolRoot::new("HIP_PATH", "bin")],
        ..ToolSearch::default()
    };
    assert_eq!(
        locate_tool(&search, &environment, PlatformId::Linux),
        Some(hipcc)
    );

    let versioned = dir.path().join("versions");
    for version in ["9.1", "10.2"] {
        let bin = versioned.join(version).join("bin");
        std::fs::create_dir_all(&bin)?;
        std::fs::write(bin.join("nvcc"), [])?;
    }
    let search = ToolSearch {
        command: String::from("nvcc"),
        versioned_roots: vec![speech_platform::VersionedRoot {
            path: versioned.clone(),
            subdirectory: String::from("bin"),
        }],
        ..ToolSearch::default()
    };
    assert_eq!(
        locate_tool(&search, &BTreeMap::new(), PlatformId::Linux),
        Some(versioned.join("10.2").join("bin").join("nvcc"))
    );

    assert_eq!(compare_versions("10.2", "9.1"), Ordering::Greater);
    assert_eq!(compare_versions("9.1", "10.2"), Ordering::Less);
    assert_eq!(compare_versions("1.0", "1.0"), Ordering::Equal);

    let stdout = "\nmemoryHeaps[0]:\n\tsize = 2147483648\n\tflags: HOST_VISIBLE\nmemoryHeaps[1]:\n\tsize   = 8589934592 (8.00 GiB)\n\tflags: DEVICE_LOCAL\nmemoryHeaps[2]:\n\tsize = 9999999999\n\tflags: DEVICE_LOCAL\n";
    assert_eq!(parse_vulkan_heaps(stdout), Some(9_999_999_999));
    assert_eq!(parse_vulkan_heaps("no heaps here"), None);
    assert_eq!(windows_build_environment(&BTreeMap::new()), None);
    Ok(())
}

#[test]
fn process_helpers_observe_current_process() -> TestResult {
    let pid = std::process::id();
    assert!(process_alive(pid));
    assert!(!process_alive(0));
    assert!(!process_alive(2_000_000_000));
    let line = process_command_line(pid, PlatformId::Linux).ok_or("missing current cmdline")?;
    let marker = current_command_marker().ok_or("missing command marker")?;
    assert!(
        line.contains(&marker),
        "cmdline {line} lacks marker {marker}"
    );
    assert_eq!(process_command_line(0, PlatformId::Linux), None);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let gone = runtime.block_on(terminate_tree(2_000_000_000, 100));
    assert!(gone);
    Ok(())
}
