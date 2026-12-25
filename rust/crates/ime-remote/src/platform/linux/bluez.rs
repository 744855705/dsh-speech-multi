//! BlueZ transport: the remote's microphone over D-Bus, pure Rust zbus.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::StreamExt;
use tokio::sync::mpsc;
use zbus::fdo::{ManagedObjects, ObjectManagerProxy};
use zbus::names::OwnedInterfaceName;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};

use crate::address::normalize_address;
use crate::atvv::uuids;
use crate::link::end_signal::EndSignal;
use crate::link::frame_dedupe::{FrameDedupe, FRAME_DEDUPE_MS};
use crate::link::hex_encode;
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

/// Extract the real Bluetooth address from a BlueZ D-Bus object path.
pub fn address_from_dbus_path(path: &str) -> Option<String> {
    for part in path.split('/') {
        if !part.to_ascii_uppercase().starts_with("DEV_") {
            continue;
        }
        let octets_text = part.get(4..)?.to_ascii_uppercase();
        let octets: Vec<&str> = octets_text.split('_').collect();
        if octets.len() == 6
            && octets.iter().all(|octet| {
                octet.len() == 2 && octet.chars().all(|character| character.is_ascii_hexdigit())
            })
        {
            return Some(octets.join(":"));
        }
    }
    None
}

async fn managed_objects(connection: &Connection) -> Result<ManagedObjects, String> {
    let manager = ObjectManagerProxy::builder(connection)
        .destination("org.bluez")
        .map_err(|error| error.to_string())?
        .path("/")
        .map_err(|error| error.to_string())?
        .build()
        .await
        .map_err(|error| error.to_string())?;
    manager
        .get_managed_objects()
        .await
        .map_err(|error| error.to_string())
}

fn characteristic_uuid(props: &HashMap<String, OwnedValue>) -> Option<String> {
    let value = props.get("UUID")?;
    let cloned = value.try_clone().ok()?;
    String::try_from(cloned).ok()
}

fn object_map_entry<'a>(
    object: &'a HashMap<OwnedInterfaceName, HashMap<String, OwnedValue>>,
    interface: &str,
) -> Option<&'a HashMap<String, OwnedValue>> {
    object
        .iter()
        .find(|(name, _)| name.as_str() == interface)
        .map(|(_, properties)| properties)
}

enum Command {
    Write(Vec<u8>),
    Close,
}

struct BluezTransport {
    sender: mpsc::UnboundedSender<Command>,
    signal: EndSignal,
    aborts: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
}

#[async_trait]
impl VoiceTransport for BluezTransport {
    fn write(&self, data: &[u8]) -> bool {
        if self.signal.is_ended() {
            return false;
        }
        self.sender.send(Command::Write(data.to_vec())).is_ok()
    }

    async fn ended(&self) {
        self.signal.wait().await;
    }

    fn close(&self) {
        let _ = self.sender.send(Command::Close);
        let handles = {
            let mut guard = lock_recover(&self.aborts);
            std::mem::take(&mut *guard)
        };
        for handle in handles {
            handle.abort();
        }
        self.signal.end();
    }
}

/// Open the remote's ATVV endpoints over the system bus.
pub async fn open_atvv(
    address: &str,
    handlers: VoiceHandlers,
) -> Result<Arc<dyn VoiceTransport>, String> {
    let address = normalize_address(Some(address)).unwrap_or_else(|| address.trim().to_uppercase());
    let connection = Connection::system()
        .await
        .map_err(|error| format!("cannot connect to the system bus: {error}"))?;
    let objects = managed_objects(&connection).await?;
    let needle = format!("DEV_{}", address.replace(':', "_"));
    let device_path = objects
        .keys()
        .map(|path| path.as_str().to_string())
        .find(|path| path.to_uppercase().ends_with(&needle))
        .ok_or_else(|| "device not found".to_string())?;
    let mut characteristics: HashMap<String, String> = HashMap::new();
    for (path, object) in &objects {
        let path_text = path.as_str();
        if !path_text.starts_with(&device_path) {
            continue;
        }
        let Some(properties) = object_map_entry(object, "org.bluez.GattCharacteristic1") else {
            continue;
        };
        if let Some(uuid) = characteristic_uuid(properties) {
            characteristics.insert(uuid.to_lowercase(), path_text.to_string());
        }
    }
    for needed in [uuids::TRANSMIT, uuids::AUDIO, uuids::CONTROL] {
        if !characteristics.contains_key(needed) {
            return Err(format!("missing characteristic {needed}"));
        }
    }
    let transmit_path = characteristics
        .get(uuids::TRANSMIT)
        .cloned()
        .ok_or_else(|| format!("missing characteristic {}", uuids::TRANSMIT))?;
    let signal = EndSignal::new();
    let aborts: Arc<Mutex<Vec<tokio::task::AbortHandle>>> = Arc::new(Mutex::new(Vec::new()));
    let dedupe = Arc::new(Mutex::new(FrameDedupe::new(FRAME_DEDUPE_MS)));

    for uuid in [uuids::AUDIO, uuids::CONTROL] {
        let Some(characteristic_path) = characteristics.get(uuid).cloned() else {
            return Err(format!("missing characteristic {uuid}"));
        };
        let characteristic_proxy = Proxy::new(
            &connection,
            "org.bluez",
            characteristic_path.as_str(),
            "org.bluez.GattCharacteristic1",
        )
        .await
        .map_err(|error| error.to_string())?;
        let _: () = characteristic_proxy
            .call("StartNotify", &())
            .await
            .map_err(|error| error.to_string())?;
        let properties_proxy = Proxy::new(
            &connection,
            "org.bluez",
            characteristic_path.as_str(),
            "org.freedesktop.DBus.Properties",
        )
        .await
        .map_err(|error| error.to_string())?;
        let mut stream = properties_proxy
            .receive_signal("PropertiesChanged")
            .await
            .map_err(|error| error.to_string())?;
        let signal_for_task = signal.clone();
        let dedupe_for_task = dedupe.clone();
        let handlers_for_task = handlers.clone();
        let path_for_task = characteristic_path.clone();
        let handle = tokio::spawn(async move {
            while let Some(message) = stream.next().await {
                let Ok((interface, changed, _invalidated)) =
                    message
                        .body()
                        .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                else {
                    continue;
                };
                if interface != "org.bluez.GattCharacteristic1" {
                    continue;
                }
                let Some(value) = changed.get("Value") else {
                    continue;
                };
                let Ok(cloned) = value.try_clone() else {
                    continue;
                };
                let Ok(bytes) = Vec::<u8>::try_from(cloned) else {
                    continue;
                };
                if bytes.is_empty() {
                    continue;
                }
                let Some(frame_address) = address_from_dbus_path(&path_for_task) else {
                    continue;
                };
                {
                    let mut dedupe = lock_recover(&dedupe_for_task);
                    if !dedupe.accept(&path_for_task, &hex_encode(&bytes), now_ms()) {
                        continue;
                    }
                }
                let source = RemoteFrameSource::with_channel(frame_address, path_for_task.clone());
                handlers_for_task.emit(&bytes, Some(&source));
            }
            signal_for_task.end();
        });
        lock_recover(&aborts).push(handle.abort_handle());
    }

    let connection_for_writer = connection.clone();
    let transmit_path_owned = transmit_path.clone();
    let (sender, mut receiver) = mpsc::unbounded_channel::<Command>();
    let signal_for_writer = signal.clone();
    let aborts_for_writer = aborts.clone();
    let writer = tokio::spawn(async move {
        let transmit_proxy = match Proxy::new(
            &connection_for_writer,
            "org.bluez",
            transmit_path_owned.as_str(),
            "org.bluez.GattCharacteristic1",
        )
        .await
        {
            Ok(proxy) => proxy,
            Err(_) => {
                signal_for_writer.end();
                return;
            }
        };
        let mut options: HashMap<&str, OwnedValue> = HashMap::new();
        if let Ok(variant) = OwnedValue::try_from(Value::from("command")) {
            options.insert("type", variant);
        }
        while let Some(command) = receiver.recv().await {
            match command {
                Command::Write(data) => {
                    let result: Result<(), String> = transmit_proxy
                        .call("WriteValue", &(data, &options))
                        .await
                        .map_err(|error| error.to_string());
                    if result.is_err() {
                        signal_for_writer.end();
                        let handles = {
                            let mut guard = lock_recover(&aborts_for_writer);
                            std::mem::take(&mut *guard)
                        };
                        for handle in handles {
                            handle.abort();
                        }
                        return;
                    }
                }
                Command::Close => {
                    signal_for_writer.end();
                    return;
                }
            }
        }
        signal_for_writer.end();
    });
    lock_recover(&aborts).push(writer.abort_handle());
    Ok(Arc::new(BluezTransport {
        sender,
        signal,
        aborts,
    }))
}

/// Test hook exposing the object-map lookup typing without a bus.
pub fn characteristic_interface_name() -> &'static str {
    "org.bluez.GattCharacteristic1"
}

/// Keep the object-path type reachable for callers.
pub type ObjectPath = OwnedObjectPath;
