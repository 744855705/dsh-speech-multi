//! The remote's keys: direct HID, or BthPort ETW for the 26.2/A0 batch.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;

use crate::actions::Environment;
use crate::link::child_transport::ChildTransport;
use crate::link::child_transport::MessageHandler;
use crate::link::hex_decode;
use crate::platform::win32::binding_store::AddressBindings;
use crate::platform::win32::helper_process::{read_windows_firmware, start_helper};
use crate::platform::{KeyHandlers, KeyPath, KeyTransport, RemoteFrameSource};

/// Turn one raw ATT notification into the report shape the shared decoder reads.
pub fn report_for_decoder(data: &[u8]) -> Vec<u8> {
    if data.len() == 8 {
        let only_first = data[1..].iter().all(|byte| *byte == 0);
        if only_first {
            return vec![0x01, data[0], 0x00];
        }
    }
    if data.len() == 1 {
        return vec![0x01, data[0], 0x00];
    }
    if data.len() == 2 {
        return vec![0x01, data[0], data[1]];
    }
    data.to_vec()
}

/// Decide which helper mode/arguments one firmware uses.
pub fn choose_key_args(
    firmware: Option<&str>,
    address: &str,
    binding: Option<u64>,
) -> Result<Vec<String>, String> {
    let Some(firmware) = firmware else {
        return Err(
            "the remote’s firmware could not be read; wake the remote and retry".to_string(),
        );
    };
    if firmware.starts_with("26.2") {
        let Some(handle) = binding else {
            return Err(
                "Windows could not match the selected 26.2 remote’s Bluetooth link; wake the remote and retry"
                    .to_string(),
            );
        };
        return Ok(vec![
            address.to_string(),
            "etw".to_string(),
            handle.to_string(),
        ]);
    }
    Ok(vec![address.to_string(), "hid".to_string()])
}

struct WinKeyTransport {
    helper: ChildTransport,
    path: String,
}

#[async_trait]
impl KeyTransport for WinKeyTransport {
    fn path(&self) -> &str {
        &self.path
    }

    async fn ended(&self) {
        self.helper.ended().await;
    }

    fn close(&self) {
        self.helper.stop();
    }
}

/// Open the key stream for one remote.
pub async fn open_keys(
    address: &str,
    handlers: KeyHandlers,
    bindings: Option<Arc<AddressBindings>>,
    environment: &Environment,
) -> Result<Arc<dyn KeyTransport>, String> {
    let firmware = read_windows_firmware(address, environment).await;
    let binding = if firmware
        .as_deref()
        .is_some_and(|value| value.starts_with("26.2"))
    {
        match &bindings {
            Some(store) => store.wait(address, 12_000).await,
            None => None,
        }
    } else {
        None
    };
    let args = choose_key_args(firmware.as_deref(), address, binding)?;
    let announced = Arc::new(AtomicBool::new(false));
    let handlers_for_message = handlers.clone();
    let address_owned = address.to_string();
    let on_message: MessageHandler = Arc::new(move |message| {
        if message.event != "report" {
            return;
        }
        let Some(data) = message.data.as_deref() else {
            return;
        };
        let Some(raw) = hex_decode(data) else {
            return;
        };
        let hid = message.channel.as_deref() == Some("hid");
        if !announced.swap(true, Ordering::SeqCst) {
            handlers_for_message.emit_path(if hid { KeyPath::Hid } else { KeyPath::Etw });
        }
        let report = report_for_decoder(&raw);
        let source = RemoteFrameSource::with_channel(
            address_owned.clone(),
            if hid { "win32-hid" } else { "win32-etw" },
        );
        handlers_for_message.emit_report(&report, Some(&source));
    });
    let helper = start_helper("keys", args, on_message, None, environment).await?;
    Ok(Arc::new(WinKeyTransport {
        helper,
        path: format!("win32:{address}"),
    }))
}
