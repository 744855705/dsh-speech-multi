//! Four-platform profiles, process helpers, locks and cross-platform IPC.

pub mod android;
pub mod host;
pub mod image;
pub mod ipc;
pub mod lock;
pub mod platform;
pub mod prepare_lock;
pub mod process;
pub mod tool;

pub use android::{
    android_library_path, bionic_toolchain_file, elf_interpreter, has_android_interpreter,
    is_android_host, is_android_host_with, link_android_libraries, prepare_bionic_toolchain,
    toolchain_root_for, ANDROID_LIBRARY_DIRECTORIES, ANDROID_LOADER,
};
pub use host::{
    host_profile, library_environment_for, runtime_directory_from_environment,
    with_supplied_runtime, with_supplied_runtime_for_host,
};
pub use image::{has_portable_executable, is_usable_binary};
pub use ipc::{IpcListener, IpcStream};
pub use lock::{
    acquire_file_lock, is_file_lock_held, lock_owner_alive, read_lock_file, reclaim_stale_lock,
    AcquireLockOptions, FileLock, LockError, LockHeldError, StalePolicy, WaitCallback,
};
pub use platform::{
    current_platform_id, ConfigureContext, CrossToolchain, PlatformConfig, PlatformProfile,
    RuntimePreference, RuntimeSource, ServerTuning,
};
pub use prepare_lock::{
    acquire_prepare_lock, check_prepare_lock_name, clear_prepare_lock, list_prepare_locks,
    prepare_lock_directory, prepare_lock_path, PrepareLockError, PrepareLockOptions,
    PrepareLockView, PrepareWaitCallback,
};
pub use process::{
    attach_child_to_parent_death, configure_child_for_parent_death, current_command_marker,
    current_hostname, hidden_command, hidden_tokio_command, list_processes, process_alive,
    process_command_line, terminate_tree, ParentDeathGuard, ProcessEntry,
};
pub use speech_protocol::PlatformId;
pub use tool::{
    compare_versions, conventional_for, cuda_bin, executable_names, locate_tool,
    parse_vulkan_heaps, rocm_bin, vulkan_heap_bytes, vulkan_integer_dot_product, vulkan_tools,
    which, windows_build_environment, ConventionalLocations, ToolRoot, ToolSearch, VersionedRoot,
    VulkanTools,
};

/// Cargo package name of this crate.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

/// Cargo package version, aligned with the workspace version.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_metadata_is_populated() {
        assert_eq!(CRATE_NAME, "speech-platform");
        assert!(!CRATE_VERSION.is_empty());
    }
}
