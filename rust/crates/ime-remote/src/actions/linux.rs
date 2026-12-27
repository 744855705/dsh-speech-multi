//! Linux system actions: native `/dev/uinput` keyboard injection and xdg-open.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::{Arc, LazyLock, Mutex};

use async_trait::async_trait;

use crate::actions::{
    chord::parse_chord, Environment, KeyboardPlatform, Launcher, PlatformActions,
};
use crate::platform::{needs, ready, AccessState, AccessStep, ParsedChord};

/// The mounted uinput device; udev only grants access, never creates it.
pub const UINPUT_DEVICE: &str = "/dev/uinput";

/// Rule shown in the settings page; this plugin never writes it itself.
pub const UINPUT_UDEV_COMMAND: &str = "sudo tee /etc/udev/rules.d/99-dsh-speech-ime-remote.rules >/dev/null <<'RULE'\nSUBSYSTEM==\"misc\", KERNEL==\"uinput\", TAG+=\"uaccess\"\nRULE\nsudo udevadm control --reload-rules\nsudo udevadm trigger --subsystem-match=misc";

/// Linux input-event codes for the canonical `KeyboardEvent.code` names.
pub static LINUX_KEY_CODES: LazyLock<HashMap<&'static str, u16>> = LazyLock::new(|| {
    HashMap::from([
        ("Escape", 1),
        ("Digit1", 2),
        ("Digit2", 3),
        ("Digit3", 4),
        ("Digit4", 5),
        ("Digit5", 6),
        ("Digit6", 7),
        ("Digit7", 8),
        ("Digit8", 9),
        ("Digit9", 10),
        ("Digit0", 11),
        ("Minus", 12),
        ("Equal", 13),
        ("Backspace", 14),
        ("Tab", 15),
        ("KeyQ", 16),
        ("KeyW", 17),
        ("KeyE", 18),
        ("KeyR", 19),
        ("KeyT", 20),
        ("KeyY", 21),
        ("KeyU", 22),
        ("KeyI", 23),
        ("KeyO", 24),
        ("KeyP", 25),
        ("BracketLeft", 26),
        ("BracketRight", 27),
        ("Enter", 28),
        ("ControlLeft", 29),
        ("KeyA", 30),
        ("KeyS", 31),
        ("KeyD", 32),
        ("KeyF", 33),
        ("KeyG", 34),
        ("KeyH", 35),
        ("KeyJ", 36),
        ("KeyK", 37),
        ("KeyL", 38),
        ("Semicolon", 39),
        ("Quote", 40),
        ("Backquote", 41),
        ("ShiftLeft", 42),
        ("Backslash", 43),
        ("KeyZ", 44),
        ("KeyX", 45),
        ("KeyC", 46),
        ("KeyV", 47),
        ("KeyB", 48),
        ("KeyN", 49),
        ("KeyM", 50),
        ("Comma", 51),
        ("Period", 52),
        ("Slash", 53),
        ("ShiftRight", 54),
        ("NumpadMultiply", 55),
        ("AltLeft", 56),
        ("Space", 57),
        ("CapsLock", 58),
        ("F1", 59),
        ("F2", 60),
        ("F3", 61),
        ("F4", 62),
        ("F5", 63),
        ("F6", 64),
        ("F7", 65),
        ("F8", 66),
        ("F9", 67),
        ("F10", 68),
        ("NumLock", 69),
        ("ScrollLock", 70),
        ("Numpad7", 71),
        ("Numpad8", 72),
        ("Numpad9", 73),
        ("NumpadSubtract", 74),
        ("Numpad4", 75),
        ("Numpad5", 76),
        ("Numpad6", 77),
        ("NumpadAdd", 78),
        ("Numpad1", 79),
        ("Numpad2", 80),
        ("Numpad3", 81),
        ("Numpad0", 82),
        ("NumpadDecimal", 83),
        ("F11", 87),
        ("F12", 88),
        ("NumpadEnter", 96),
        ("ControlRight", 97),
        ("NumpadDivide", 98),
        ("PrintScreen", 99),
        ("AltRight", 100),
        ("Home", 102),
        ("ArrowUp", 103),
        ("PageUp", 104),
        ("ArrowLeft", 105),
        ("ArrowRight", 106),
        ("End", 107),
        ("ArrowDown", 108),
        ("PageDown", 109),
        ("Insert", 110),
        ("Delete", 111),
        ("AudioVolumeMute", 113),
        ("AudioVolumeDown", 114),
        ("AudioVolumeUp", 115),
        ("Pause", 119),
        ("MetaLeft", 125),
        ("MetaRight", 126),
        ("ContextMenu", 127),
        ("MediaTrackNext", 163),
        ("MediaPlayPause", 164),
        ("MediaTrackPrevious", 165),
        ("MediaStop", 166),
        ("F13", 183),
        ("F14", 184),
        ("F15", 185),
        ("F16", 186),
        ("F17", 187),
        ("F18", 188),
        ("F19", 189),
        ("F20", 190),
        ("F21", 191),
        ("F22", 192),
        ("F23", 193),
        ("F24", 194),
    ])
});

/// Linux X11 keysym table used by the settings-page hotkey spec.
pub static LINUX_X11_KEYSYMS: LazyLock<HashMap<&'static str, u32>> = LazyLock::new(|| {
    HashMap::from([
        ("Space", 32),
        ("Enter", 65293),
        ("Tab", 65289),
        ("Escape", 65307),
        ("Backspace", 65288),
        ("Delete", 65535),
        ("Insert", 65379),
        ("Home", 65360),
        ("End", 65367),
        ("PageUp", 65365),
        ("PageDown", 65366),
        ("ArrowLeft", 65361),
        ("ArrowUp", 65362),
        ("ArrowRight", 65363),
        ("ArrowDown", 65364),
        ("F1", 65470),
        ("F2", 65471),
        ("F3", 65472),
        ("F4", 65473),
        ("F5", 65474),
        ("F6", 65475),
        ("F7", 65476),
        ("F8", 65477),
        ("F9", 65478),
        ("F10", 65479),
        ("F11", 65480),
        ("F12", 65481),
        ("F13", 65482),
        ("F14", 65483),
        ("F15", 65484),
        ("F16", 65485),
        ("F17", 65486),
        ("F18", 65487),
        ("F19", 65488),
        ("F20", 65489),
        ("F21", 65490),
        ("F22", 65491),
        ("F23", 65492),
        ("F24", 65493),
        ("KeyA", 97),
        ("KeyB", 98),
        ("KeyC", 99),
        ("KeyD", 100),
        ("KeyE", 101),
        ("KeyF", 102),
        ("KeyG", 103),
        ("KeyH", 104),
        ("KeyI", 105),
        ("KeyJ", 106),
        ("KeyK", 107),
        ("KeyL", 108),
        ("KeyM", 109),
        ("KeyN", 110),
        ("KeyO", 111),
        ("KeyP", 112),
        ("KeyQ", 113),
        ("KeyR", 114),
        ("KeyS", 115),
        ("KeyT", 116),
        ("KeyU", 117),
        ("KeyV", 118),
        ("KeyW", 119),
        ("KeyX", 120),
        ("KeyY", 121),
        ("KeyZ", 122),
        ("Digit0", 48),
        ("Digit1", 49),
        ("Digit2", 50),
        ("Digit3", 51),
        ("Digit4", 52),
        ("Digit5", 53),
        ("Digit6", 54),
        ("Digit7", 55),
        ("Digit8", 56),
        ("Digit9", 57),
        ("Comma", 44),
        ("Period", 46),
        ("Slash", 47),
        ("Backslash", 92),
        ("Backquote", 96),
        ("Minus", 45),
        ("Equal", 61),
        ("Semicolon", 59),
        ("Quote", 39),
        ("BracketLeft", 91),
        ("BracketRight", 93),
        ("Numpad0", 65456),
        ("Numpad1", 65457),
        ("Numpad2", 65458),
        ("Numpad3", 65459),
        ("Numpad4", 65460),
        ("Numpad5", 65461),
        ("Numpad6", 65462),
        ("Numpad7", 65463),
        ("Numpad8", 65464),
        ("Numpad9", 65465),
        ("NumpadMultiply", 65450),
        ("NumpadAdd", 65451),
        ("NumpadSubtract", 65453),
        ("NumpadDecimal", 65454),
        ("NumpadDivide", 65455),
        ("NumpadEnter", 65421),
    ])
});

fn modifier_codes() -> [(&'static str, u16); 4] {
    let lookup = |name: &str| LINUX_KEY_CODES.get(name).copied().unwrap_or(0);
    [
        ("ctrl", lookup("ControlLeft")),
        ("alt", lookup("AltLeft")),
        ("shift", lookup("ShiftLeft")),
        ("meta", lookup("MetaLeft")),
    ]
}

/// Translate one parsed chord to the ordered Linux input codes.
pub fn linux_key_codes(chord: &ParsedChord) -> Result<Vec<u16>, String> {
    let key = LINUX_KEY_CODES
        .get(chord.code.as_str())
        .copied()
        .ok_or_else(|| format!("the Linux uinput backend does not support {}", chord.code))?;
    let mut codes = Vec::new();
    for (name, code) in modifier_codes() {
        let enabled = match name {
            "ctrl" => chord.ctrl,
            "alt" => chord.alt,
            "shift" => chord.shift,
            "meta" => chord.meta,
            _ => false,
        };
        if enabled {
            codes.push(code);
        }
    }
    codes.push(key);
    Ok(codes)
}

/// Parse one expression to Linux evdev codes.
pub fn parse_linux_codes(expression: &str) -> Option<Vec<u16>> {
    let chord = parse_chord(expression)?;
    linux_key_codes(&chord).ok()
}

fn uinput_access() -> AccessState {
    let writable = std::fs::OpenOptions::new()
        .write(true)
        .open(UINPUT_DEVICE)
        .is_ok();
    if writable {
        return ready();
    }
    needs(
        "this account cannot write to /dev/uinput",
        vec![AccessStep {
            label: "Install this udev rule (grants only the active login session), then reconnect"
                .to_string(),
            command: Some(UINPUT_UDEV_COMMAND.to_string()),
            file: None,
        }],
    )
}

/// One open virtual input device.
pub trait UinputDevice: Send {
    fn inject_codes(&mut self, codes: &[u16], hold_ms: u64) -> Result<(), String>;
}

/// Opens virtual input devices for the persistent injector worker.
pub trait UinputBackend: Send + 'static {
    fn open_device(&self, path: &str) -> Result<Box<dyn UinputDevice>, String>;
}

enum WorkerRequest {
    Inject {
        codes: Vec<u16>,
        hold_ms: u64,
        response: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    Shutdown,
}

/// A dedicated thread that keeps one uinput device open across injections.
pub struct PersistentInjector<B: UinputBackend> {
    sender: tokio::sync::mpsc::UnboundedSender<WorkerRequest>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    _backend: PhantomData<fn() -> B>,
}

impl<B: UinputBackend> PersistentInjector<B> {
    pub fn new(backend: B, path: impl Into<String>) -> Result<Self, String> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let path = path.into();
        let handle = std::thread::Builder::new()
            .name("ime-remote-uinput".to_string())
            .spawn(move || worker_loop(backend, path, receiver))
            .map_err(|error| format!("cannot start the uinput injector thread: {error}"))?;
        Ok(Self {
            sender,
            thread: Mutex::new(Some(handle)),
            _backend: PhantomData,
        })
    }

    pub async fn inject(&self, codes: &[u16], hold_ms: u64) -> Result<(), String> {
        let (response, receiver) = tokio::sync::oneshot::channel();
        self.sender
            .send(WorkerRequest::Inject {
                codes: codes.to_vec(),
                hold_ms,
                response,
            })
            .map_err(|_| "the uinput injector thread is not running".to_string())?;
        receiver
            .await
            .map_err(|_| "the uinput injector thread did not answer".to_string())?
    }
}

impl<B: UinputBackend> Drop for PersistentInjector<B> {
    fn drop(&mut self) {
        let _ = self.sender.send(WorkerRequest::Shutdown);
        let handle = match self.thread.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

fn worker_loop<B: UinputBackend>(
    backend: B,
    path: String,
    mut receiver: tokio::sync::mpsc::UnboundedReceiver<WorkerRequest>,
) {
    let mut device: Option<Box<dyn UinputDevice>> = None;
    while let Some(request) = receiver.blocking_recv() {
        match request {
            WorkerRequest::Shutdown => break,
            WorkerRequest::Inject {
                codes,
                hold_ms,
                response,
            } => {
                let result = inject_with_rebuild(&backend, &path, &mut device, &codes, hold_ms);
                let _ = response.send(result);
            }
        }
    }
}

fn inject_with_rebuild<B: UinputBackend>(
    backend: &B,
    path: &str,
    device: &mut Option<Box<dyn UinputDevice>>,
    codes: &[u16],
    hold_ms: u64,
) -> Result<(), String> {
    ensure_device(backend, path, device)?;
    let first = match device.as_mut() {
        Some(open) => open.inject_codes(codes, hold_ms),
        None => Err("the uinput device is not open".to_string()),
    };
    match first {
        Ok(()) => Ok(()),
        Err(_) => {
            *device = None;
            ensure_device(backend, path, device)?;
            match device.as_mut() {
                Some(open) => open.inject_codes(codes, hold_ms),
                None => Err("the uinput device is not open".to_string()),
            }
        }
    }
}

fn ensure_device<B: UinputBackend>(
    backend: &B,
    path: &str,
    device: &mut Option<Box<dyn UinputDevice>>,
) -> Result<(), String> {
    if device.is_none() {
        *device = Some(backend.open_device(path)?);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod native {
    #![allow(unsafe_code)]

    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    use std::time::Duration;

    use super::{UinputBackend, UinputDevice};

    const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
    const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
    const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
    const UI_DEV_CREATE: libc::c_ulong = 0x5501;
    const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
    const EV_SYN: u16 = 0;
    const EV_KEY: u16 = 1;
    const SYN_REPORT: u16 = 0;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct InputId {
        bustype: u16,
        vendor: u16,
        product: u16,
        version: u16,
    }

    #[repr(C)]
    struct UinputSetup {
        id: InputId,
        name: [u8; 80],
        ff_effects_max: u32,
    }

    #[repr(C)]
    struct InputEvent {
        tv_sec: i64,
        tv_usec: i64,
        event_type: u16,
        code: u16,
        value: i32,
    }

    pub struct NativeUinputBackend;

    impl UinputBackend for NativeUinputBackend {
        fn open_device(&self, path: &str) -> Result<Box<dyn UinputDevice>, String> {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path)
                .map_err(|error| format!("cannot open {path}: {error}"))?;
            let fd = file.as_raw_fd();
            unsafe {
                ioctl_int(fd, UI_SET_EVBIT, EV_KEY as libc::c_int)?;
                for code in 0..256i32 {
                    ioctl_int(fd, UI_SET_KEYBIT, code)?;
                }
                let mut name = [0u8; 80];
                let source = b"dsh-speech-ime-remote";
                name[..source.len()].copy_from_slice(source);
                let setup = UinputSetup {
                    id: InputId {
                        bustype: 0x03,
                        vendor: 0x1234,
                        product: 0x5678,
                        version: 1,
                    },
                    name,
                    ff_effects_max: 0,
                };
                let ret = libc::ioctl(fd, UI_DEV_SETUP, &setup as *const UinputSetup);
                if ret != 0 {
                    return Err(format!(
                        "UI_DEV_SETUP failed: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                let ret = libc::ioctl(fd, UI_DEV_CREATE, 0);
                if ret != 0 {
                    return Err(format!(
                        "UI_DEV_CREATE failed: {}",
                        std::io::Error::last_os_error()
                    ));
                }
            }
            std::thread::sleep(Duration::from_millis(150));
            Ok(Box::new(NativeUinputDevice {
                file,
                created: true,
            }))
        }
    }

    struct NativeUinputDevice {
        file: std::fs::File,
        created: bool,
    }

    impl NativeUinputDevice {
        fn emit(&mut self, event_type: u16, code: u16, value: i32) -> Result<(), String> {
            let event = InputEvent {
                tv_sec: 0,
                tv_usec: 0,
                event_type,
                code,
                value,
            };
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    &event as *const InputEvent as *const u8,
                    std::mem::size_of::<InputEvent>(),
                )
            };
            self.file
                .write_all(bytes)
                .map_err(|error| format!("cannot write input event: {error}"))
        }
    }

    impl UinputDevice for NativeUinputDevice {
        fn inject_codes(&mut self, codes: &[u16], hold_ms: u64) -> Result<(), String> {
            for code in codes {
                self.emit(EV_KEY, *code, 1)?;
            }
            self.emit(EV_SYN, SYN_REPORT, 0)?;
            std::thread::sleep(Duration::from_millis(hold_ms.min(2000)));
            for code in codes.iter().rev() {
                self.emit(EV_KEY, *code, 0)?;
            }
            self.emit(EV_SYN, SYN_REPORT, 0)?;
            Ok(())
        }
    }

    impl Drop for NativeUinputDevice {
        fn drop(&mut self) {
            if self.created {
                unsafe {
                    let _ = libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY, 0);
                }
                self.created = false;
            }
        }
    }

    unsafe fn ioctl_int(
        fd: libc::c_int,
        request: libc::c_ulong,
        arg: libc::c_int,
    ) -> Result<(), String> {
        let ret = unsafe { libc::ioctl(fd, request, arg) };
        if ret != 0 {
            return Err(format!(
                "uinput ioctl failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
mod native {
    use super::{UinputBackend, UinputDevice};

    pub struct NativeUinputBackend;

    impl UinputBackend for NativeUinputBackend {
        fn open_device(&self, _path: &str) -> Result<Box<dyn UinputDevice>, String> {
            Err("uinput keyboard injection is only available on Linux".to_string())
        }
    }
}

/// A Linux keyboard injector using a persistent /dev/uinput device.
pub struct LinuxKeyInjector {
    injector: Result<PersistentInjector<native::NativeUinputBackend>, String>,
}

impl LinuxKeyInjector {
    pub fn new(_environment: &Environment) -> Self {
        Self::with_device(UINPUT_DEVICE)
    }

    pub fn with_device(device: impl Into<String>) -> Self {
        Self {
            injector: PersistentInjector::new(native::NativeUinputBackend, device.into()),
        }
    }
}

#[async_trait]
impl KeyboardPlatform for LinuxKeyInjector {
    async fn inject(&self, chord: &ParsedChord) -> Result<(), String> {
        let codes = linux_key_codes(chord)?;
        let injector = match &self.injector {
            Ok(injector) => injector,
            Err(error) => return Err(error.clone()),
        };
        injector.inject(&codes, 25).await
    }

    async fn access(&self) -> AccessState {
        uinput_access()
    }
}

/// Launcher using xdg-open.
pub struct LinuxLauncher;

#[async_trait]
impl Launcher for LinuxLauncher {
    async fn open(&self, target: &str) -> Result<(), String> {
        let mut child = speech_platform::hidden_tokio_command("xdg-open")
            .arg(target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|error| format!("cannot start xdg-open: {error}"))?;
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        Ok(())
    }
}

/// Build the Linux action backend.
pub fn create_actions(environment: &Environment) -> PlatformActions {
    PlatformActions {
        platform: "linux".to_string(),
        keyboard: Arc::new(LinuxKeyInjector::new(environment)),
        launcher: Arc::new(LinuxLauncher),
    }
}
