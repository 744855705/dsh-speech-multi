//! The remote's keys, over every path this machine can use at once.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;

use crate::actions::Environment;
use crate::address::normalize_address;
use crate::link::child_transport::{ChildTransport, MessageHandler};
use crate::link::end_signal::EndSignal;
use crate::link::hex_decode;
use crate::platform::darwin::helper_process::{resolve_remote_peripheral, start_helper};
use crate::platform::darwin::log_keys::open_log_keys;
use crate::platform::darwin::profile::is_profile_installed;
use crate::platform::{KeyHandlers, KeyPath, KeyTransport, RemoteFrameSource};

const PROFILE_RECHECK_MS: u64 = 60_000;

type ReportSink = Arc<dyn Fn(&[u8], KeyPath) + Send + Sync>;
type BytesSink = Arc<dyn Fn(&[u8]) + Send + Sync>;

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Whether one native helper report belongs to the selected remote.
pub fn accepts_native_report(
    wanted_address: &str,
    expected_peripheral: &str,
    reported_address: Option<&str>,
    reported_peripheral: Option<&str>,
) -> bool {
    let reported_address = reported_address
        .map(|value| normalize_address(Some(value)).unwrap_or_else(|| value.trim().to_uppercase()));
    if reported_address.as_deref() != Some(wanted_address) {
        return false;
    }
    let Some(reported_peripheral) = reported_peripheral else {
        return false;
    };
    reported_peripheral.trim().to_uppercase() == expected_peripheral
}

struct DarwinKeyTransport {
    native: ChildTransport,
    log: Arc<Mutex<Option<Arc<dyn KeyTransport>>>>,
    watcher: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    closed: Arc<AtomicBool>,
    signal: EndSignal,
    path: String,
}

#[async_trait]
impl KeyTransport for DarwinKeyTransport {
    fn path(&self) -> &str {
        &self.path
    }

    async fn ended(&self) {
        self.signal.wait().await;
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.native.stop();
        if let Some(watcher) = lock_recover(&self.watcher).take() {
            watcher.abort();
        }
        if let Some(log) = lock_recover(&self.log).take() {
            log.close();
        }
        self.signal.end();
    }
}

/// Open the remote's key stream.
pub async fn open_keys(
    address: &str,
    handlers: KeyHandlers,
    environment: &Environment,
) -> Result<Arc<dyn KeyTransport>, String> {
    let expected_peripheral = resolve_remote_peripheral(address, environment)
        .await
        .map_err(|error| {
            format!(
                "cannot resolve the selected remote's CoreBluetooth identity for {address}: {error}"
            )
        })?
        .trim()
        .to_uppercase();
    if expected_peripheral.is_empty() {
        return Err(format!(
            "cannot resolve the selected remote's CoreBluetooth identity for {address}"
        ));
    }
    let wanted_address =
        normalize_address(Some(address)).unwrap_or_else(|| address.trim().to_uppercase());
    let signal = EndSignal::new();
    let closed = Arc::new(AtomicBool::new(false));
    let saw_report = Arc::new(AtomicBool::new(false));
    let log_handle: Arc<Mutex<Option<Arc<dyn KeyTransport>>>> = Arc::new(Mutex::new(None));
    let address_owned = address.to_string();
    let wanted_for_deliver = wanted_address.clone();
    let handlers_for_deliver = handlers.clone();
    let saw_for_deliver = saw_report.clone();
    let closed_for_deliver = closed.clone();
    let deliver: ReportSink = Arc::new(move |data, path| {
        if closed_for_deliver.load(Ordering::SeqCst) {
            return;
        }
        if !saw_for_deliver.swap(true, Ordering::SeqCst) {
            handlers_for_deliver.emit_path(path);
        }
        handlers_for_deliver.emit_report(
            data,
            Some(&RemoteFrameSource::with_channel(
                wanted_for_deliver.clone(),
                path.as_str(),
            )),
        );
    });

    let deliver_for_native = deliver.clone();
    let wanted_for_native = wanted_address.clone();
    let expected_for_native = expected_peripheral.clone();
    let on_message: MessageHandler = Arc::new(move |message| {
        if message.event != "report" {
            return;
        }
        let Some(data) = message.data.as_deref() else {
            return;
        };
        if !accepts_native_report(
            &wanted_for_native,
            &expected_for_native,
            message.address.as_deref(),
            message.peripheral.as_deref(),
        ) {
            return;
        }
        if !data.is_empty() {
            if let Some(bytes) = hex_decode(data) {
                deliver_for_native(&bytes, KeyPath::Hid);
            }
        }
    });
    let signal_for_end = signal.clone();
    let closed_for_end = closed.clone();
    let on_end: crate::link::child_transport::EndHandler = Arc::new(move || {
        if !closed_for_end.load(Ordering::SeqCst) {
            signal_for_end.end();
        }
    });
    let native = start_helper(
        "keys",
        vec![address.to_string()],
        on_message,
        Some(on_end),
        environment,
    )
    .await?;

    let watcher_closed = closed.clone();
    let watcher_saw = saw_report.clone();
    let watcher_handlers = handlers.clone();
    let watcher_log = log_handle.clone();
    let watcher_deliver = deliver.clone();
    let watcher_address = address_owned.clone();
    let watcher_peripheral = expected_peripheral.clone();
    let watcher_env = environment.clone();
    let watcher = tokio::spawn(async move {
        let mut checks = 0u32;
        loop {
            if watcher_closed.load(Ordering::SeqCst) {
                return;
            }
            if !is_profile_installed(true).await {
                checks += 1;
                if checks > 1 && !watcher_saw.load(Ordering::SeqCst) {
                    watcher_handlers.emit_silent(
                        "this remote sends reports macOS drops; install the Bluetooth logging profile on the settings page to read its keys",
                    );
                }
                tokio::time::sleep(Duration::from_millis(PROFILE_RECHECK_MS)).await;
                continue;
            }
            let deliver_for_log = watcher_deliver.clone();
            let on_report: BytesSink = Arc::new(move |data| deliver_for_log(data, KeyPath::Log));
            match open_log_keys(
                &watcher_address,
                &watcher_peripheral,
                on_report,
                &watcher_env,
            )
            .await
            {
                Ok(transport) => {
                    if watcher_closed.load(Ordering::SeqCst) {
                        transport.close();
                        return;
                    }
                    *lock_recover(&watcher_log) = Some(transport.clone());
                    transport.ended().await;
                    let mut handle = lock_recover(&watcher_log);
                    if let Some(current) = handle.as_ref() {
                        if Arc::ptr_eq(current, &transport) {
                            *handle = None;
                        }
                    }
                    return;
                }
                Err(error) => {
                    watcher_handlers.emit_silent(&error);
                    tokio::time::sleep(Duration::from_millis(PROFILE_RECHECK_MS)).await;
                }
            }
        }
    });

    Ok(Arc::new(DarwinKeyTransport {
        native,
        log: log_handle,
        watcher: Arc::new(Mutex::new(Some(watcher))),
        closed,
        signal,
        path: address.to_string(),
    }))
}
