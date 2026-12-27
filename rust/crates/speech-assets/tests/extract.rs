use std::io::Write as _;
use std::path::{Path, PathBuf};

use flate2::write::DeflateEncoder;
use flate2::Compression;
use speech_assets::{extract_tar_zst, extract_zip, ExtractError};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "dsh-speech-extract-{label}-{}-{}",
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

fn octal_field(value: u64, width: usize) -> Vec<u8> {
    let digits = format!("{value:o}");
    let mut field = vec![b'0'; width - 1];
    let start = field.len().saturating_sub(digits.len());
    field[start..].copy_from_slice(digits.as_bytes());
    field.push(0);
    field
}

fn tar_entry(name: &str, prefix: &str, typeflag: u8, data: &[u8], linkname: &str) -> Vec<u8> {
    let mut header = vec![0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[100..108].copy_from_slice(&octal_field(0o644, 8));
    header[108..116].copy_from_slice(&octal_field(0, 8));
    header[116..124].copy_from_slice(&octal_field(0, 8));
    header[124..136].copy_from_slice(&octal_field(data.len() as u64, 12));
    header[136..148].copy_from_slice(&octal_field(0, 12));
    header[148..156].fill(b' ');
    header[156] = typeflag;
    if !linkname.is_empty() {
        header[157..157 + linkname.len()].copy_from_slice(linkname.as_bytes());
    }
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    if !prefix.is_empty() {
        header[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    }
    let checksum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
    let checksum_text = format!("{checksum:06o}\0 ");
    header[148..156].copy_from_slice(checksum_text.as_bytes());
    let mut out = header;
    if matches!(typeflag, b'0' | 0) {
        out.extend_from_slice(data);
        let padding = (512 - (data.len() % 512)) % 512;
        out.extend(std::iter::repeat_n(0u8, padding));
    }
    out
}

fn tar_archive(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for entry in entries {
        out.extend_from_slice(entry);
    }
    out.extend(std::iter::repeat_n(0u8, 1024));
    out
}

fn raw_zstd_frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
    out.push(0x80);
    out.push(0x50);
    out.extend_from_slice(
        &u32::try_from(payload.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    let mut offset = 0usize;
    loop {
        let remaining = payload.len() - offset;
        let chunk = remaining.min(128 * 1024);
        let last = offset + chunk == payload.len();
        let header_value: u32 = u32::from(last) | ((chunk as u32) << 3);
        let bytes = header_value.to_le_bytes();
        out.extend_from_slice(&bytes[..3]);
        out.extend_from_slice(&payload[offset..offset + chunk]);
        offset += chunk;
        if last {
            break;
        }
    }
    out
}

fn build_zip(entries: &[(&str, &[u8], u16)]) -> TestResult2 {
    let mut out = Vec::new();
    let mut records = Vec::new();
    for (name, data, method) in entries {
        let name_bytes = name.as_bytes().to_vec();
        let compressed = match method {
            0 => (*data).to_vec(),
            8 => {
                let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(data)?;
                encoder.finish()?
            }
            _ => (*data).to_vec(),
        };
        let offset = u32::try_from(out.len())?;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&u32::try_from(compressed.len())?.to_le_bytes());
        out.extend_from_slice(&u32::try_from(data.len())?.to_le_bytes());
        out.extend_from_slice(&u16::try_from(name_bytes.len())?.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&name_bytes);
        out.extend_from_slice(&compressed);
        records.push((name_bytes, *method, offset, compressed.len(), data.len()));
    }
    let central_offset = u32::try_from(out.len())?;
    let mut central = Vec::new();
    for (name_bytes, method, offset, compressed_len, data_len) in &records {
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&u32::try_from(*compressed_len)?.to_le_bytes());
        central.extend_from_slice(&u32::try_from(*data_len)?.to_le_bytes());
        central.extend_from_slice(&u16::try_from(name_bytes.len())?.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let central_size = u32::try_from(central.len())?;
    let count = u16::try_from(records.len())?;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

type TestResult2 = Result<Vec<u8>, Box<dyn std::error::Error>>;

#[test]
fn tar_zst_extracts_files_directories_prefix_and_skips_links() -> TestResult {
    let dir = TempDir::new("tar")?;
    let tar = tar_archive(&[
        tar_entry("nested/", "", b'5', b"", ""),
        tar_entry("nested/hello.txt", "", b'0', b"hello", ""),
        tar_entry("file.bin", "deep/prefix", b'0', b"payload", ""),
        tar_entry("old.txt", "", 0, b"old-data", ""),
        tar_entry("safe-link", "", b'2', b"", "/etc/passwd"),
        tar_entry("link-dir", "", b'5', b"", ""),
        tar_entry("link-dir/after.txt", "", b'0', b"after", ""),
    ]);
    let archive = dir.path().join("archive.tar.zst");
    std::fs::write(&archive, raw_zstd_frame(&tar))?;
    let destination = dir.path().join("out");
    extract_tar_zst(&archive, &destination)?;
    assert_eq!(
        std::fs::read(destination.join("nested").join("hello.txt"))?,
        b"hello"
    );
    assert_eq!(
        std::fs::read(destination.join("deep").join("prefix").join("file.bin"))?,
        b"payload"
    );
    assert_eq!(std::fs::read(destination.join("old.txt"))?, b"old-data");
    assert_eq!(
        std::fs::read(destination.join("link-dir").join("after.txt"))?,
        b"after"
    );
    assert!(destination.join("nested").is_dir());
    assert!(!destination.join("safe-link").exists());

    let garbage = dir.path().join("garbage.tar.zst");
    std::fs::write(&garbage, b"not zstd data")?;
    assert!(extract_tar_zst(&garbage, &destination).is_err());
    Ok(())
}

#[test]
fn tar_zst_rejects_path_traversal_and_absolute_names() -> TestResult {
    let dir = TempDir::new("tar-evil")?;
    let cases: [(&str, &str, &str); 3] = [
        ("../evil.txt", "", "../evil.txt"),
        ("/abs/evil.txt", "", "/abs/evil.txt"),
        ("evil.txt", "..", "../evil.txt"),
    ];
    for (name, prefix, label) in cases {
        let archive = dir.path().join("evil.tar.zst");
        let tar = tar_archive(&[tar_entry(name, prefix, b'0', b"bad", "")]);
        std::fs::write(&archive, raw_zstd_frame(&tar))?;
        let destination = dir.path().join("out");
        let outcome = extract_tar_zst(&archive, &destination);
        match outcome {
            Err(ExtractError::Escapes(value)) => assert_eq!(value, label),
            other => {
                return Err(format!("expected escapes error for {label}, got {other:?}").into())
            }
        }
        assert!(!dir.path().join("evil.txt").exists());
        assert!(!Path::new(label).exists() || Path::new(label).is_relative());
    }
    Ok(())
}

#[test]
fn zip_extracts_stored_and_deflated_entries() -> TestResult {
    let dir = TempDir::new("zip")?;
    let zip_bytes = build_zip(&[
        ("nested/", b"", 0),
        ("nested/a.txt", b"stored", 0),
        ("nested/b.txt", b"deflated-deflated-deflated", 8),
    ])?;
    let archive = dir.path().join("archive.zip");
    std::fs::write(&archive, &zip_bytes)?;
    let destination = dir.path().join("out");
    let written = extract_zip(&archive, &destination)?;
    assert_eq!(written, 2);
    assert_eq!(
        std::fs::read(destination.join("nested").join("a.txt"))?,
        b"stored"
    );
    assert_eq!(
        std::fs::read(destination.join("nested").join("b.txt"))?,
        b"deflated-deflated-deflated"
    );
    Ok(())
}

#[test]
fn zip_rejects_traversal_unsupported_methods_and_damage() -> TestResult {
    let dir = TempDir::new("zip-evil")?;
    for name in [
        "../evil.txt",
        "/abs/evil.txt",
        "a/../../evil.txt",
        "..\\evil.txt",
        "C:\\evil.txt",
    ] {
        let zip_bytes = build_zip(&[(name, b"bad", 0)])?;
        let archive = dir.path().join("evil.zip");
        std::fs::write(&archive, &zip_bytes)?;
        let destination = dir.path().join("out");
        match extract_zip(&archive, &destination) {
            Err(ExtractError::ZipEscapes { name: reported, .. }) => assert_eq!(reported, name),
            other => return Err(format!("expected escape error for {name}, got {other:?}").into()),
        }
        assert!(!dir.path().join("evil.txt").exists());
    }
    let unsupported = build_zip(&[("a.txt", b"raw", 99)])?;
    let archive = dir.path().join("unsupported.zip");
    std::fs::write(&archive, &unsupported)?;
    match extract_zip(&archive, &dir.path().join("out2")) {
        Err(ExtractError::UnsupportedCompression { method, .. }) => assert_eq!(method, 99),
        other => return Err(format!("expected unsupported compression, got {other:?}").into()),
    }
    let damaged = dir.path().join("damaged.zip");
    std::fs::write(&damaged, b"not a zip")?;
    assert!(matches!(
        extract_zip(&damaged, &dir.path().join("out3")),
        Err(ExtractError::NotZip { .. })
    ));
    let mut zip64 = Vec::new();
    zip64.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    zip64.extend_from_slice(&[0u8; 18]);
    zip64[10..12].copy_from_slice(&0xffffu16.to_le_bytes());
    let zip64_path = dir.path().join("zip64.zip");
    std::fs::write(&zip64_path, &zip64)?;
    assert!(matches!(
        extract_zip(&zip64_path, &dir.path().join("out4")),
        Err(ExtractError::Zip64 { .. })
    ));
    Ok(())
}
