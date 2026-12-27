//! The remote's microphone over CoreBluetooth through the Swift helper.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::actions::Environment;
use crate::address::normalize_address;
use crate::link::child_transport::{ChildTransport, EndHandler, MessageHandler};
use crate::link::end_signal::EndSignal;
use crate::link::frame_dedupe::{FrameDedupe, FRAME_DEDUPE_MS};
use crate::link::hex_decode;
use crate::platform::darwin::helper_process::start_helper;
use crate::platform::{LinkEvent, RemoteFrameSource, VoiceHandlers, VoiceTransport};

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

/// Map one helper lifecycle message to the voice link event it represents.
///
/// The helper only forwards `ready` again after the initial handshake was
/// already received by `start_helper`, so every `ready` here is a reconnect.
pub fn link_event_from_event(event: &str) -> Option<LinkEvent> {
    match event {
        "ended" => Some(LinkEvent::Ended),
        "ready" => Some(LinkEvent::Ready),
        _ => None,
    }
}

struct DarwinVoiceTransport {
    helper: ChildTransport,
    live: Arc<AtomicBool>,
    signal: EndSignal,
}

#[async_trait]
impl VoiceTransport for DarwinVoiceTransport {
    fn write(&self, data: &[u8]) -> bool {
        if !self.live.load(Ordering::SeqCst) {
            return false;
        }
        self.helper
            .send(&format!("write {}", crate::link::hex_encode(data)));
        true
    }

    async fn ended(&self) {
        self.signal.wait().await;
    }

    fn close(&self) {
        self.live.store(false, Ordering::SeqCst);
        self.helper.stop();
        self.signal.end();
    }
}

/// Open the remote's ATVV endpoints.
pub async fn open_atvv(
    address: &str,
    peripheral_id: &str,
    handlers: VoiceHandlers,
    environment: &Environment,
) -> Result<Arc<dyn VoiceTransport>, String> {
    let live = Arc::new(AtomicBool::new(true));
    let signal = EndSignal::new();
    let wanted_address =
        normalize_address(Some(address)).unwrap_or_else(|| address.trim().to_uppercase());
    let wanted_peripheral = peripheral_id.trim().to_uppercase();
    if wanted_peripheral.is_empty() {
        return Err(format!(
            "cannot open the remote {address}: no CoreBluetooth peripheral identity"
        ));
    }
    let bound_peripheral: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let source_problem: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let dedupe = Arc::new(Mutex::new(FrameDedupe::new(FRAME_DEDUPE_MS)));

    let bound_for_message = bound_peripheral.clone();
    let problem_for_message = source_problem.clone();
    let handlers_for_message = handlers.clone();
    let dedupe_for_message = dedupe.clone();
    let address_for_message = wanted_address.clone();
    let peripheral_for_message = wanted_peripheral.clone();
    let address_for_problem = address.to_string();
    let on_message: MessageHandler = Arc::new(move |message| {
        if let Some(event) = link_event_from_event(message.event.as_str()) {
            handlers_for_message.emit_link_event(event);
            return;
        }
        if message.event == "bound" {
            let reported_address = message
                .address
                .as_deref()
                .map(|value| {
                    normalize_address(Some(value)).unwrap_or_else(|| value.trim().to_uppercase())
                })
                .unwrap_or_default();
            let reported_peripheral = message
                .peripheral
                .as_deref()
                .map(|value| value.trim().to_uppercase())
                .unwrap_or_default();
            if reported_address == address_for_message
                && reported_peripheral == peripheral_for_message
            {
                *lock_recover(&bound_for_message) = Some(reported_peripheral);
            } else {
                *lock_recover(&problem_for_message) = Some(format!(
                    "the macOS helper bound another remote ({} / {}) instead of {} ({})",
                    if reported_address.is_empty() {
                        "unknown address"
                    } else {
                        reported_address.as_str()
                    },
                    if reported_peripheral.is_empty() {
                        "unknown peripheral"
                    } else {
                        reported_peripheral.as_str()
                    },
                    address_for_problem,
                    peripheral_for_message
                ));
            }
            return;
        }
        if message.event != "frame" {
            return;
        }
        let Some(data) = message.data.as_deref() else {
            return;
        };
        let reported_address = message
            .address
            .as_deref()
            .map(|value| {
                normalize_address(Some(value)).unwrap_or_else(|| value.trim().to_uppercase())
            })
            .unwrap_or_default();
        let reported_peripheral = message
            .peripheral
            .as_deref()
            .map(|value| value.trim().to_uppercase())
            .unwrap_or_default();
        if reported_address != address_for_message || reported_peripheral != peripheral_for_message
        {
            return;
        }
        if lock_recover(&problem_for_message).is_some() {
            return;
        }
        {
            let mut dedupe = lock_recover(&dedupe_for_message);
            if !dedupe.accept(message.channel.as_deref().unwrap_or(""), data, now_ms()) {
                return;
            }
        }
        let Some(bytes) = hex_decode(data) else {
            return;
        };
        let source = match message.channel {
            Some(channel) => RemoteFrameSource::with_channel(address_for_message.clone(), channel),
            None => RemoteFrameSource::new(address_for_message.clone()),
        };
        handlers_for_message.emit(&bytes, Some(&source));
    });
    let signal_for_end = signal.clone();
    let live_for_end = live.clone();
    let on_end: EndHandler = Arc::new(move || {
        live_for_end.store(false, Ordering::SeqCst);
        signal_for_end.end();
    });
    let helper = start_helper(
        "voice",
        vec![address.to_string(), wanted_peripheral.clone()],
        on_message,
        Some(on_end),
        environment,
    )
    .await?;
    if let Some(problem) = lock_recover(&source_problem).clone() {
        helper.stop();
        return Err(problem);
    }
    if lock_recover(&bound_peripheral).as_deref() != Some(wanted_peripheral.as_str()) {
        helper.stop();
        return Err(format!(
            "the macOS helper did not confirm it bound {address} ({wanted_peripheral})"
        ));
    }
    Ok(Arc::new(DarwinVoiceTransport {
        helper,
        live,
        signal,
    }))
}
