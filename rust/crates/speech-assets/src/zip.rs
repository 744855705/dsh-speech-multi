//! In-process zip extraction with strict path-traversal rejection.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use flate2::read::DeflateDecoder;

use crate::tar::ExtractError;

const LOCAL_HEADER: u32 = 0x0403_4b50;
const CENTRAL_HEADER: u32 = 0x0201_4b50;
const END_OF_DIRECTORY: u32 = 0x0605_4b50;

/// A parsed archive member, before it is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    pub data: Vec<u8>,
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

fn find_end_of_directory(buffer: &[u8]) -> Option<usize> {
    if buffer.len() < 22 {
        return None;
    }
    let earliest = buffer.len().saturating_sub(0xffff + 22);
    let mut offset = buffer.len() - 22;
    loop {
        if read_u32_le(buffer, offset) == Some(END_OF_DIRECTORY) {
            return Some(offset);
        }
        if offset == earliest {
            return None;
        }
        offset -= 1;
    }
}

fn invalid_entry(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.starts_with('\\') || name.contains('\0') {
        return true;
    }
    if name.as_bytes().get(1) == Some(&b':') {
        return true;
    }
    name.split(['/', '\\']).any(|segment| segment == "..")
}

/// Read every member of a zip archive.
pub fn read_zip(archive: &Path) -> Result<Vec<ZipEntry>, ExtractError> {
    let archive_text = archive.to_string_lossy().into_owned();
    let buffer = std::fs::read(archive)?;
    let Some(end) = find_end_of_directory(&buffer) else {
        return Err(ExtractError::NotZip {
            archive: archive_text,
        });
    };
    let count = read_u16_le(&buffer, end + 10).ok_or_else(|| ExtractError::NotZip {
        archive: archive_text.clone(),
    })?;
    let directory_offset = read_u32_le(&buffer, end + 16).ok_or_else(|| ExtractError::NotZip {
        archive: archive_text.clone(),
    })?;
    if directory_offset == 0xffff_ffff || count == 0xffff {
        return Err(ExtractError::Zip64 {
            archive: archive_text,
        });
    }
    let mut entries = Vec::new();
    let mut cursor = directory_offset as usize;
    for index in 0..usize::from(count) {
        let Some(signature) = read_u32_le(&buffer, cursor) else {
            return Err(ExtractError::DamagedCentral {
                archive: archive_text,
                index,
            });
        };
        if cursor + 46 > buffer.len() || signature != CENTRAL_HEADER {
            return Err(ExtractError::DamagedCentral {
                archive: archive_text,
                index,
            });
        }
        let Some(method) = read_u16_le(&buffer, cursor + 10) else {
            return Err(ExtractError::DamagedCentral {
                archive: archive_text,
                index,
            });
        };
        let Some(compressed_size) = read_u32_le(&buffer, cursor + 20) else {
            return Err(ExtractError::DamagedCentral {
                archive: archive_text,
                index,
            });
        };
        let Some(name_length) = read_u16_le(&buffer, cursor + 28) else {
            return Err(ExtractError::DamagedCentral {
                archive: archive_text,
                index,
            });
        };
        let Some(extra_length) = read_u16_le(&buffer, cursor + 30) else {
            return Err(ExtractError::DamagedCentral {
                archive: archive_text,
                index,
            });
        };
        let Some(comment_length) = read_u16_le(&buffer, cursor + 32) else {
            return Err(ExtractError::DamagedCentral {
                archive: archive_text,
                index,
            });
        };
        let Some(local_offset) = read_u32_le(&buffer, cursor + 42) else {
            return Err(ExtractError::DamagedCentral {
                archive: archive_text,
                index,
            });
        };
        let name_start = cursor + 46;
        let name_end = name_start + usize::from(name_length);
        let Some(name_bytes) = buffer.get(name_start..name_end) else {
            return Err(ExtractError::DamagedCentral {
                archive: archive_text,
                index,
            });
        };
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        cursor = name_end
            .saturating_add(usize::from(extra_length))
            .saturating_add(usize::from(comment_length));
        if name.ends_with('/') {
            continue;
        }
        if compressed_size == 0xffff_ffff || local_offset == 0xffff_ffff {
            return Err(ExtractError::Zip64Entry {
                archive: archive_text,
                name,
            });
        }
        let local = local_offset as usize;
        if read_u32_le(&buffer, local) != Some(LOCAL_HEADER) {
            return Err(ExtractError::DamagedLocal {
                archive: archive_text,
                name,
            });
        }
        let Some(local_name_length) = read_u16_le(&buffer, local + 26) else {
            return Err(ExtractError::DamagedLocal {
                archive: archive_text.clone(),
                name,
            });
        };
        let Some(local_extra_length) = read_u16_le(&buffer, local + 28) else {
            return Err(ExtractError::DamagedLocal {
                archive: archive_text.clone(),
                name,
            });
        };
        let start = local + 30 + usize::from(local_name_length) + usize::from(local_extra_length);
        let end = start.saturating_add(compressed_size as usize);
        let Some(raw) = buffer.get(start..end) else {
            return Err(ExtractError::DamagedLocal {
                archive: archive_text,
                name,
            });
        };
        let data = match method {
            0 => raw.to_vec(),
            8 => {
                let mut decoder = DeflateDecoder::new(raw);
                let mut inflated = Vec::new();
                decoder.read_to_end(&mut inflated)?;
                inflated
            }
            other => {
                return Err(ExtractError::UnsupportedCompression {
                    archive: archive_text,
                    name,
                    method: other,
                })
            }
        };
        entries.push(ZipEntry { name, data });
    }
    Ok(entries)
}

fn safe_target(archive_text: &str, name: &str) -> Result<PathBuf, ExtractError> {
    if invalid_entry(name) {
        return Err(ExtractError::ZipEscapes {
            archive: archive_text.to_string(),
            name: name.to_string(),
        });
    }
    let mut relative = PathBuf::new();
    for segment in name.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        relative.push(segment);
    }
    if relative.as_os_str().is_empty() {
        return Err(ExtractError::ZipEscapes {
            archive: archive_text.to_string(),
            name: name.to_string(),
        });
    }
    Ok(relative)
}

/// Expand a zip archive into a directory; returns the number of files written.
pub fn extract_zip(archive: &Path, destination: &Path) -> Result<usize, ExtractError> {
    let archive_text = archive.to_string_lossy().into_owned();
    let entries = read_zip(archive)?;
    std::fs::create_dir_all(destination)?;
    for entry in &entries {
        let relative = safe_target(&archive_text, &entry.name)?;
        let target = destination.join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, &entry.data)?;
    }
    Ok(entries.len())
}
