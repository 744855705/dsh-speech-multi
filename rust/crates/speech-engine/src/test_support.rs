//! Test-only scripted provider seam for backend cancellation and queue tests.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use speech_protocol::{CancellationToken, SharedConfig};

use crate::backend::{start_backend_with_provider, BackendOptions, RunningBackend};
use crate::provider_factory::Provider;
use crate::{ProviderFailure, Transcript};

/// Behaviour of one scripted transcription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptedMode {
    /// Wait until the request token is cancelled.
    Hang,
    /// Return a fixed transcript immediately.
    Succeed,
}

impl ScriptedMode {
    fn code(self) -> u8 {
        match self {
            Self::Hang => 0,
            Self::Succeed => 1,
        }
    }

    fn from_code(code: u8) -> Self {
        if code == 1 {
            Self::Succeed
        } else {
            Self::Hang
        }
    }
}

struct ScriptedInner {
    max_pending: u32,
    pending: AtomicU32,
    calls: AtomicU64,
    cancelled_calls: AtomicU64,
    mode: AtomicU8,
    delay_ms: AtomicU64,
}

/// Scripted provider injected through the `test-support` feature.
#[derive(Clone)]
pub struct ScriptedProvider {
    inner: Arc<ScriptedInner>,
}

impl ScriptedProvider {
    /// Build a scripted provider that hangs on every transcription until cancelled.
    #[must_use]
    pub fn new(config: &SharedConfig) -> Self {
        Self {
            inner: Arc::new(ScriptedInner {
                max_pending: config.max_pending.max(1),
                pending: AtomicU32::new(0),
                calls: AtomicU64::new(0),
                cancelled_calls: AtomicU64::new(0),
                mode: AtomicU8::new(ScriptedMode::Hang.code()),
                delay_ms: AtomicU64::new(0),
            }),
        }
    }

    /// Change the scripted behaviour.
    pub fn set_mode(&self, mode: ScriptedMode) {
        self.inner.mode.store(mode.code(), Ordering::SeqCst);
    }

    /// Delay applied to each successful transcript.
    pub fn set_delay_ms(&self, delay_ms: u64) {
        self.inner.delay_ms.store(delay_ms, Ordering::SeqCst);
    }

    /// Current mode.
    #[must_use]
    pub fn mode(&self) -> ScriptedMode {
        ScriptedMode::from_code(self.inner.mode.load(Ordering::SeqCst))
    }

    /// Number of transcriptions currently counted as pending.
    #[must_use]
    pub fn pending(&self) -> u32 {
        self.inner.pending.load(Ordering::SeqCst)
    }

    /// Number of transcriptions that started.
    #[must_use]
    pub fn calls(&self) -> u64 {
        self.inner.calls.load(Ordering::SeqCst)
    }

    /// Number of transcriptions that ended through cancellation.
    #[must_use]
    pub fn cancelled_calls(&self) -> u64 {
        self.inner.cancelled_calls.load(Ordering::SeqCst)
    }

    /// Provider state snapshot.
    #[must_use]
    pub fn snapshot(&self) -> Value {
        json!({ "phase": "ready" })
    }

    /// Never preparing.
    #[must_use]
    pub fn preparing(&self) -> bool {
        false
    }

    /// No local files to inspect.
    pub fn inspect(&self) {}

    /// Preparation is a no-op.
    pub async fn prepare(&self) -> Result<(), ProviderFailure> {
        Ok(())
    }

    /// Preparation cancellation is a no-op.
    pub async fn cancel(&self) {}

    /// Run one scripted transcription.
    pub async fn transcribe(
        &self,
        audio: &[u8],
        language: &str,
        _hotwords: Option<&[String]>,
        signal: &CancellationToken,
    ) -> Result<Transcript, ProviderFailure> {
        let _ = language;
        if signal.is_cancelled() {
            return Err(ProviderFailure::coded(
                "speech-multi request cancelled",
                "cancelled",
            ));
        }
        if self.inner.pending.load(Ordering::SeqCst) >= self.inner.max_pending {
            return Err(ProviderFailure::new(
                "speech-multi queue for scripted is full",
            ));
        }
        self.inner.pending.fetch_add(1, Ordering::SeqCst);
        let _guard = ScriptedPendingGuard(Arc::clone(&self.inner));
        self.inner.calls.fetch_add(1, Ordering::SeqCst);
        if self.mode() == ScriptedMode::Succeed {
            let delay_ms = self.inner.delay_ms.load(Ordering::SeqCst);
            if delay_ms > 0 {
                tokio::select! {
                    () = signal.cancelled() => {}
                    () = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
                }
                if signal.is_cancelled() {
                    self.inner.cancelled_calls.fetch_add(1, Ordering::SeqCst);
                    return Err(ProviderFailure::coded(
                        "speech-multi request cancelled",
                        "cancelled",
                    ));
                }
            }
        }
        match self.mode() {
            ScriptedMode::Hang => {
                signal.cancelled().await;
                self.inner.cancelled_calls.fetch_add(1, Ordering::SeqCst);
                Err(ProviderFailure::coded(
                    "speech-multi request cancelled",
                    "cancelled",
                ))
            }
            ScriptedMode::Succeed => Ok(Transcript {
                text: format!("scripted {} bytes", audio.len()),
                audio_seconds: 1.0,
                inference_seconds: 0.01,
            }),
        }
    }

    /// Unload is a no-op.
    pub async fn unload(&self) {}

    /// Dispose is a no-op.
    pub async fn dispose(&self) {}
}

struct ScriptedPendingGuard(Arc<ScriptedInner>);

impl Drop for ScriptedPendingGuard {
    fn drop(&mut self) {
        self.0.pending.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Start a backend whose provider is the given scripted provider.
pub async fn start_backend_with_scripted(
    options: BackendOptions,
    provider: ScriptedProvider,
) -> Result<Option<RunningBackend>, String> {
    start_backend_with_provider(options, Provider::Scripted(provider)).await
}
