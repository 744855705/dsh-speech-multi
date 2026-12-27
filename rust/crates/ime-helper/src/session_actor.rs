//! Single serialization domain for every IME trigger source.
//!
//! All trigger producers enqueue commands into one unbounded channel; a single
//! consumer task owns the synchronous state transitions, the local capture/pipeline
//! split and the FIFO transcription queue. Blocking recording/transcription work is
//! spawned as continuations that report back through the same channel.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use speech_protocol::CancellationToken;
use tokio::sync::{mpsc, oneshot};

use crate::auto_stop::{AutoStopOptions, SilenceAutoStop};
use crate::recorder::{start_recording, RecorderOptions};
use crate::session::{
    classify_transcript, hotwords_for, ActiveRecording, AvailabilityUpdate, CaptureState,
    ImeSessionEvent, InflightJob, RecordingSource, SessionInner, SessionState, SessionStateKind,
    StagedJob, TranscribeJob, TranscriptOutcome, TriggerSourceKind,
};
use crate::settings::{ImeSettings, TriggerMode};
use crate::triggers::{TriggerAction, TriggerEvent};

#[cfg(test)]
use std::sync::atomic::Ordering;

/// Maximum number of finished utterances in the IME-local queue: one in flight and two waiting.
const QUEUE_WAITING_LIMIT: usize = 2;

pub(crate) enum SessionCommand {
    Trigger(TriggerEvent),
    ToggleDictation(TriggerSourceKind),
    Cancel,
    Confirm,
    RemoteStart {
        id: u64,
        reply: oneshot::Sender<bool>,
    },
    RemoteFinish {
        id: u64,
        wav: Vec<u8>,
        reply: Option<oneshot::Sender<bool>>,
    },
    RemoteCancel {
        id: u64,
    },
    RemoteCancelActive,
    StartCompleted {
        start_id: u64,
        source: TriggerSourceKind,
        result: Box<Result<StartedUtterance, StartFailure>>,
    },
    TranscriptionCompleted {
        transcribe_id: u64,
        result: TranscriptionResult,
    },
    RecordingStopped {
        seq: u64,
        result: Result<Vec<u8>, String>,
    },
    AutoStop {
        recording_id: u64,
    },
    #[cfg(test)]
    TestBarrier(oneshot::Sender<crate::session::SessionTestSnapshot>),
}

pub(crate) struct StartedUtterance {
    recording: ActiveRecording,
    availability: Option<AvailabilityUpdate>,
}

pub(crate) struct StartFailure {
    message: String,
    code: Option<String>,
    availability: Option<AvailabilityUpdate>,
}

impl StartFailure {
    fn new(
        message: impl Into<String>,
        code: Option<&str>,
        availability: Option<AvailabilityUpdate>,
    ) -> Self {
        Self {
            message: message.into(),
            code: code.map(str::to_string),
            availability,
        }
    }

    fn cancelled() -> Self {
        Self::new("utterance start was cancelled", None, None)
    }
}

pub(crate) enum TranscriptionResult {
    Text(String),
    Cancelled,
    EngineFailed {
        message: String,
        code: Option<String>,
    },
}

/// Run the single consumer task until every sender has been dropped.
pub(crate) async fn run_session_actor(
    inner: Arc<SessionInner>,
    sender: mpsc::UnboundedSender<SessionCommand>,
    mut receiver: mpsc::UnboundedReceiver<SessionCommand>,
) {
    while let Some(command) = receiver.recv().await {
        let started = Instant::now();
        handle_command(&inner, &sender, command);
        let elapsed = started.elapsed();
        if elapsed > Duration::from_millis(50) {
            eprintln!("[ime-helper] slow session command took {elapsed:?}");
        }
    }
}

fn handle_command(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    command: SessionCommand,
) {
    match command {
        SessionCommand::Trigger(event) => handle_trigger(inner, sender, event),
        SessionCommand::ToggleDictation(source) => handle_toggle(inner, sender, source),
        SessionCommand::Cancel => cancel_utterance_now(inner),
        SessionCommand::Confirm => handle_confirm(inner),
        SessionCommand::RemoteStart { id, reply } => {
            let accepted = handle_remote_start(inner, id);
            let _ = reply.send(accepted);
        }
        SessionCommand::RemoteFinish { id, wav, reply } => {
            let accepted = handle_remote_finish(inner, sender, id, wav);
            if let Some(reply) = reply {
                let _ = reply.send(accepted);
            }
        }
        SessionCommand::RemoteCancel { id } => handle_remote_cancel(inner, id),
        SessionCommand::RemoteCancelActive => handle_remote_cancel_active(inner),
        SessionCommand::StartCompleted {
            start_id,
            source,
            result,
        } => handle_start_completed(inner, sender, start_id, source, *result),
        SessionCommand::TranscriptionCompleted {
            transcribe_id,
            result,
        } => handle_transcription_completed(inner, sender, transcribe_id, result),
        SessionCommand::RecordingStopped { seq, result } => {
            handle_recording_stopped(inner, sender, seq, result);
        }
        SessionCommand::AutoStop { recording_id } => {
            handle_auto_stop(inner, sender, recording_id);
        }
        #[cfg(test)]
        SessionCommand::TestBarrier(reply) => {
            let _ = reply.send(inner.test_snapshot());
        }
    }
}

fn emit_events(inner: &Arc<SessionInner>, events: Vec<ImeSessionEvent>) {
    for event in events {
        inner.emit(event);
    }
}

fn queue_preview_events(events: &mut Vec<ImeSessionEvent>, text: &str) {
    events.push(ImeSessionEvent::State {
        state: String::from("preview"),
        message: None,
        trigger_source: None,
        preview_text: Some(text.to_string()),
        preserve_error: None,
        provider_name: None,
        preparation_phase: None,
    });
    events.push(ImeSessionEvent::Preview {
        text: text.to_string(),
    });
}

fn push_preview_events(state: &mut SessionState, events: &mut Vec<ImeSessionEvent>, text: &str) {
    state.last_visible = SessionStateKind::Preview;
    queue_preview_events(events, text);
}

/// Emit one state event whenever the derived external state changes.
fn sync_visible_state(
    state: &mut SessionState,
    events: &mut Vec<ImeSessionEvent>,
    preserve_error: bool,
) {
    let desired = state.visible_state();
    if desired == state.last_visible {
        return;
    }
    state.last_visible = desired;
    match desired {
        SessionStateKind::Recording => {
            if let CaptureState::Recording(source) = state.capture {
                let trigger_source = match source {
                    RecordingSource::Local(kind) => kind,
                    RecordingSource::Remote(_) => TriggerSourceKind::Remote,
                };
                events.push(ImeSessionEvent::recording(trigger_source));
            }
        }
        SessionStateKind::Transcribing => {
            events.push(ImeSessionEvent::State {
                state: String::from("transcribing"),
                message: None,
                trigger_source: None,
                preview_text: None,
                preserve_error: None,
                provider_name: None,
                preparation_phase: None,
            });
        }
        SessionStateKind::Preview => {
            if let Some(preview) = state.preview.clone() {
                queue_preview_events(events, &preview);
            }
        }
        SessionStateKind::Idle => {
            events.push(ImeSessionEvent::idle(if preserve_error {
                Some(true)
            } else {
                None
            }));
        }
    }
}

fn flush_preview(state: &mut SessionState, events: &mut Vec<ImeSessionEvent>) {
    if let Some(text) = state.preview.take() {
        events.push(ImeSessionEvent::Commit { text });
    }
}

fn handle_trigger(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    event: TriggerEvent,
) {
    match event.action {
        TriggerAction::Press => handle_press(inner, sender, &event.source),
        TriggerAction::Release => handle_release(inner, sender),
        TriggerAction::Cancel => cancel_utterance_now(inner),
        TriggerAction::Confirm => handle_confirm(inner),
    }
}

fn handle_press(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    source_id: &str,
) {
    let (capture, trigger_mode, stopped) = {
        let guard = inner.lock_state();
        let Some(state) = guard.as_ref() else {
            return;
        };
        (
            state.capture,
            state.settings.trigger_mode,
            state.stopped,
        )
    };
    if stopped {
        return;
    }
    match capture {
        CaptureState::Idle => {
            start_local_utterance(inner, sender, trigger_source_for(source_id, trigger_mode));
        }
        CaptureState::Starting { .. } => {}
        CaptureState::Recording(_) => {
            if trigger_mode == TriggerMode::Toggle {
                begin_finish(inner, sender);
            }
        }
    }
}

fn trigger_source_for(source_id: &str, mode: TriggerMode) -> TriggerSourceKind {
    if source_id == "floating-mic" {
        TriggerSourceKind::FloatingMic
    } else if mode == TriggerMode::Hold {
        TriggerSourceKind::HoldKey
    } else {
        TriggerSourceKind::ToggleKey
    }
}

fn start_local_utterance(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    source: TriggerSourceKind,
) {
    let mut events = Vec::new();
    let mut rejected = false;
    let mut start_id = 0;
    {
        let mut guard = inner.lock_state();
        let Some(state) = guard.as_mut() else {
            return;
        };
        if state.stopped || !matches!(state.capture, CaptureState::Idle) {
            return;
        }
        if !state.settings.queue_utterances && state.pipeline_busy() {
            events.push(ImeSessionEvent::error_event(
                "当前正在转写，请稍候再试",
                Some("ime-busy"),
                Some(5_000),
            ));
            rejected = true;
        } else {
            if let Some(text) = state.preview.take() {
                events.push(ImeSessionEvent::Commit { text });
            }
            start_id = next_sequence(state);
            state.capture = CaptureState::Starting { start_id };
            state.pending_release = false;
        }
    }
    emit_events(inner, events);
    if rejected {
        return;
    }
    spawn_start_continuation(inner, sender, start_id, source);
}

fn handle_release(inner: &Arc<SessionInner>, sender: &mpsc::UnboundedSender<SessionCommand>) {
    let should_finish = {
        let mut guard = inner.lock_state();
        let Some(state) = guard.as_mut() else {
            return;
        };
        if state.stopped {
            return;
        }
        if state.settings.trigger_mode != TriggerMode::Hold {
            false
        } else if matches!(
            state.capture,
            CaptureState::Recording(RecordingSource::Local(_))
        ) {
            true
        } else {
            if matches!(state.capture, CaptureState::Starting { .. }) {
                state.pending_release = true;
            }
            false
        }
    };
    if should_finish {
        begin_finish(inner, sender);
    }
}

fn handle_confirm(inner: &Arc<SessionInner>) {
    let mut events = Vec::new();
    {
        let mut guard = inner.lock_state();
        let Some(state) = guard.as_mut() else {
            return;
        };
        if state.stopped || state.visible_state() != SessionStateKind::Preview {
            return;
        }
        let Some(text) = state.preview.take() else {
            return;
        };
        events.push(ImeSessionEvent::Commit { text });
        sync_visible_state(state, &mut events, false);
    }
    emit_events(inner, events);
}

fn handle_toggle(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    source: TriggerSourceKind,
) {
    let (capture, has_recording, stopped) = {
        let guard = inner.lock_state();
        let Some(state) = guard.as_ref() else {
            return;
        };
        (
            state.capture,
            state.recording.is_some(),
            state.stopped,
        )
    };
    if stopped {
        return;
    }
    match capture {
        CaptureState::Idle => start_local_utterance(inner, sender, source),
        CaptureState::Starting { .. } => {}
        CaptureState::Recording(_) => {
            if has_recording {
                begin_finish(inner, sender);
            }
        }
    }
}

fn handle_remote_start(inner: &Arc<SessionInner>, id: u64) -> bool {
    let mut events = Vec::new();
    let accepted;
    {
        let mut guard = inner.lock_state();
        let Some(state) = guard.as_mut() else {
            return false;
        };
        if state.stopped || !matches!(state.capture, CaptureState::Idle) {
            return false;
        }
        if !state.settings.queue_utterances && state.pipeline_busy() {
            return false;
        }
        if let Some(text) = state.preview.take() {
            events.push(ImeSessionEvent::Commit { text });
        }
        state.capture = CaptureState::Recording(RecordingSource::Remote(id));
        sync_visible_state(state, &mut events, false);
        accepted = true;
    }
    emit_events(inner, events);
    accepted
}

fn make_job(
    state: &SessionState,
    seq: u64,
    audio: Vec<u8>,
    source: TriggerSourceKind,
) -> TranscribeJob {
    let settings_snapshot = state.settings.clone();
    let hotwords = hotwords_for(&state.descriptor, &settings_snapshot);
    TranscribeJob {
        seq,
        audio,
        source,
        settings_snapshot,
        hotwords,
    }
}

fn handle_remote_finish(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    id: u64,
    wav: Vec<u8>,
) -> bool {
    let mut events = Vec::new();
    let accepted;
    {
        let mut guard = inner.lock_state();
        let Some(state) = guard.as_mut() else {
            return false;
        };
        if state.stopped
            || state.capture != CaptureState::Recording(RecordingSource::Remote(id))
        {
            return false;
        }
        state.capture = CaptureState::Idle;
        let seq = next_sequence(state);
        let job = make_job(state, seq, wav, TriggerSourceKind::Remote);
        state.staging.insert(
            seq,
            StagedJob {
                job,
                audio_ready: true,
            },
        );
        drain_staging(inner, state, sender, &mut events);
        sync_visible_state(state, &mut events, false);
        accepted = true;
    }
    emit_events(inner, events);
    accepted
}

fn handle_remote_cancel(inner: &Arc<SessionInner>, id: u64) {
    let mut events = Vec::new();
    {
        let mut guard = inner.lock_state();
        let Some(state) = guard.as_mut() else {
            return;
        };
        if state.capture != CaptureState::Recording(RecordingSource::Remote(id)) {
            return;
        }
        state.capture = CaptureState::Idle;
        sync_visible_state(state, &mut events, false);
    }
    emit_events(inner, events);
}

fn handle_remote_cancel_active(inner: &Arc<SessionInner>) {
    let mut events = Vec::new();
    {
        let mut guard = inner.lock_state();
        let Some(state) = guard.as_mut() else {
            return;
        };
        if !matches!(
            state.capture,
            CaptureState::Recording(RecordingSource::Remote(_))
        ) {
            return;
        }
        state.capture = CaptureState::Idle;
        sync_visible_state(state, &mut events, false);
    }
    emit_events(inner, events);
}

fn handle_auto_stop(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    recording_id: u64,
) {
    let should_finish = {
        let guard = inner.lock_state();
        guard.as_ref().is_some_and(|state| {
            !state.stopped
                && matches!(
                    state.capture,
                    CaptureState::Recording(RecordingSource::Local(_))
                )
                && state.recording_id == Some(recording_id)
                && state.recording.is_some()
        })
    };
    if should_finish {
        begin_finish(inner, sender);
    }
}

fn begin_finish(inner: &Arc<SessionInner>, sender: &mpsc::UnboundedSender<SessionCommand>) {
    let mut events = Vec::new();
    let stop_task = {
        let mut guard = inner.lock_state();
        let Some(state) = guard.as_mut() else {
            return;
        };
        if state.stopped {
            return;
        }
        let CaptureState::Recording(RecordingSource::Local(source)) = state.capture else {
            return;
        };
        if state.recording.is_none() {
            return;
        }
        if let Some(timer) = state.recording_timer.take() {
            timer.abort();
        }
        if let Some(timer) = state.auto_stop_timer.take() {
            timer.abort();
        }
        let Some(recording) = state.recording.take() else {
            return;
        };
        let seq = next_sequence(state);
        state.capture = CaptureState::Idle;
        state.recording_id = None;
        let job = make_job(state, seq, Vec::new(), source);
        state.staging.insert(
            seq,
            StagedJob {
                job,
                audio_ready: false,
            },
        );
        sync_visible_state(state, &mut events, false);
        Some((seq, recording))
    };
    emit_events(inner, events);
    if let Some((seq, recording)) = stop_task {
        let sender = sender.clone();
        tokio::spawn(async move {
            let result = recording.stop().await;
            let _ = sender.send(SessionCommand::RecordingStopped { seq, result });
        });
    }
}

/// Cancel the active local/remote utterance immediately and clean up asynchronously.
pub(crate) fn cancel_utterance_now(inner: &Arc<SessionInner>) {
    let mut events = Vec::new();
    let recording;
    {
        let mut guard = inner.lock_state();
        let Some(state) = guard.as_mut() else {
            return;
        };
        if let Some(timer) = state.recording_timer.take() {
            timer.abort();
        }
        if let Some(timer) = state.auto_stop_timer.take() {
            timer.abort();
        }
        recording = state.recording.take();
        if let Some(in_flight) = state.in_flight.take() {
            in_flight.cancel.cancel();
        }
        state.queue.clear();
        state.staging.clear();
        state.preview = None;
        state.capture = CaptureState::Idle;
        state.pending_release = false;
        state.recording_id = None;
        sync_visible_state(state, &mut events, false);
    }
    if let Some(recording) = recording {
        tokio::spawn(async move {
            let _ = recording.cancel().await;
        });
    }
    emit_events(inner, events);
}

fn spawn_start_continuation(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    start_id: u64,
    source: TriggerSourceKind,
) {
    #[cfg(test)]
    if let Some(hooks) = &inner.test_hooks {
        hooks.pending_starts.fetch_add(1, Ordering::SeqCst);
    }
    let inner = Arc::clone(inner);
    let sender = sender.clone();
    tokio::spawn(async move {
        let guard = StartCompletionGuard::new(
            Arc::clone(&inner),
            sender,
            start_id,
            source,
        );
        let result = start_utterance_async(&inner).await;
        guard.complete(result);
    });
}

struct StartCompletionGuard {
    inner: Arc<SessionInner>,
    sender: mpsc::UnboundedSender<SessionCommand>,
    start_id: u64,
    source: TriggerSourceKind,
    completed: bool,
}

impl StartCompletionGuard {
    fn new(
        inner: Arc<SessionInner>,
        sender: mpsc::UnboundedSender<SessionCommand>,
        start_id: u64,
        source: TriggerSourceKind,
    ) -> Self {
        Self {
            inner,
            sender,
            start_id,
            source,
            completed: false,
        }
    }

    fn complete(mut self, result: Result<StartedUtterance, StartFailure>) {
        let _ = self.sender.send(SessionCommand::StartCompleted {
            start_id: self.start_id,
            source: self.source,
            result: Box::new(result),
        });
        self.completed = true;
    }
}

impl Drop for StartCompletionGuard {
    fn drop(&mut self) {
        if !self.completed {
            let _ = self.sender.send(SessionCommand::StartCompleted {
                start_id: self.start_id,
                source: self.source,
                result: Box::new(Err(StartFailure::cancelled())),
            });
        }
        #[cfg(test)]
        if let Some(hooks) = &self.inner.test_hooks {
            hooks.pending_starts.fetch_sub(1, Ordering::SeqCst);
        }
        #[cfg(not(test))]
        let _ = &self.inner;
    }
}

async fn start_utterance_async(
    inner: &Arc<SessionInner>,
) -> Result<StartedUtterance, StartFailure> {
    #[cfg(test)]
    if let Some(hooks) = &inner.test_hooks {
        hooks.starts_started.fetch_add(1, Ordering::SeqCst);
        let delay = hooks.start_delay;
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        return Ok(StartedUtterance {
            recording: ActiveRecording::Fake(crate::session::TestRecording),
            availability: None,
        });
    }

    let mut availability = None;
    let available = {
        let guard = inner.lock_state();
        guard.as_ref().map(|state| state.available).unwrap_or(false)
    };
    if !available {
        availability = inner.recheck_availability_result().await;
    }
    let (available, availability_error, provider_id, device) = {
        let guard = inner.lock_state();
        match guard.as_ref() {
            Some(state) => (
                state.available,
                state.availability_error.clone(),
                state.descriptor.id.clone(),
                state.settings.microphone.clone(),
            ),
            None => (false, None, String::new(), None),
        }
    };
    if !available {
        let message = availability_error
            .unwrap_or_else(|| String::from("speech-multi selected provider is unavailable"));
        return Err(StartFailure::new(
            message,
            Some("insufficient-vram"),
            availability,
        ));
    }
    let client = inner.client_for(&provider_id);
    let status = match tokio::time::timeout(Duration::from_secs(3), client.status()).await {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => {
            return Err(StartFailure::new(
                error.message,
                error.code.as_deref(),
                availability,
            ));
        }
        Err(_) => {
            return Err(StartFailure::new(
                format!("speech-multi provider {provider_id} status timed out"),
                Some("timeout"),
                availability,
            ));
        }
    };
    let phase = status
        .preparation
        .get("phase")
        .and_then(Value::as_str)
        .map(str::to_string);
    if !matches!(phase.as_deref(), Some("ready" | "standby" | "waking")) {
        return Err(StartFailure::new(
            format!(
                "speech-multi provider {provider_id} is not prepared ({}); prepare it first",
                phase.as_deref().unwrap_or("unknown")
            ),
            Some("not-prepared"),
            availability,
        ));
    }
    let recording = start_recording(RecorderOptions {
        device: device.as_deref(),
        max_seconds: None,
        tool: None,
        environment: &inner.environment,
    })
    .await;
    let recording = match recording {
        Ok(recording) => ActiveRecording::Real(Box::new(recording)),
        Err(message) => {
            return Err(StartFailure::new(message, None, availability));
        }
    };
    Ok(StartedUtterance {
        recording,
        availability,
    })
}

fn handle_start_completed(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    start_id: u64,
    source: TriggerSourceKind,
    result: Result<StartedUtterance, StartFailure>,
) {
    let mut recording = None;
    let mut failure = None;
    let availability = match result {
        Ok(started) => {
            recording = Some(started.recording);
            started.availability
        }
        Err(error) => {
            let availability = error.availability.clone();
            failure = Some(error);
            availability
        }
    };
    apply_availability(inner, availability);

    let mut events = Vec::new();
    let mut should_finish = false;
    let mut install = None;
    {
        let mut guard = inner.lock_state();
        let Some(state) = guard.as_mut() else {
            if let Some(recording) = recording {
                discard_recording(recording);
            }
            return;
        };
        let matches_start = matches!(
            state.capture,
            CaptureState::Starting { start_id: expected } if expected == start_id
        );
        if state.stopped || !matches_start {
            if let Some(recording) = recording {
                discard_recording(recording);
            }
            return;
        }
        let pending_release = state.pending_release;
        state.pending_release = false;
        if let Some(error) = failure {
            let StartFailure {
                message, code, ..
            } = error;
            state.capture = CaptureState::Idle;
            events.push(ImeSessionEvent::error_event(
                message,
                code.as_deref(),
                Some(5_000),
            ));
            sync_visible_state(state, &mut events, true);
        } else if let Some(recording) = recording.take() {
            let recording_id = next_sequence(state);
            let path = recording.path();
            let limit = state
                .settings
                .max_recording_seconds
                .unwrap_or(state.visible.max_recording_seconds as f64);
            let vad_auto_stop = state.settings.vad_auto_stop;
            state.recording = Some(recording);
            state.capture = CaptureState::Recording(RecordingSource::Local(source));
            state.recording_id = Some(recording_id);
            should_finish =
                pending_release && state.settings.trigger_mode == TriggerMode::Hold;
            install = Some((recording_id, path, vad_auto_stop, limit));
            sync_visible_state(state, &mut events, false);
        }
    }
    emit_events(inner, events);
    if let Some((recording_id, path, vad_auto_stop, limit)) = install {
        if vad_auto_stop {
            start_silence_watcher(inner, sender, path, recording_id);
        }
        if limit > 0.0 {
            start_recording_timer(inner, sender, recording_id, limit);
        }
        if should_finish {
            begin_finish(inner, sender);
        }
    }
}

fn apply_availability(inner: &Arc<SessionInner>, update: Option<AvailabilityUpdate>) {
    if let Some(update) = update {
        if let Some(state) = inner.lock_state().as_mut() {
            state.available = update.available;
            state.availability_error = update.error;
        }
    }
}

fn discard_recording(recording: ActiveRecording) {
    tokio::spawn(async move {
        let _ = recording.cancel().await;
    });
}

fn next_sequence(state: &mut SessionState) -> u64 {
    let id = state.next_sequence;
    state.next_sequence = id.wrapping_add(1);
    id
}

fn pump_queue(
    inner: &Arc<SessionInner>,
    state: &mut SessionState,
    sender: &mpsc::UnboundedSender<SessionCommand>,
) {
    if state.in_flight.is_some() {
        return;
    }
    let Some(job) = state.queue.pop_front() else {
        return;
    };
    let seq = job.seq;
    let auto_commit = job.settings_snapshot.auto_commit;
    let cancel = CancellationToken::new();
    state.in_flight = Some(InflightJob {
        seq,
        cancel: cancel.clone(),
        auto_commit,
    });
    #[cfg(test)]
    {
        state.last_inflight_cancel = Some(cancel.clone());
    }
    spawn_transcription_worker(inner, sender, job, cancel);
}

fn drain_staging(
    inner: &Arc<SessionInner>,
    state: &mut SessionState,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    events: &mut Vec<ImeSessionEvent>,
) {
    while let Some(seq) = state.staging.keys().next().copied() {
        let ready = state
            .staging
            .get(&seq)
            .is_some_and(|staged| staged.audio_ready);
        if !ready {
            break;
        }
        let Some(staged) = state.staging.remove(&seq) else {
            break;
        };
        let full = if state.settings.queue_utterances {
            state.in_flight.is_some() && state.queue.len() >= QUEUE_WAITING_LIMIT
        } else {
            state.in_flight.is_some() || !state.queue.is_empty()
        };
        if full {
            events.push(ImeSessionEvent::error_event(
                "转写排队已满",
                Some("ime-queue-full"),
                Some(5_000),
            ));
            continue;
        }
        state.queue.push_back(staged.job);
        pump_queue(inner, state, sender);
    }
}

fn pump_pipeline(
    inner: &Arc<SessionInner>,
    state: &mut SessionState,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    events: &mut Vec<ImeSessionEvent>,
) {
    pump_queue(inner, state, sender);
    drain_staging(inner, state, sender, events);
    pump_queue(inner, state, sender);
}

fn spawn_transcription_worker(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    job: TranscribeJob,
    cancel: CancellationToken,
) {
    let TranscribeJob {
        seq,
        audio,
        source,
        settings_snapshot,
        hotwords,
    } = job;
    let _ = source;
    let transcribe_id = seq;
    #[cfg(test)]
    if let Some(hooks) = &inner.test_hooks {
        hooks.pending_transcriptions.fetch_add(1, Ordering::SeqCst);
    }
    let inner = Arc::clone(inner);
    let sender = sender.clone();
    tokio::spawn(async move {
        #[cfg(test)]
        let guard = TranscriptionGuard::new(Arc::clone(&inner));
        let result = transcribe_audio_async(
            &inner,
            &audio,
            &settings_snapshot,
            hotwords.as_deref(),
            &cancel,
        )
        .await;
        let _ = sender.send(SessionCommand::TranscriptionCompleted {
            transcribe_id,
            result,
        });
        #[cfg(test)]
        drop(guard);
    });
}

#[cfg(test)]
struct TranscriptionGuard {
    inner: Arc<SessionInner>,
}

#[cfg(test)]
impl TranscriptionGuard {
    fn new(inner: Arc<SessionInner>) -> Self {
        Self { inner }
    }
}

#[cfg(test)]
impl Drop for TranscriptionGuard {
    fn drop(&mut self) {
        if let Some(hooks) = &self.inner.test_hooks {
            hooks
                .pending_transcriptions
                .fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn handle_recording_stopped(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    seq: u64,
    result: Result<Vec<u8>, String>,
) {
    let mut events = Vec::new();
    let mut preserve_error = false;
    {
        let mut guard = inner.lock_state();
        let Some(state) = guard.as_mut() else {
            return;
        };
        if state.stopped || !state.staging.contains_key(&seq) {
            return;
        }
        match result {
            Ok(audio) => {
                if let Some(staged) = state.staging.get_mut(&seq) {
                    staged.job.audio = audio;
                    staged.audio_ready = true;
                }
            }
            Err(message) => {
                state.staging.remove(&seq);
                events.push(ImeSessionEvent::error_event(message, None, Some(5_000)));
                preserve_error = true;
            }
        }
        drain_staging(inner, state, sender, &mut events);
        sync_visible_state(state, &mut events, preserve_error);
    }
    emit_events(inner, events);
}

async fn transcribe_audio_async(
    inner: &Arc<SessionInner>,
    audio: &[u8],
    settings: &ImeSettings,
    hotwords: Option<&[String]>,
    cancel: &CancellationToken,
) -> TranscriptionResult {
    #[cfg(test)]
    if let Some(hooks) = &inner.test_hooks {
        hooks.transcribe_started.fetch_add(1, Ordering::SeqCst);
        let step = hooks
            .transcribe_plan
            .lock()
            .ok()
            .and_then(|mut plan| plan.pop_front());
        let active = hooks.active_transcribes.fetch_add(1, Ordering::SeqCst) + 1;
        hooks
            .max_concurrent_transcribes
            .fetch_max(active, Ordering::SeqCst);
        struct ActiveTranscribeGuard<'a>(&'a std::sync::atomic::AtomicUsize);
        impl Drop for ActiveTranscribeGuard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let _active_guard = ActiveTranscribeGuard(&hooks.active_transcribes);
        if let Some((delay, text)) = step {
            if !delay.is_zero() {
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    () = cancel.cancelled() => return TranscriptionResult::Cancelled,
                }
            }
            if cancel.is_cancelled() {
                return TranscriptionResult::Cancelled;
            }
            return TranscriptionResult::Text(text);
        }
        return match hooks.transcribe_mode {
            crate::session::TestTranscribeMode::Immediate => {
                TranscriptionResult::Text(String::from("测试文本"))
            }
            crate::session::TestTranscribeMode::Hang => {
                cancel.cancelled().await;
                TranscriptionResult::Cancelled
            }
        };
    }

    let provider_id = {
        let guard = inner.lock_state();
        guard
            .as_ref()
            .map(|state| state.descriptor.id.clone())
            .unwrap_or_default()
    };
    let client = inner.client_for(&provider_id);
    let result = client
        .transcribe_cancellable(audio, &settings.language, hotwords, cancel)
        .await;
    match result {
        Ok(result) => TranscriptionResult::Text(result.text),
        Err(error) => {
            if error.code.as_deref() == Some("cancelled") {
                TranscriptionResult::Cancelled
            } else {
                TranscriptionResult::EngineFailed {
                    message: error.message,
                    code: error.code,
                }
            }
        }
    }
}

fn handle_transcription_completed(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    transcribe_id: u64,
    result: TranscriptionResult,
) {
    let mut events = Vec::new();
    let mut preserve_error = false;
    let mut new_preview: Option<String> = None;
    {
        let mut guard = inner.lock_state();
        let Some(state) = guard.as_mut() else {
            return;
        };
        if state.in_flight.as_ref().map(|job| job.seq) != Some(transcribe_id) {
            return;
        }
        let Some(in_flight) = state.in_flight.take() else {
            return;
        };
        if state.stopped {
            return;
        }
        match result {
            TranscriptionResult::Cancelled => {}
            TranscriptionResult::EngineFailed { message, code } => {
                flush_preview(state, &mut events);
                events.push(ImeSessionEvent::error_event(
                    message,
                    code.as_deref(),
                    Some(5_000),
                ));
                preserve_error = true;
            }
            TranscriptionResult::Text(text) => {
                match classify_transcript(&text, in_flight.auto_commit) {
                    TranscriptOutcome::Empty => {
                        flush_preview(state, &mut events);
                        events.push(ImeSessionEvent::error_event(
                            "未识别到有效语音",
                            Some("empty-transcript"),
                            Some(5_000),
                        ));
                        preserve_error = true;
                    }
                    TranscriptOutcome::Commit(text) => {
                        flush_preview(state, &mut events);
                        events.push(ImeSessionEvent::Commit { text });
                    }
                    TranscriptOutcome::Preview(text) => {
                        flush_preview(state, &mut events);
                        new_preview = Some(text);
                    }
                }
            }
        }
        if let Some(text) = new_preview.clone() {
            state.preview = Some(text);
        }
        pump_pipeline(inner, state, sender, &mut events);
        if let Some(text) = new_preview {
            if state.visible_state() == SessionStateKind::Preview {
                push_preview_events(state, &mut events, &text);
            }
        }
        sync_visible_state(state, &mut events, preserve_error);
    }
    emit_events(inner, events);
}

fn start_silence_watcher(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    path: PathBuf,
    recording_id: u64,
) {
    let sender = sender.clone();
    let handle = tokio::spawn(async move {
        let mut detector = SilenceAutoStop::new(AutoStopOptions::default());
        let mut offset: u64 = 44;
        loop {
            tokio::time::sleep(Duration::from_millis(200)).await;
            match read_tail(&path, offset).await {
                Ok(Some((bytes, next_offset))) => {
                    offset = next_offset;
                    if detector.push(&bytes) {
                        let _ =
                            sender.send(SessionCommand::AutoStop { recording_id });
                        break;
                    }
                }
                Ok(None) => {}
                Err(_) => {}
            }
        }
    });
    if let Some(state) = inner.lock_state().as_mut() {
        if state.recording_id == Some(recording_id) {
            state.auto_stop_timer = Some(handle.abort_handle());
        } else {
            handle.abort();
        }
    }
}

fn start_recording_timer(
    inner: &Arc<SessionInner>,
    sender: &mpsc::UnboundedSender<SessionCommand>,
    recording_id: u64,
    limit: f64,
) {
    let sender = sender.clone();
    let handle = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs_f64(limit)).await;
        let _ = sender.send(SessionCommand::AutoStop { recording_id });
    });
    if let Some(state) = inner.lock_state().as_mut() {
        if state.recording_id == Some(recording_id) {
            state.recording_timer = Some(handle.abort_handle());
        } else {
            handle.abort();
        }
    }
}

async fn read_tail(path: &Path, offset: u64) -> std::io::Result<Option<(Vec<u8>, u64)>> {
    use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
    let metadata = tokio::fs::metadata(path).await?;
    let size = metadata.len();
    if size <= offset {
        return Ok(None);
    }
    let length = std::cmp::min(4_096, usize::try_from(size - offset).unwrap_or(4_096));
    let mut file = tokio::fs::File::open(path).await?;
    file.seek(std::io::SeekFrom::Start(offset)).await?;
    let mut buffer = vec![0u8; length];
    let count = file.read(&mut buffer).await?;
    buffer.truncate(count);
    Ok(Some((buffer, offset + count as u64)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{
        ImeSession, SessionTestHooks, SessionTestSnapshot, TestTranscribeMode,
    };
    use crate::settings::ImeSettings;

    fn test_settings(mode: TriggerMode) -> ImeSettings {
        ImeSettings {
            trigger_mode: mode,
            max_recording_seconds: Some(0.0),
            ..ImeSettings::default()
        }
    }

    fn trigger(action: TriggerAction) -> TriggerEvent {
        TriggerEvent {
            source: String::from("keyboard"),
            action,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn press_release_burst_keeps_hold_state_machine_consistent() {
        let hooks = Arc::new(SessionTestHooks::new(
            Duration::ZERO,
            TestTranscribeMode::Immediate,
        ));
        let session = ImeSession::new_for_test(test_settings(TriggerMode::Hold), Arc::clone(&hooks));
        for _ in 0..1000 {
            session.queue_trigger(trigger(TriggerAction::Press));
            session.queue_trigger(trigger(TriggerAction::Release));
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let pending_before = hooks.pending_starts.load(Ordering::SeqCst)
                + hooks.pending_transcriptions.load(Ordering::SeqCst);
            let snapshot = session.test_snapshot().await;
            let pending_after = hooks.pending_starts.load(Ordering::SeqCst)
                + hooks.pending_transcriptions.load(Ordering::SeqCst);
            if pending_before == 0
                && pending_after == 0
                && snapshot.state == "idle"
                && !snapshot.starting_utterance
                && !snapshot.pending_release
                && !snapshot.has_recording
                && !snapshot.has_transcribe_cancel
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "burst did not settle: {snapshot:?}, pending_before={pending_before}, pending_after={pending_after}"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let snapshot = session.test_snapshot().await;
        assert_eq!(snapshot.state, "idle");
        assert!(!snapshot.starting_utterance);
        assert!(!snapshot.pending_release);
        assert!(!snapshot.has_recording);
        assert!(!snapshot.has_transcribe_cancel);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn release_during_start_is_applied_after_start() {
        let hooks = Arc::new(SessionTestHooks::new(
            Duration::from_millis(50),
            TestTranscribeMode::Immediate,
        ));
        let session = ImeSession::new_for_test(test_settings(TriggerMode::Hold), Arc::clone(&hooks));
        session.queue_trigger(trigger(TriggerAction::Press));
        let start_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while hooks.starts_started.load(Ordering::SeqCst) == 0 {
            assert!(
                tokio::time::Instant::now() < start_deadline,
                "start continuation did not begin"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        session.queue_trigger(trigger(TriggerAction::Release));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let snapshot = loop {
            let pending_before = hooks.pending_starts.load(Ordering::SeqCst)
                + hooks.pending_transcriptions.load(Ordering::SeqCst);
            let snapshot = session.test_snapshot().await;
            let pending_after = hooks.pending_starts.load(Ordering::SeqCst)
                + hooks.pending_transcriptions.load(Ordering::SeqCst);
            if pending_before == 0
                && pending_after == 0
                && snapshot.state == "idle"
                && !snapshot.has_recording
                && !snapshot.starting_utterance
            {
                break snapshot;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "release-during-start did not settle: {snapshot:?}, pending_before={pending_before}, pending_after={pending_after}"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        };
        assert_eq!(snapshot.state, "idle");
        assert!(!snapshot.has_recording);
        assert!(!snapshot.starting_utterance);
        assert_eq!(hooks.transcribe_started.load(Ordering::SeqCst), 1);
        let events = hooks.events();
        assert!(events.iter().any(|event| matches!(
            event,
            ImeSessionEvent::State { state, .. } if state == "recording"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            ImeSessionEvent::State { state, .. } if state == "transcribing"
        )));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancel_is_not_blocked_by_inflight_transcription() {
        let hooks = Arc::new(SessionTestHooks::new(
            Duration::ZERO,
            TestTranscribeMode::Hang,
        ));
        let session = ImeSession::new_for_test(test_settings(TriggerMode::Hold), Arc::clone(&hooks));
        session.queue_trigger(trigger(TriggerAction::Press));
        session.queue_trigger(trigger(TriggerAction::Release));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let snapshot = session.test_snapshot().await;
            if hooks.transcribe_started.load(Ordering::SeqCst) == 1
                && snapshot.state == "transcribing"
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "transcription did not start: {snapshot:?}"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let cancel_started = Instant::now();
        session.queue_trigger(trigger(TriggerAction::Cancel));
        let snapshot = session.test_snapshot().await;
        let elapsed = cancel_started.elapsed();
        assert!(
            elapsed < Duration::from_millis(200),
            "cancel took {elapsed:?}"
        );
        assert_eq!(snapshot.state, "idle");
        assert!(!snapshot.has_transcribe_cancel);
        assert!(!snapshot.has_recording);
        let events = hooks.events();
        assert!(events.iter().any(|event| matches!(
            event,
            ImeSessionEvent::State { state, .. } if state == "idle"
        )));
    }

    use ime_remote::controller::RemoteVoiceSink;

    async fn wait_until<F>(timeout: Duration, mut condition: F)
    where
        F: FnMut() -> bool,
    {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if condition() {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "condition not met before timeout"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    async fn wait_snapshot<F>(
        session: &Arc<ImeSession>,
        timeout: Duration,
        mut condition: F,
    ) -> SessionTestSnapshot
    where
        F: FnMut(&SessionTestSnapshot) -> bool,
    {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let snapshot = session.test_snapshot().await;
            if condition(&snapshot) {
                return snapshot;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "snapshot condition not met before timeout: {snapshot:?}"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    async fn press_once(session: &Arc<ImeSession>) {
        session.queue_trigger(trigger(TriggerAction::Press));
        wait_snapshot(session, Duration::from_secs(2), |snapshot| {
            snapshot.has_recording
        })
        .await;
    }

    async fn finish_utterance(session: &Arc<ImeSession>) {
        session.queue_trigger(trigger(TriggerAction::Release));
        wait_snapshot(session, Duration::from_secs(2), |snapshot| {
            !snapshot.has_recording && !snapshot.starting_utterance
        })
        .await;
    }

    async fn trigger_utterance(session: &Arc<ImeSession>) {
        press_once(session).await;
        finish_utterance(session).await;
    }

    async fn wait_workers_idle(hooks: &Arc<SessionTestHooks>) {
        wait_until(Duration::from_secs(2), || {
            hooks.pending_starts.load(Ordering::SeqCst) == 0
                && hooks.pending_transcriptions.load(Ordering::SeqCst) == 0
        })
        .await;
    }

    fn commit_texts(hooks: &SessionTestHooks) -> Vec<String> {
        hooks
            .events()
            .into_iter()
            .filter_map(|event| match event {
                ImeSessionEvent::Commit { text } => Some(text),
                _ => None,
            })
            .collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn second_utterance_records_while_first_transcribes() {
        let hooks = Arc::new(SessionTestHooks::new(
            Duration::ZERO,
            TestTranscribeMode::Immediate,
        ));
        hooks.set_transcribe_plan(vec![(Duration::from_secs(2), String::from("第一句"))]);
        let session = ImeSession::new_for_test(test_settings(TriggerMode::Hold), Arc::clone(&hooks));
        trigger_utterance(&session).await;
        wait_snapshot(&session, Duration::from_secs(2), |snapshot| {
            snapshot.has_transcribe_cancel && snapshot.state == "transcribing"
        })
        .await;
        wait_until(Duration::from_secs(2), || {
            hooks.transcribe_started.load(Ordering::SeqCst) == 1
        })
        .await;
        press_once(&session).await;
        let snapshot = session.test_snapshot().await;
        assert_eq!(snapshot.state, "recording");
        assert!(snapshot.has_recording);
        session.cancel().await;
        wait_snapshot(&session, Duration::from_secs(2), |snapshot| {
            snapshot.state == "idle" && !snapshot.has_transcribe_cancel
        })
        .await;
        wait_workers_idle(&hooks).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn queued_results_commit_in_order() {
        let hooks = Arc::new(SessionTestHooks::new(
            Duration::ZERO,
            TestTranscribeMode::Immediate,
        ));
        hooks.set_transcribe_plan(vec![
            (Duration::from_millis(80), String::from("第一句")),
            (Duration::from_millis(10), String::from("第二句")),
            (Duration::from_millis(10), String::from("第三句")),
        ]);
        let session = ImeSession::new_for_test(test_settings(TriggerMode::Hold), Arc::clone(&hooks));
        for _ in 0..3 {
            trigger_utterance(&session).await;
        }
        wait_snapshot(&session, Duration::from_secs(5), |snapshot| {
            snapshot.state == "idle"
                && snapshot.queue_len == 0
                && snapshot.staging_len == 0
                && !snapshot.has_transcribe_cancel
        })
        .await;
        assert_eq!(
            commit_texts(&hooks),
            vec!["第一句", "第二句", "第三句"]
        );
        wait_workers_idle(&hooks).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn queue_overflow_reports_error_without_backend_request() {
        let hooks = Arc::new(SessionTestHooks::new(
            Duration::ZERO,
            TestTranscribeMode::Immediate,
        ));
        hooks.set_transcribe_plan(vec![
            (Duration::from_millis(600), String::from("第一句")),
            (Duration::from_millis(10), String::from("第二句")),
            (Duration::from_millis(10), String::from("第三句")),
        ]);
        let session = ImeSession::new_for_test(test_settings(TriggerMode::Hold), Arc::clone(&hooks));
        for _ in 0..3 {
            trigger_utterance(&session).await;
        }
        wait_snapshot(&session, Duration::from_secs(2), |snapshot| {
            snapshot.has_transcribe_cancel
                && snapshot.queue_len == 2
                && snapshot.staging_len == 0
        })
        .await;
        trigger_utterance(&session).await;
        wait_until(Duration::from_secs(2), || {
            hooks.events().iter().any(|event| matches!(
                event,
                ImeSessionEvent::Error { code: Some(code), message, .. }
                    if code == "ime-queue-full" && message == "转写排队已满"
            ))
        })
        .await;
        wait_snapshot(&session, Duration::from_secs(5), |snapshot| {
            snapshot.state == "idle"
                && snapshot.queue_len == 0
                && snapshot.staging_len == 0
                && !snapshot.has_transcribe_cancel
        })
        .await;
        assert_eq!(hooks.transcribe_started.load(Ordering::SeqCst), 3);
        assert_eq!(commit_texts(&hooks), vec!["第一句", "第二句", "第三句"]);
        wait_workers_idle(&hooks).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn backend_sees_at_most_one_ime_transcribe() {
        let hooks = Arc::new(SessionTestHooks::new(
            Duration::ZERO,
            TestTranscribeMode::Immediate,
        ));
        hooks.set_transcribe_plan(
            (1..=5)
                .map(|index| (Duration::from_millis(60), format!("第{index}句")))
                .collect(),
        );
        let session = ImeSession::new_for_test(test_settings(TriggerMode::Hold), Arc::clone(&hooks));
        for _ in 0..5 {
            wait_snapshot(&session, Duration::from_secs(2), |snapshot| {
                usize::from(snapshot.has_transcribe_cancel) + snapshot.queue_len < 3
                    && snapshot.staging_len == 0
            })
            .await;
            trigger_utterance(&session).await;
        }
        wait_snapshot(&session, Duration::from_secs(5), |snapshot| {
            snapshot.state == "idle"
                && snapshot.queue_len == 0
                && snapshot.staging_len == 0
                && !snapshot.has_transcribe_cancel
        })
        .await;
        assert_eq!(hooks.transcribe_started.load(Ordering::SeqCst), 5);
        assert_eq!(hooks.max_concurrent_transcribes(), 1);
        assert_eq!(
            commit_texts(&hooks),
            vec!["第1句", "第2句", "第3句", "第4句", "第5句"]
        );
        wait_workers_idle(&hooks).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn press_during_preview_commits_preview_first() {
        let hooks = Arc::new(SessionTestHooks::new(
            Duration::ZERO,
            TestTranscribeMode::Immediate,
        ));
        hooks.set_transcribe_plan(vec![(Duration::ZERO, String::from("预览文本"))]);
        let mut settings = test_settings(TriggerMode::Hold);
        settings.auto_commit = false;
        let session = ImeSession::new_for_test(settings, Arc::clone(&hooks));
        trigger_utterance(&session).await;
        wait_snapshot(&session, Duration::from_secs(2), |snapshot| {
            snapshot.state == "preview" && snapshot.preview.as_deref() == Some("预览文本")
        })
        .await;
        press_once(&session).await;
        let events = hooks.events();
        let commit_index = events.iter().position(|event| matches!(
            event,
            ImeSessionEvent::Commit { text } if text == "预览文本"
        ));
        assert!(commit_index.is_some(), "preview commit was not emitted");
        let recording_index = events
            .iter()
            .enumerate()
            .skip(commit_index.expect("commit index") + 1)
            .find(|(_, event)| {
                matches!(event, ImeSessionEvent::State { state, .. } if state == "recording")
            })
            .map(|(index, _)| index);
        assert!(recording_index.is_some(), "recording state was not emitted");
        assert!(
            commit_index.expect("commit index") < recording_index.expect("recording index"),
            "preview commit must come before the new recording"
        );
        assert!(session.test_snapshot().await.has_recording);
        session.cancel().await;
        wait_snapshot(&session, Duration::from_secs(2), |snapshot| {
            snapshot.state == "idle" && !snapshot.has_recording
        })
        .await;
        wait_workers_idle(&hooks).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancel_clears_queue_and_aborts_inflight() {
        let hooks = Arc::new(SessionTestHooks::new(
            Duration::ZERO,
            TestTranscribeMode::Hang,
        ));
        let session = ImeSession::new_for_test(test_settings(TriggerMode::Hold), Arc::clone(&hooks));
        for _ in 0..3 {
            trigger_utterance(&session).await;
        }
        wait_snapshot(&session, Duration::from_secs(2), |snapshot| {
            snapshot.has_transcribe_cancel
                && snapshot.queue_len == 2
                && snapshot.staging_len == 0
        })
        .await;
        session.cancel().await;
        wait_snapshot(&session, Duration::from_secs(2), |snapshot| {
            snapshot.state == "idle"
                && !snapshot.has_transcribe_cancel
                && snapshot.queue_len == 0
                && snapshot.staging_len == 0
                && snapshot.preview.is_none()
                && snapshot.inflight_cancelled
        })
        .await;
        wait_workers_idle(&hooks).await;
        assert!(commit_texts(&hooks).is_empty());
        for _ in 0..20 {
            assert!(commit_texts(&hooks).is_empty());
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn queue_disabled_restores_busy_reject() {
        let hooks = Arc::new(SessionTestHooks::new(
            Duration::ZERO,
            TestTranscribeMode::Hang,
        ));
        let mut settings = test_settings(TriggerMode::Hold);
        settings.queue_utterances = false;
        let session = ImeSession::new_for_test(settings, Arc::clone(&hooks));
        trigger_utterance(&session).await;
        wait_snapshot(&session, Duration::from_secs(2), |snapshot| {
            snapshot.has_transcribe_cancel && snapshot.state == "transcribing"
        })
        .await;
        session.queue_trigger(trigger(TriggerAction::Press));
        wait_until(Duration::from_secs(2), || {
            hooks.events().iter().any(|event| matches!(
                event,
                ImeSessionEvent::Error { code: Some(code), .. } if code == "ime-busy"
            ))
        })
        .await;
        let snapshot = session.test_snapshot().await;
        assert!(!snapshot.has_recording);
        assert!(!snapshot.starting_utterance);
        let remote_session = Arc::clone(&session);
        let accepted = tokio::task::spawn_blocking(move || remote_session.start_remote_utterance(99))
            .await
            .expect("remote start task");
        assert!(!accepted, "remote start must be rejected while busy");
        session.cancel().await;
        wait_snapshot(&session, Duration::from_secs(2), |snapshot| {
            snapshot.state == "idle" && !snapshot.has_transcribe_cancel
        })
        .await;
        wait_workers_idle(&hooks).await;
    }

    struct TestRemoteVoiceSink {
        session: Arc<ImeSession>,
    }

    impl RemoteVoiceSink for TestRemoteVoiceSink {
        fn start(&self, id: u64) -> bool {
            self.session.start_remote_utterance(id)
        }
        fn finish(&self, id: u64, wav: Vec<u8>) -> bool {
            self.session.enqueue_remote_utterance(id, wav)
        }
        fn cancel(&self, id: u64) {
            self.session.cancel_remote_utterance(id);
        }
        fn cancel_active(&self) {
            self.session.cancel_remote_capture();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn remote_finish_is_enqueued_synchronously() {
        let hooks = Arc::new(SessionTestHooks::new(
            Duration::ZERO,
            TestTranscribeMode::Immediate,
        ));
        hooks.set_transcribe_plan(vec![(Duration::from_millis(200), String::from("遥控器"))]);
        let session = ImeSession::new_for_test(test_settings(TriggerMode::Hold), Arc::clone(&hooks));
        let sink = TestRemoteVoiceSink {
            session: Arc::clone(&session),
        };
        assert!(sink.start(1), "first remote utterance must start");
        assert!(
            sink.finish(1, vec![7_u8; 64]),
            "remote finish must be accepted synchronously"
        );
        assert!(
            sink.start(2),
            "second remote utterance must start immediately after finish"
        );
        let snapshot = session.test_snapshot().await;
        assert_eq!(snapshot.state, "recording");
        assert!(snapshot.has_recording);
        session.cancel().await;
        wait_snapshot(&session, Duration::from_secs(2), |snapshot| {
            snapshot.state == "idle" && !snapshot.has_recording
        })
        .await;
        wait_workers_idle(&hooks).await;
    }

}
