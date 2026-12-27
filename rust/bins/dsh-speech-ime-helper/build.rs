//! Embed a Windows PE VERSIONINFO resource into this binary on MSVC targets.
//!
//! The resource is generated as a `.rc` file and compiled with the Windows SDK's `rc.exe`;
//! no extra crate is needed. Non-Windows targets skip the step, and so does the GNU
//! cross-check target (which has no resource compiler on a Linux host). A real MSVC build
//! fails loudly when `rc.exe` cannot be found.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const PRODUCT_NAME: &str = "DSH Speech IME Helper";
const FILE_DESCRIPTION: &str = "DSH Speech IME Native Helper";
const INTERNAL_NAME: &str = "dsh-speech-ime-helper";
const ORIGINAL_FILENAME: &str = "dsh-speech-ime-helper.exe";
const LEGAL_COPYRIGHT: &str = "Copyright (c) 2026 dsh-speech-multi";

fn numeric_version(version: &str) -> [u16; 4] {
    let mut parts = [0u16; 4];
    for (index, token) in version
        .split(|ch: char| !ch.is_ascii_digit())
        .filter(|token| !token.is_empty())
        .take(4)
        .enumerate()
    {
        parts[index] = token.parse::<u16>().unwrap_or(0);
    }
    parts
}

fn resource_script(version: &str) -> String {
    let [major, minor, patch, build] = numeric_version(version);
    format!(
        r#"#include <winver.h>

VS_VERSION_INFO VERSIONINFO
 FILEVERSION {major},{minor},{patch},{build}
 PRODUCTVERSION {major},{minor},{patch},{build}
 FILEFLAGSMASK 0x3fL
 FILEFLAGS 0x0L
 FILEOS VOS_NT_WINDOWS32
 FILETYPE VFT_APP
 FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "dsh-speech-multi"
            VALUE "FileDescription", "{description}"
            VALUE "FileVersion", "{version}"
            VALUE "InternalName", "{internal_name}"
            VALUE "LegalCopyright", "{copyright}"
            VALUE "OriginalFilename", "{original_filename}"
            VALUE "ProductName", "{product_name}"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#,
        description = FILE_DESCRIPTION,
        version = version,
        internal_name = INTERNAL_NAME,
        copyright = LEGAL_COPYRIGHT,
        original_filename = ORIGINAL_FILENAME,
        product_name = PRODUCT_NAME,
    )
}

fn rc_arch(arch: &str) -> &'static str {
    match arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "x86",
        _ => "x64",
    }
}

fn find_rc(arch: &str) -> Option<PathBuf> {
    let arch = rc_arch(arch);
    if let Ok(configured) = env::var("RC") {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Ok(search) = env::var("PATH") {
        for directory in env::split_paths(&search) {
            for name in ["rc.exe", "rc"] {
                let candidate = directory.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(value) = env::var("WindowsSdkVerBinPath") {
        roots.push(Path::new(&value).join(arch));
    }
    if let Ok(value) = env::var("WindowsSdkDir") {
        let bin = Path::new(&value).join("bin");
        if let Ok(entries) = fs::read_dir(&bin) {
            let mut versions: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .collect();
            versions.sort();
            versions.reverse();
            for version in versions {
                roots.push(version.join(arch));
            }
        }
    }
    for key in ["ProgramFiles(x86)", "ProgramFiles"] {
        let Ok(base) = env::var(key) else { continue };
        let kits = Path::new(&base).join("Windows Kits").join("10").join("bin");
        let Ok(entries) = fs::read_dir(&kits) else {
            continue;
        };
        let mut versions: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        versions.sort();
        versions.reverse();
        for version in versions {
            roots.push(version.join(arch));
        }
    }
    roots
        .into_iter()
        .map(|root| root.join("rc.exe"))
        .find(|candidate| candidate.is_file())
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env != "msvc" {
        println!("cargo:warning=skipping PE VERSIONINFO for non-MSVC Windows target {target_env}");
        return;
    }
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| String::from("0.0.0"));
    let rc_path = out_dir.join("version.rc");
    fs::write(&rc_path, resource_script(&version)).expect("write generated version.rc");
    let res_path = out_dir.join("version.res");
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let rc = find_rc(&arch).unwrap_or_else(|| {
        panic!(
            "rc.exe was not found; install the Windows SDK or set RC to its path to embed VERSIONINFO"
        )
    });
    let status = Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .unwrap_or_else(|error| panic!("failed to run {}: {error}", rc.display()));
    if !status.success() {
        panic!(
            "rc.exe failed for {} with status {status}",
            rc_path.display()
        );
    }
    println!("cargo:rustc-link-arg={}", res_path.display());
}
