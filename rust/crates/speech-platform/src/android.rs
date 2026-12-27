//! The Android host profile: PRoot Ubuntu inside an Android system image.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use crate::platform::{CrossToolchain, PlatformConfig};

pub use crate::image::{elf_interpreter, has_android_interpreter, ANDROID_LOADER};

/// Marker the Android system image always carries, absent on an ordinary Linux desktop.
const ANDROID_LIBC: &str = "/system/lib64/libc.so";

/// Directory where the Vulkan driver's vendor implementation lives.
const ANDROID_VENDOR_HW: &str = "/vendor/lib64/hw";

/// Vendor OpenCL driver, which the runtime links rather than ships.
const ANDROID_OPENCL_DRIVER: &str = "/vendor/lib64/libOpenCL.so";

/// System C++ runtime the vendor driver itself depends on.
const ANDROID_LIBCXX: &str = "/system/lib64/libc++.so";

/// Prefix a Termux toolchain bakes into its compiler.
const TERMUX_PREFIX: &str = "/data/data/com.termux/files/usr";

/// Directories the Android loader searches for the driver and its dependencies.
pub const ANDROID_LIBRARY_DIRECTORIES: [&str; 3] =
    ["/system/lib64", "/vendor/lib64", ANDROID_VENDOR_HW];

/// Libraries the toolchain provides and the product does not.
const TOOLCHAIN_LIBRARIES: [&str; 2] = ["libc++_shared.so", "libandroid-spawn.so"];

/// Whether this host is Android, using an injected existence check.
#[must_use]
pub fn is_android_host_with(exists: impl Fn(&Path) -> bool) -> bool {
    exists(Path::new(ANDROID_LIBC)) && exists(Path::new(ANDROID_VENDOR_HW))
}

/// Whether this host is Android.
#[must_use]
pub fn is_android_host() -> bool {
    is_android_host_with(|path| path.exists())
}

/// Library path that reaches the Android driver.
#[must_use]
pub fn android_library_path(
    runtime_directory: Option<&Path>,
    existing: Option<&str>,
    binary_directory: Option<&Path>,
) -> BTreeMap<String, String> {
    let mut entries: Vec<String> = Vec::new();
    if let Some(directory) = binary_directory {
        entries.push(directory.to_string_lossy().into_owned());
    }
    if let Some(directory) = runtime_directory {
        entries.push(directory.join("lib").to_string_lossy().into_owned());
    }
    entries.extend(
        ANDROID_LIBRARY_DIRECTORIES
            .iter()
            .map(|entry| (*entry).to_string()),
    );
    if let Some(existing) = existing {
        if !existing.is_empty() {
            entries.push(existing.to_string());
        }
    }
    BTreeMap::from([(String::from("LD_LIBRARY_PATH"), entries.join(":"))])
}

/// Where the bionic toolchain lives: explicit setting, injected variable, then Termux default.
#[must_use]
pub fn toolchain_root_for(
    config: Option<&PlatformConfig>,
    environment: &BTreeMap<String, String>,
) -> PathBuf {
    if let Some(configured) = config.and_then(|item| item.gpu_toolchain_root.as_ref()) {
        if !configured.as_os_str().is_empty() {
            return configured.clone();
        }
    }
    if let Some(supplied) = environment.get("DSH_TOOLCHAIN_ROOT") {
        if !supplied.is_empty() {
            return PathBuf::from(supplied);
        }
    }
    PathBuf::from(TERMUX_PREFIX)
}

fn wrapper_script(root: &Path, compiler: &str) -> String {
    format!(
        "#!/bin/sh\nexport LD_LIBRARY_PATH={}\nexec {} \"$@\"\n",
        root.join("lib").display(),
        root.join("bin").join(compiler).display()
    )
}

/// The CMake toolchain file for a bionic build.
#[must_use]
pub fn bionic_toolchain_file(root: &Path, cc: &Path, cxx: &Path) -> String {
    [
        String::from("set(CMAKE_SYSTEM_NAME Linux)"),
        String::from("set(CMAKE_SYSTEM_PROCESSOR aarch64)"),
        format!("set(TERMUX_PREFIX {})", root.display()),
        format!("set(CMAKE_C_COMPILER {})", cc.display()),
        format!("set(CMAKE_CXX_COMPILER {})", cxx.display()),
        format!("set(CMAKE_FIND_ROOT_PATH {TERMUX_PREFIX})"),
        String::from("set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)"),
        String::from("set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)"),
        String::from("set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)"),
        String::from(
            "set(CMAKE_C_FLAGS_INIT \"-fPIC -D_GNU_SOURCE -DSUBPROCESS_SPAWN_VIA_FORK=1\")",
        ),
        String::from(
            "set(CMAKE_CXX_FLAGS_INIT \"-fPIC -D_GNU_SOURCE -DSUBPROCESS_SPAWN_VIA_FORK=1\")",
        ),
        String::from("set(CMAKE_EXE_LINKER_FLAGS_INIT \"-landroid-spawn\")"),
        String::from("set(CMAKE_SHARED_LINKER_FLAGS_INIT \"-landroid-spawn\")"),
        String::new(),
    ]
    .join("\n")
}

#[cfg(unix)]
fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Write the compiler wrappers and CMake toolchain file a bionic build needs.
pub fn prepare_bionic_toolchain(
    scratch_directory: &Path,
    root: &Path,
) -> io::Result<CrossToolchain> {
    let binaries = scratch_directory.join("tcbin");
    std::fs::create_dir_all(&binaries)?;
    let cc = binaries.join("clang");
    let cxx = binaries.join("clang++");
    std::fs::write(&cc, wrapper_script(root, "clang"))?;
    std::fs::write(&cxx, wrapper_script(root, "clang++"))?;
    make_executable(&cc)?;
    make_executable(&cxx)?;
    let toolchain_file = scratch_directory.join("bionic.cmake");
    std::fs::write(&toolchain_file, bionic_toolchain_file(root, &cc, &cxx))?;
    Ok(CrossToolchain {
        cc,
        cxx,
        toolchain_file,
        root: root.to_path_buf(),
    })
}

#[cfg(unix)]
fn create_symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn create_symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

#[cfg(not(any(unix, windows)))]
fn create_symlink(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symlinks are not supported",
    ))
}

/// Place the libraries a finished OpenCL runtime cannot find on its own.
pub fn link_android_libraries(
    directory: &Path,
    toolchain_root: &Path,
    exists: impl Fn(&Path) -> bool,
) -> io::Result<Vec<PathBuf>> {
    let mut placed = Vec::new();
    let links = [
        ("libOpenCL.so", ANDROID_OPENCL_DRIVER),
        ("libc++.so", ANDROID_LIBCXX),
    ];
    for (name, target) in links {
        let target = Path::new(target);
        if !exists(target) {
            continue;
        }
        let path = directory.join(name);
        if exists(&path) {
            continue;
        }
        let _ = create_symlink(target, &path);
        placed.push(path);
    }
    for name in TOOLCHAIN_LIBRARIES {
        let source = toolchain_root.join("lib").join(name);
        let target = directory.join(name);
        if !exists(&source) || exists(&target) {
            continue;
        }
        let _ = std::fs::copy(&source, &target);
        placed.push(target);
    }
    let toolchain_lib = toolchain_root.join("lib");
    if exists(&toolchain_lib) {
        if let Ok(entries) = std::fs::read_dir(&toolchain_lib) {
            let mut zlibs: Vec<String> = entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| name.starts_with("libz.so."))
                .collect();
            zlibs.sort();
            if let Some(zlib) = zlibs.pop() {
                let target = directory.join(&zlib);
                if !exists(&target) {
                    let _ = std::fs::copy(toolchain_lib.join(&zlib), &target);
                    placed.push(target);
                }
            }
        }
    }
    Ok(placed)
}
