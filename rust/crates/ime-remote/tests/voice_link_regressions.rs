use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;

use ime_remote::actions::linux::{PersistentInjector, UinputBackend, UinputDevice};
use ime_remote::atvv::{get_capabilities_frame, ControlEvent};
use ime_remote::link::end_signal::EndSignal;
use ime_remote::platform::darwin::voice::link_event_from_event;
use ime_remote::platform::linux::bluez::{
    dispatch_properties_changed, CharacteristicChannel, DispatchedFrame,
};
use ime_remote::platform::{LinkEvent, VoiceHandlers, VoiceTransport};
use ime_remote::voice_episodes::{
    EpisodeSink, FinishedEpisode, VoiceClock, VoiceEpisodes,
};
use ime_remote::voice_firmware::profile_for_firmware;
use ime_remote::voice_session::{MicMode, SessionHooks, TransportOpener, VoiceSession};

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

async fn wait_for<T, F>(mut check: F, label: &str) -> T
where
    F: FnMut() -> Option<T>,
{
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(value) = check() {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timeout waiting for {label}"))
}

struct MockTransport {
    handlers: VoiceHandlers,
    written: Mutex<Vec<Vec<u8>>>,
    closed: AtomicBool,
    signal: EndSignal,
}

impl MockTransport {
    fn new(handlers: VoiceHandlers) -> Self {
        Self {
            handlers,
            written: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
            signal: EndSignal::new(),
        }
    }

    fn emit(&self, data: &[u8]) {
        self.handlers.emit(data, None);
    }

    fn emit_link_event(&self, event: LinkEvent) {
        self.handlers.emit_link_event(event);
    }

    fn written(&self) -> Vec<Vec<u8>> {
        lock(&self.written).clone()
    }

    fn written_count(&self) -> usize {
        lock(&self.written).len()
    }
}

#[async_trait]
impl VoiceTransport for MockTransport {
    fn write(&self, data: &[u8]) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        lock(&self.written).push(data.to_vec());
        true
    }

    async fn ended(&self) {
        self.signal.wait().await;
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.signal.end();
    }
}

struct MockOpener {
    created: Mutex<Vec<Arc<MockTransport>>>,
}

impl MockOpener {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            created: Mutex::new(Vec::new()),
        })
    }

    fn latest(&self) -> Option<Arc<MockTransport>> {
        lock(&self.created).last().cloned()
    }
}

#[async_trait]
impl TransportOpener for MockOpener {
    async fn open(&self, handlers: VoiceHandlers) -> Result<Arc<dyn VoiceTransport>, String> {
        let transport = Arc::new(MockTransport::new(handlers));
        lock(&self.created).push(transport.clone());
        Ok(transport)
    }
}

fn start_session(opener: Arc<MockOpener>, hooks: SessionHooks) -> VoiceSession {
    VoiceSession::new(
        opener,
        hooks,
        profile_for_firmware(Some("26.5")),
        MicMode::Remote,
        0,
        None,
    )
}

fn reply_capabilities() -> Vec<u8> {
    vec![0x0b, 0x01, 0x00, 0x03, 0x03, 0x00, 0x78]
}

#[tokio::test]
async fn audio_start_without_capabilities_requests_them_again() {
    let opener = MockOpener::new();
    let statuses = Arc::new(Mutex::new(Vec::<String>::new()));
    let hooks = {
        let statuses = statuses.clone();
        SessionHooks::default().with_status(move |message| lock(&statuses).push(message))
    };
    let session = start_session(opener.clone(), hooks);
    session.start();
    let transport = wait_for(|| opener.latest(), "voice transport").await;
    wait_for(
        || (transport.written_count() >= 1).then_some(()),
        "initial capabilities",
    )
    .await;
    assert_eq!(transport.written()[0], get_capabilities_frame());

    transport.emit(&[0x04, 0x01, 0x02, 0x07]);
    wait_for(
        || (transport.written_count() >= 2).then_some(()),
        "capability re-request",
    )
    .await;
    assert_eq!(transport.written()[1], get_capabilities_frame());
    assert!(
        !lock(&statuses).is_empty(),
        "re-request must report a readable status hint"
    );
    transport.emit(&reply_capabilities());
    wait_for(
        || session.ready().then_some(()),
        "capabilities adopted",
    )
    .await;
    transport.emit(&[0x04, 0x01, 0x02, 0x08]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        transport.written_count(),
        2,
        "negotiated session must not re-request capabilities"
    );
    session.stop().await;
}

#[tokio::test]
async fn capability_rerequest_is_throttled() {
    let opener = MockOpener::new();
    let session = start_session(opener.clone(), SessionHooks::default());
    session.start();
    let transport = wait_for(|| opener.latest(), "voice transport").await;
    wait_for(
        || (transport.written_count() >= 1).then_some(()),
        "initial capabilities",
    )
    .await;
    transport.emit(&[0x04, 0x01, 0x02, 0x01]);
    transport.emit(&[0x04, 0x01, 0x02, 0x02]);
    transport.emit(&[0x04, 0x01, 0x02, 0x03]);
    wait_for(
        || (transport.written_count() >= 2).then_some(()),
        "first re-request",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        transport.written_count(),
        2,
        "three presses inside 500ms may only re-request once"
    );
    tokio::time::sleep(Duration::from_millis(520)).await;
    transport.emit(&[0x04, 0x01, 0x02, 0x04]);
    wait_for(
        || (transport.written_count() >= 3).then_some(()),
        "re-request after throttle window",
    )
    .await;
    assert_eq!(transport.written_count(), 3);
    session.stop().await;
}

#[derive(Default)]
struct RecordingSink {
    starts: Vec<u64>,
    captures: Vec<FinishedEpisode>,
    empties: Vec<u64>,
}

impl EpisodeSink for RecordingSink {
    fn on_start(&mut self, id: u64) {
        self.starts.push(id);
    }

    fn on_capture(&mut self, episode: FinishedEpisode) {
        self.captures.push(episode);
    }

    fn on_empty(&mut self, id: u64) {
        self.empties.push(id);
    }
}

fn fake_clock(start: Instant) -> (Arc<Mutex<Instant>>, VoiceClock) {
    let now = Arc::new(Mutex::new(start));
    let reader = now.clone();
    let clock: VoiceClock = Arc::new(move || *lock(&reader));
    (now, clock)
}

#[test]
fn tail_audio_after_stop_does_not_open_orphan_episode() {
    let (now, clock) = fake_clock(Instant::now());
    let mut episodes = VoiceEpisodes::with_clock(RecordingSink::default(), clock);
    episodes.set_capabilities(Some(4), 16_000);
    episodes.set_stop_delay_ms(1_000);
    episodes.accept(ControlEvent::AudioStart {
        session_id: Some(7),
    });
    episodes.accept(ControlEvent::AudioStop {
        session_id: Some(7),
    });
    assert!(!episodes.is_open());
    *lock(&now) += Duration::from_millis(50);
    episodes.audio(&[0x11, 0x22, 0x33, 0x44]);
    let sink = episodes.sink();
    assert_eq!(sink.starts, vec![1]);
    assert_eq!(sink.empties, vec![1]);
    assert!(sink.captures.is_empty());
    assert!(!episodes.is_open());
}

#[test]
fn audio_without_start_outside_grace_still_opens_episode() {
    let (now, clock) = fake_clock(Instant::now());
    let mut episodes = VoiceEpisodes::with_clock(RecordingSink::default(), clock);
    episodes.set_capabilities(Some(4), 16_000);
    episodes.set_stop_delay_ms(1_000);
    episodes.accept(ControlEvent::AudioStart {
        session_id: Some(7),
    });
    episodes.accept(ControlEvent::AudioStop {
        session_id: Some(7),
    });
    assert!(!episodes.is_open());
    *lock(&now) += Duration::from_millis(500);
    episodes.audio(&[0x11, 0x22, 0x33, 0x44]);
    assert_eq!(
        episodes.sink().starts,
        vec![1],
        "grace must cover stop_delay_ms + 100ms"
    );
    assert!(!episodes.is_open());
    *lock(&now) += Duration::from_millis(700);
    episodes.audio(&[0x11, 0x22, 0x33, 0x44]);
    let sink = episodes.sink();
    assert_eq!(sink.starts, vec![1, 2]);
    assert!(episodes.is_open());
}

#[tokio::test]
async fn darwin_ready_after_ended_renegotiates_capabilities() {
    assert_eq!(link_event_from_event("ended"), Some(LinkEvent::Ended));
    assert_eq!(link_event_from_event("ready"), Some(LinkEvent::Ready));
    let opener = MockOpener::new();
    let links = Arc::new(Mutex::new(Vec::<bool>::new()));
    let hooks = {
        let links = links.clone();
        SessionHooks::new(
            |_| {},
            |_| {},
            |_| {},
            move |connected| lock(&links).push(connected),
        )
    };
    let session = start_session(opener.clone(), hooks);
    session.start();
    let transport = wait_for(|| opener.latest(), "voice transport").await;
    wait_for(
        || (transport.written_count() >= 1).then_some(()),
        "initial capabilities",
    )
    .await;
    wait_for(
        || (lock(&links).len() == 1).then_some(()),
        "initial link true",
    )
    .await;
    transport.emit(&reply_capabilities());
    wait_for(|| session.ready().then_some(()), "initial ready").await;
    assert_eq!(lock(&links).as_slice(), &[true]);

    transport.emit_link_event(LinkEvent::Ended);
    wait_for(
        || (!session.ready() && lock(&links).contains(&false)).then_some(()),
        "link ended",
    )
    .await;

    transport.emit_link_event(LinkEvent::Ready);
    wait_for(
        || (transport.written_count() >= 2).then_some(()),
        "renewed capabilities",
    )
    .await;
    assert_eq!(transport.written()[1], get_capabilities_frame());
    assert_eq!(lock(&links).as_slice(), &[true, false, true]);
    assert!(
        !session.ready(),
        "frame size must be cleared until new capabilities arrive"
    );
    transport.emit(&reply_capabilities());
    wait_for(
        || session.ready().then_some(()),
        "renegotiated capabilities",
    )
    .await;
    session.stop().await;
}

#[test]
fn bluez_dispatch_preserves_arrival_order() {
    let audio_path = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0010/char0020";
    let control_path = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0010/char0021";
    let arrivals: Vec<(&str, &[u8])> = vec![
        (audio_path, &[0x11, 0x22]),
        (control_path, &[0x04, 0x01, 0x02, 0x01]),
        (audio_path, &[0x33, 0x44]),
        (control_path, &[0x00, 0x01]),
        (audio_path, &[0x55, 0x66]),
    ];
    let dispatched: Vec<DispatchedFrame> = arrivals
        .iter()
        .copied()
        .filter_map(|(path, bytes)| {
            dispatch_properties_changed(
                audio_path,
                control_path,
                "org.bluez.GattCharacteristic1",
                path,
                Some(bytes),
            )
        })
        .collect();
    let order: Vec<(CharacteristicChannel, Vec<u8>)> = dispatched
        .iter()
        .map(|frame| (frame.channel, frame.bytes.clone()))
        .collect();
    assert_eq!(
        order,
        vec![
            (CharacteristicChannel::Audio, vec![0x11, 0x22]),
            (
                CharacteristicChannel::Control,
                vec![0x04, 0x01, 0x02, 0x01]
            ),
            (CharacteristicChannel::Audio, vec![0x33, 0x44]),
            (CharacteristicChannel::Control, vec![0x00, 0x01]),
            (CharacteristicChannel::Audio, vec![0x55, 0x66]),
        ]
    );
    assert!(dispatch_properties_changed(
        audio_path,
        control_path,
        "org.bluez.GattCharacteristic1",
        "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0010/char9999",
        Some(&[0x01]),
    )
    .is_none());
    assert!(dispatch_properties_changed(
        audio_path,
        control_path,
        "org.freedesktop.DBus.Properties",
        audio_path,
        Some(&[0x01]),
    )
    .is_none());
    assert!(dispatch_properties_changed(
        audio_path,
        control_path,
        "org.bluez.GattCharacteristic1",
        audio_path,
        Some(&[]),
    )
    .is_none());
}

#[derive(Default)]
struct FakeUinputState {
    creates: usize,
    destroys: usize,
    writes: usize,
    fail_next: bool,
}

struct FakeBackend {
    state: Arc<Mutex<FakeUinputState>>,
}

impl UinputBackend for FakeBackend {
    fn open_device(&self, _path: &str) -> Result<Box<dyn UinputDevice>, String> {
        lock(&self.state).creates += 1;
        Ok(Box::new(FakeDevice {
            state: self.state.clone(),
        }))
    }
}

struct FakeDevice {
    state: Arc<Mutex<FakeUinputState>>,
}

impl UinputDevice for FakeDevice {
    fn inject_codes(&mut self, _codes: &[u16], _hold_ms: u64) -> Result<(), String> {
        let mut state = lock(&self.state);
        state.writes += 1;
        if state.fail_next {
            state.fail_next = false;
            return Err("simulated uinput write failure".to_string());
        }
        Ok(())
    }
}

impl Drop for FakeDevice {
    fn drop(&mut self) {
        lock(&self.state).destroys += 1;
    }
}

#[tokio::test]
async fn uinput_device_is_reused_across_injections() {
    let state = Arc::new(Mutex::new(FakeUinputState::default()));
    let injector = PersistentInjector::new(
        FakeBackend {
            state: state.clone(),
        },
        "/dev/fake-uinput",
    )
    .expect("start injector");
    assert_eq!(lock(&state).creates, 0, "device creation must be lazy");
    for _ in 0..5 {
        injector.inject(&[30, 31], 25).await.expect("inject");
    }
    assert_eq!(lock(&state).creates, 1);
    assert_eq!(lock(&state).writes, 5);
    assert_eq!(lock(&state).destroys, 0);

    lock(&state).fail_next = true;
    injector
        .inject(&[30, 31], 25)
        .await
        .expect("rebuild and retry");
    assert_eq!(lock(&state).creates, 2, "a write failure rebuilds once");
    assert_eq!(lock(&state).writes, 7, "failed write plus successful retry");
    assert_eq!(lock(&state).destroys, 1);

    injector
        .inject(&[30, 31], 25)
        .await
        .expect("reuse rebuilt device");
    assert_eq!(lock(&state).creates, 2);
    drop(injector);
    assert_eq!(lock(&state).destroys, 2);
}
