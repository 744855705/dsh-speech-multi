//! Native Windows WASAPI capture, capture-endpoint enumeration, and process helpers.
//!
//! Replaces the shipped `wasapi-recorder.exe`: the helper records 16 kHz mono PCM16 WAV
//! in-process through `IMMDeviceEnumerator` / `IAudioClient` / `IAudioCaptureClient`.
#![allow(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// A live in-process WASAPI recording.
pub struct NativeRecorder {
    path: PathBuf,
    directory: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Result<(), String>>>,
}

impl NativeRecorder {
    /// WAV file path while recording.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stop capture, finalize the WAV header and return the finished bytes.
    pub fn stop(mut self) -> Result<Vec<u8>, String> {
        self.stop.store(true, Ordering::SeqCst);
        let joined = self.join();
        let read = std::fs::read(&self.path)
            .map_err(|error| format!("speech-multi IME recorder produced no audio: {error}"));
        let _ = std::fs::remove_dir_all(&self.directory);
        joined?;
        let audio = read?;
        if audio.len() < 46 {
            Err(String::from("speech-multi IME recorder produced no audio"))
        } else {
            Ok(audio)
        }
    }

    /// Stop capture and discard the recording.
    pub fn cancel(mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.join();
        let _ = std::fs::remove_dir_all(&self.directory);
        Ok(())
    }

    fn join(&mut self) -> Result<(), String> {
        match self.thread.take() {
            Some(handle) => match handle.join() {
                Ok(result) => result,
                Err(_) => Err(String::from(
                    "speech-multi IME WASAPI capture thread panicked",
                )),
            },
            None => Ok(()),
        }
    }
}

/// Start capturing one 16 kHz mono PCM16 WAV with WASAPI on Windows.
pub fn start_native_recording(
    device: Option<String>,
    path: PathBuf,
    directory: PathBuf,
) -> Result<NativeRecorder, String> {
    #[cfg(windows)]
    {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let thread_path = path.clone();
        let thread = std::thread::spawn(move || capture_loop(device, thread_path, stop_flag));
        Ok(NativeRecorder {
            path,
            directory,
            stop,
            thread: Some(thread),
        })
    }
    #[cfg(not(windows))]
    {
        let _ = (device, path, directory);
        Err(String::from(
            "native WASAPI recording is only available on Windows",
        ))
    }
}

/// Enumerate active capture endpoints as `(id, label, is_default)`.
pub fn list_capture_devices() -> Vec<(String, String, bool)> {
    #[cfg(windows)]
    {
        windows_list_capture_devices().unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
fn write_wav_header(file: &mut std::fs::File) -> std::io::Result<()> {
    use std::io::Write as _;
    file.write_all(b"RIFF")?;
    file.write_all(&0u32.to_le_bytes())?;
    file.write_all(b"WAVE")?;
    file.write_all(b"fmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&16_000u32.to_le_bytes())?;
    file.write_all(&32_000u32.to_le_bytes())?;
    file.write_all(&2u16.to_le_bytes())?;
    file.write_all(&16u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&0u32.to_le_bytes())?;
    file.flush()
}

#[cfg(windows)]
fn finalize_wav_header(file: &mut std::fs::File) -> std::io::Result<()> {
    use std::io::{Seek as _, SeekFrom, Write as _};
    let position = file.stream_position()?;
    if position < 44 {
        return Ok(());
    }
    let data_bytes = u32::try_from(position - 44).unwrap_or(u32::MAX);
    file.seek(SeekFrom::Start(4))?;
    file.write_all(&data_bytes.saturating_add(36).to_le_bytes())?;
    file.seek(SeekFrom::Start(40))?;
    file.write_all(&data_bytes.to_le_bytes())?;
    file.seek(SeekFrom::Start(position))?;
    file.flush()
}

#[cfg(windows)]
fn take_pwstr(wide: windows::core::PWSTR) -> String {
    use windows::Win32::System::Com::CoTaskMemFree;
    let text = unsafe { wide.to_string() }.unwrap_or_default();
    unsafe {
        CoTaskMemFree(Some(wide.as_ptr().cast()));
    }
    text
}

#[cfg(windows)]
fn friendly_name(device: &windows::Win32::Media::Audio::IMMDevice) -> Option<String> {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Com::STGM_READ;
    let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok()?;
    let mut value = unsafe { store.GetValue(&PKEY_Device_FriendlyName) }.ok()?;
    let converted =
        unsafe { windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc(&value) };
    let _ = unsafe { PropVariantClear(&mut value) };
    let wide = converted.ok()?;
    let text = take_pwstr(wide);
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

#[cfg(windows)]
fn windows_list_capture_devices() -> Result<Vec<(String, String, bool)>, String> {
    use windows::Win32::Media::Audio::{
        eCapture, eConsole, IMMDeviceCollection, IMMDeviceEnumerator, MMDeviceEnumerator,
        DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let result = (|| -> Result<Vec<(String, String, bool)>, String> {
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .map_err(|error| format!("cannot create the audio device enumerator: {error}"))?;
        let default_id = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
            .ok()
            .and_then(|device| unsafe { device.GetId() }.ok())
            .map(take_pwstr)
            .unwrap_or_default();
        let collection: IMMDeviceCollection =
            unsafe { enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) }.map_err(
                |error| format!("cannot enumerate the active capture endpoints: {error}"),
            )?;
        let count = unsafe { collection.GetCount() }.unwrap_or(0);
        let mut devices = Vec::new();
        for index in 0..count {
            let Ok(device) = (unsafe { collection.Item(index) }) else {
                continue;
            };
            let id = match unsafe { device.GetId() } {
                Ok(wide) if !wide.is_null() => take_pwstr(wide),
                _ => String::new(),
            };
            if id.is_empty() {
                continue;
            }
            let label = friendly_name(&device).unwrap_or_else(|| format!("麦克风 {}", index + 1));
            devices.push((id.clone(), label, id == default_id));
        }
        Ok(devices)
    })();
    if initialized.is_ok() {
        unsafe { CoUninitialize() };
    }
    result
}

#[cfg(windows)]
fn capture_loop(
    device_id: Option<String>,
    path: PathBuf,
    stop: Arc<AtomicBool>,
) -> Result<(), String> {
    use std::io::Write as _;
    use windows::Win32::Media::Audio::{
        eCapture, eConsole, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
        MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVE_FORMAT_PCM,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let result = (|| -> Result<(), String> {
        let mut file = std::fs::File::create(&path)
            .map_err(|error| format!("cannot open output WAV: {error}"))?;
        write_wav_header(&mut file).map_err(|error| error.to_string())?;
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .map_err(|error| format!("CoCreateInstance(MMDeviceEnumerator) failed: {error}"))?;
        let device = match device_id.as_deref() {
            Some(id) if !id.is_empty() => {
                let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe { enumerator.GetDevice(windows::core::PCWSTR(wide.as_ptr())) }.map_err(
                    |error| {
                        format!("cannot open the capture device requested by --device: {error}")
                    },
                )?
            }
            _ => unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
                .map_err(|error| format!("no default capture endpoint: {error}"))?,
        };
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|error| format!("IAudioClient activation failed: {error}"))?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: 16_000,
            nAvgBytesPerSec: 32_000,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                0,
                0,
                &format,
                None,
            )
        }
        .map_err(|error| format!("IAudioClient::Initialize rejected 16 kHz mono PCM16: {error}"))?;
        let capture: IAudioCaptureClient = unsafe { client.GetService() }.map_err(|error| {
            format!("IAudioClient::GetService(IAudioCaptureClient) failed: {error}")
        })?;
        unsafe { client.Start() }
            .map_err(|error| format!("IAudioClient::Start failed: {error}"))?;
        let mut exit_error: Option<String> = None;
        while !stop.load(Ordering::SeqCst) {
            let packet = match unsafe { capture.GetNextPacketSize() } {
                Ok(packet) => packet,
                Err(error) => {
                    exit_error = Some(format!(
                        "IAudioCaptureClient::GetNextPacketSize failed: {error}"
                    ));
                    break;
                }
            };
            if packet == 0 {
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            let mut data: *mut u8 = std::ptr::null_mut();
            let mut frames: u32 = 0;
            let mut flags: u32 = 0;
            if let Err(error) =
                unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }
            {
                exit_error = Some(format!("IAudioCaptureClient::GetBuffer failed: {error}"));
                break;
            }
            let write_result = if flags & 2 != 0 {
                let silence = vec![0u8; frames as usize * 2];
                file.write_all(&silence)
            } else if !data.is_null() && frames > 0 {
                let slice = unsafe { std::slice::from_raw_parts(data, frames as usize * 2) };
                file.write_all(slice)
            } else {
                Ok(())
            };
            if let Err(error) = write_result.and_then(|()| file.flush()) {
                let _ = unsafe { capture.ReleaseBuffer(frames) };
                exit_error = Some(format!("cannot write the recording: {error}"));
                break;
            }
            if let Err(error) = unsafe { capture.ReleaseBuffer(frames) } {
                exit_error = Some(format!(
                    "IAudioCaptureClient::ReleaseBuffer failed: {error}"
                ));
                break;
            }
        }
        unsafe {
            let _ = client.Stop();
        }
        finalize_wav_header(&mut file).map_err(|error| error.to_string())?;
        file.flush().map_err(|error| error.to_string())?;
        match exit_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    })();
    if initialized.is_ok() {
        unsafe { CoUninitialize() };
    }
    result
}
