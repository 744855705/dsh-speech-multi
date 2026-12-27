//! Bridge between the voice helper's GATT connection and the ETW key filter.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::oneshot;

type Waiter = (u64, oneshot::Sender<Option<u64>>);

struct BindingState {
    generations: HashMap<String, u64>,
    handles: HashMap<String, u64>,
    waiters: HashMap<String, Vec<Waiter>>,
    next_waiter: u64,
}

impl BindingState {
    fn new() -> Self {
        Self {
            generations: HashMap::new(),
            handles: HashMap::new(),
            waiters: HashMap::new(),
            next_waiter: 0,
        }
    }
}

/// Per-address binding store for the ETW key helper.
pub struct AddressBindings {
    state: Mutex<BindingState>,
}

impl Default for AddressBindings {
    fn default() -> Self {
        Self::new()
    }
}

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl AddressBindings {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(BindingState::new()),
        }
    }

    /// Start a new voice connection for an address, invalidating the old handle.
    pub fn begin(&self, address: &str) -> u64 {
        let mut state = lock_recover(&self.state);
        let generation = state.generations.get(address).copied().unwrap_or(0) + 1;
        state.generations.insert(address.to_string(), generation);
        state.handles.remove(address);
        generation
    }

    /// Publish the handle of the current voice connection and release waiters.
    pub fn publish(&self, address: &str, handle: u64, generation: u64) {
        let mut state = lock_recover(&self.state);
        if state.generations.get(address).copied() != Some(generation) {
            return;
        }
        state.handles.insert(address.to_string(), handle);
        if let Some(waiters) = state.waiters.remove(address) {
            for (_, waiter) in waiters {
                let _ = waiter.send(Some(handle));
            }
        }
    }

    /// Drop the handle of a connection that ended.
    pub fn forget(&self, address: &str, generation: u64) {
        let mut state = lock_recover(&self.state);
        if state.generations.get(address).copied() == Some(generation) {
            state.handles.remove(address);
        }
    }

    /// Resolve when the current voice connection has a handle.
    pub async fn wait(&self, address: &str, timeout_ms: u64) -> Option<u64> {
        let (waiter_id, receiver) = {
            let mut state = lock_recover(&self.state);
            if let Some(handle) = state.handles.get(address).copied() {
                return Some(handle);
            }
            let waiter_id = state.next_waiter;
            state.next_waiter += 1;
            let (sender, receiver) = oneshot::channel();
            state
                .waiters
                .entry(address.to_string())
                .or_default()
                .push((waiter_id, sender));
            (waiter_id, receiver)
        };
        match tokio::time::timeout(Duration::from_millis(timeout_ms), receiver).await {
            Ok(Ok(handle)) => handle,
            _ => {
                let mut state = lock_recover(&self.state);
                if let Some(waiters) = state.waiters.get_mut(address) {
                    waiters.retain(|(id, _)| *id != waiter_id);
                    if waiters.is_empty() {
                        state.waiters.remove(address);
                    }
                }
                None
            }
        }
    }
}
