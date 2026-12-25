//! Binary image-header checks without any size floor.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use speech_protocol::PlatformId;

/// Loader every Android bionic executable names as its interpreter.
pub const ANDROID_LOADER: &str = "/system/bin/linker64";

/// Magic bytes that start an ELF image.
const ELF_MAGIC: [u8; 4] = [0x7f, 0x45, 0x4c, 0x46];

/// Magic bytes that start a Mach-O image, in its 64- and 32-bit, big- and little-endian forms.
const MACHO_MAGICS: [[u8; 4]; 5] = [
    [0xfe, 0xed, 0xfa, 0xce],
    [0xce, 0xfa, 0xed, 0xfe],
    [0xfe, 0xed, 0xfa, 0xcf],
    [0xcf, 0xfa, 0xed, 0xfe],
    [0xca, 0xfe, 0xba, 0xbe],
];

fn head(path: &Path, length: usize) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let mut buffer = vec![0u8; length];
    let mut filled = 0usize;
    while filled < length {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(bytes) => filled += bytes,
            Err(_) => return None,
        }
    }
    buffer.truncate(filled);
    Some(buffer)
}

fn has_image(path: &Path, magics: &[[u8; 4]], script_prefix: &str) -> bool {
    let length = 4usize.max(script_prefix.len());
    let Some(bytes) = head(path, length) else {
        return false;
    };
    if bytes.is_empty() {
        return false;
    }
    let prefix = script_prefix.as_bytes();
    if bytes.len() >= prefix.len() && bytes.starts_with(prefix) {
        return true;
    }
    magics
        .iter()
        .any(|magic| bytes.len() >= magic.len() && bytes[..magic.len()] == *magic)
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    let array: [u8; 2] = slice.try_into().ok()?;
    Some(u16::from_le_bytes(array))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    let array: [u8; 4] = slice.try_into().ok()?;
    Some(u32::from_le_bytes(array))
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice = bytes.get(offset..offset + 8)?;
    let array: [u8; 8] = slice.try_into().ok()?;
    Some(u64::from_le_bytes(array))
}

fn read_at(file: &mut File, offset: u64, length: usize) -> Option<Vec<u8>> {
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut buffer = vec![0u8; length];
    file.read_exact(&mut buffer).ok()?;
    Some(buffer)
}

/// Read the interpreter an ELF executable names.
#[must_use]
pub fn elf_interpreter(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; 64];
    file.read_exact(&mut header).ok()?;
    if header[0..4] != ELF_MAGIC || header[4] != 2 {
        return None;
    }
    let phoff = read_u64_le(&header, 0x20)?;
    let phentsize = read_u16_le(&header, 0x36)?;
    let phnum = read_u16_le(&header, 0x38)?;
    if phoff == 0 || phentsize < 56 || phnum == 0 {
        return None;
    }
    let table_length = usize::from(phentsize).checked_mul(usize::from(phnum))?;
    if table_length > 16 * 1024 * 1024 {
        return None;
    }
    let table = read_at(&mut file, phoff, table_length)?;
    for index in 0..usize::from(phnum) {
        let base = index * usize::from(phentsize);
        if read_u32_le(&table, base) != Some(3) {
            continue;
        }
        let offset = read_u64_le(&table, base + 8)?;
        let length = read_u64_le(&table, base + 32)?;
        if offset == 0 || length == 0 || length > 4096 {
            return None;
        }
        let length = usize::try_from(length).ok()?;
        let value = read_at(&mut file, offset, length)?;
        let end = value
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(value.len());
        return Some(String::from_utf8_lossy(&value[..end]).into_owned());
    }
    None
}

/// Whether an executable names the Android loader as its interpreter.
#[must_use]
pub fn has_android_interpreter(path: &Path) -> bool {
    elf_interpreter(path).as_deref() == Some(ANDROID_LOADER)
}

/// Whether a file is a Windows executable or DLL.
#[must_use]
pub fn has_portable_executable(path: &Path) -> bool {
    let Some(header) = head(path, 64) else {
        return false;
    };
    if header.len() < 64 {
        return false;
    }
    if header[0] != 0x4d || header[1] != 0x5a {
        return false;
    }
    let Some(offset) = read_u32_le(&header, 0x3c) else {
        return false;
    };
    if !(0x40..=0x1000_0000).contains(&offset) {
        return false;
    }
    let Ok(offset) = usize::try_from(offset) else {
        return false;
    };
    let Some(signature) = head(path, offset.saturating_add(4)) else {
        return false;
    };
    if signature.len() < offset.saturating_add(4) {
        return false;
    }
    signature[offset] == 0x50
        && signature[offset + 1] == 0x45
        && signature[offset + 2] == 0x00
        && signature[offset + 3] == 0x00
}

/// Whether a file is a runnable image for the given platform.
#[must_use]
pub fn is_usable_binary(path: &Path, platform: PlatformId) -> bool {
    match platform {
        PlatformId::Linux => has_image(path, &[ELF_MAGIC], "#!"),
        PlatformId::Darwin => has_image(path, &MACHO_MAGICS, "#!"),
        PlatformId::Windows => has_portable_executable(path),
        PlatformId::Android => has_android_interpreter(path),
    }
}
