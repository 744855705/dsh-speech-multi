//! The remote's microphone over WinRT GATT through the native helper.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::actions::Environment;
use crate::link::child_transport::{ChildTransport, EndHandler, MessageHandler};
use crate::link::end_signal::EndSignal;
use crate::link::frame_dedupe::FrameDedupe;
use crate::link::hex_decode;
use crate::platform::win32::binding_store::AddressBindings;
use crate::platform::win32::helper_process::start_helper;
use crate::platform::{RemoteFrameSource, VoiceHandlers, VoiceTransport};

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

struct WinVoiceTransport {
    helper: ChildTransport,
    live: Arc<AtomicBool>,
    signal: EndSignal,
    bindings: Option<Arc<AddressBindings>>,
    address: String,
    generation: Option<u64>,
}

#[async_trait]
impl VoiceTransport for WinVoiceTransport {
    fn write(&self, data: &[u8]) -> bool {
        if !self.live.load(Ordering::SeqCst) {
            return false;
        }
        self.helper
            .send(&format!("write {}", crate::link::hex_encode(data)))
    }

    async fn ended(&self) {
        self.signal.wait().await;
    }

    fn close(&self) {
        self.live.store(false, Ordering::SeqCst);
        if let (Some(bindings), Some(generation)) = (&self.bindings, self.generation) {
            bindings.forget(&self.address, generation);
        }
        self.helper.stop();
        self.signal.end();
    }
}

/// Open the ATVV endpoints for one remote.
pub async fn open_voice(
    address: &str,
    handlers: VoiceHandlers,
    bindings: Option<Arc<AddressBindings>>,
    environment: &Environment,
) -> Result<Arc<dyn VoiceTransport>, String> {
    let live = Arc::new(AtomicBool::new(true));
    let signal = EndSignal::new();
    let dedupe = Arc::new(Mutex::new(FrameDedupe::new(
        crate::link::frame_dedupe::FRAME_DEDUPE_MS,
    )));
    let generation = bindings.as_ref().map(|store| store.begin(address));
    let handlers_for_message = handlers.clone();
    let dedupe_for_message = dedupe.clone();
    let address_for_message = address.to_string();
    let bindings_for_message = bindings.clone();
    let on_message: MessageHandler = Arc::new(move |message| {
        if message.event == "bound" {
            if let Some(handle) = message.handle {
                if let (Some(bindings), Some(generation)) = (&bindings_for_message, generation) {
                    bindings.publish(&address_for_message, handle, generation);
                }
            }
            return;
        }
        if message.event != "frame" {
            return;
        }
        let Some(data) = message.data.as_deref() else {
            return;
        };
        let channel = message.channel.clone().unwrap_or_default();
        {
            let mut dedupe = lock_recover(&dedupe_for_message);
            if !dedupe.accept(&channel, data, now_ms()) {
                return;
            }
        }
        let Some(bytes) = hex_decode(data) else {
            return;
        };
        let source = match message.channel {
            Some(_) => RemoteFrameSource::with_channel(
                address_for_message.clone(),
                format!("win32-{channel}"),
            ),
            None => RemoteFrameSource::with_channel(address_for_message.clone(), "win32-gatt"),
        };
        handlers_for_message.emit(&bytes, Some(&source));
    });
    let signal_for_end = signal.clone();
    let live_for_end = live.clone();
    let bindings_for_end = bindings.clone();
    let address_for_end = address.to_string();
    let on_end: EndHandler = Arc::new(move || {
        live_for_end.store(false, Ordering::SeqCst);
        if let (Some(bindings), Some(generation)) = (&bindings_for_end, generation) {
            bindings.forget(&address_for_end, generation);
        }
        signal_for_end.end();
    });
    let helper = start_helper(
        "voice",
        vec![address.to_string()],
        on_message,
        Some(on_end),
        environment,
    )
    .await?;
    Ok(Arc::new(WinVoiceTransport {
        helper,
        live,
        signal,
        bindings,
        address: address.to_string(),
        generation,
    }))
}
