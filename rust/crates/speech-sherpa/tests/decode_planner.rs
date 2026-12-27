//! Decode planner/statistics tests with a deterministic fake recognizer plus strategy assertions.

use std::cell::{Cell, RefCell};
use std::path::Path;

use speech_audio::chunking::{ChunkingPolicy, Span};
use speech_sherpa::{
    decode_recording, strategy_for, strategy_for_id, DecodeRequest, Family, FamilyOptions,
    ModelPaths, SherpaError, StreamRecognizer,
};

struct FakeRecognizer {
    create_calls: RefCell<Vec<Option<String>>>,
    accepted: RefCell<Vec<(i32, Vec<f32>)>>,
    decoded: Cell<usize>,
}

struct FakeStream {
    text: String,
}

impl FakeRecognizer {
    fn new() -> Self {
        Self {
            create_calls: RefCell::new(Vec::new()),
            accepted: RefCell::new(Vec::new()),
            decoded: Cell::new(0),
        }
    }
}

impl StreamRecognizer for FakeRecognizer {
    type Stream = FakeStream;

    fn create_stream(&self, hotwords: Option<&str>) -> Result<Self::Stream, SherpaError> {
        let index = self.create_calls.borrow().len() + 1;
        self.create_calls
            .borrow_mut()
            .push(hotwords.map(str::to_string));
        Ok(FakeStream {
            text: format!(" part{index} "),
        })
    }

    fn accept_waveform(
        &self,
        _stream: &Self::Stream,
        sample_rate: i32,
        samples: &[f32],
    ) -> Result<(), SherpaError> {
        self.accepted
            .borrow_mut()
            .push((sample_rate, samples.to_vec()));
        Ok(())
    }

    fn decode(&self, _stream: &Self::Stream) -> Result<(), SherpaError> {
        self.decoded.set(self.decoded.get() + 1);
        Ok(())
    }

    fn result_text(&self, stream: &Self::Stream) -> Result<String, SherpaError> {
        Ok(stream.text.clone())
    }
}

fn make_policy(block: f64, min_block: f64, hard_cap: f64) -> ChunkingPolicy {
    ChunkingPolicy {
        block_seconds: block,
        min_block_seconds: min_block,
        hard_cap_seconds: hard_cap,
    }
}

#[test]
fn decode_recording_splits_blocks_and_reports_precise_statistics() {
    let policy = make_policy(10.0, 6.0, 20.0);
    let samples: Vec<f32> = (0..16 * 16_000)
        .map(|index| (index as f32 / 50.0).sin() * 0.2)
        .collect();
    let segments = [
        Span {
            start: 0,
            end: 8 * 16_000,
        },
        Span {
            start: 8 * 16_000 + 8_000,
            end: 16 * 16_000,
        },
    ];
    let request = DecodeRequest {
        model_id: "multi-funasr",
        policy: &policy,
        samples: &samples,
        sample_rate: 16_000,
        hotwords: Some("commit/索引"),
        segments: &segments,
    };
    let recognizer = FakeRecognizer::new();
    let result = decode_recording(&recognizer, &request).expect("fake decode must succeed");
    assert_eq!(result.text, "part1part2");
    assert_eq!(result.blocks, 2);
    assert!((result.audio_seconds - 16.0).abs() < 1e-12);
    assert!((result.speech_seconds - 15.5).abs() < 1e-12);
    assert!(result.inference_seconds >= 0.0);
    let calls = recognizer.create_calls.borrow();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].as_deref(), Some("commit/索引"));
    assert_eq!(calls[1].as_deref(), Some("commit/索引"));
    let accepted = recognizer.accepted.borrow();
    assert_eq!(accepted.len(), 2);
    assert_eq!(accepted[0].0, 16_000);
    assert_eq!(accepted[0].1.len(), 8 * 16_000);
    assert_eq!(accepted[1].1.len(), 16 * 16_000 - (8 * 16_000 + 8_000));
    assert_eq!(recognizer.decoded.get(), 2);
}

#[test]
fn decode_recording_handles_empty_audio_and_rejects_hard_cap() {
    let policy_funasr = make_policy(10.0, 6.0, 20.0);
    let empty: [f32; 0] = [];
    let request = DecodeRequest {
        model_id: "multi-funasr",
        policy: &policy_funasr,
        samples: &empty,
        sample_rate: 16_000,
        hotwords: None,
        segments: &[],
    };
    let recognizer = FakeRecognizer::new();
    let result = decode_recording(&recognizer, &request).expect("empty decode must succeed");
    assert_eq!(result.blocks, 0);
    assert_eq!(result.text, "");
    assert_eq!(result.audio_seconds, 0.0);
    assert_eq!(result.speech_seconds, 0.0);
    assert!(recognizer.create_calls.borrow().is_empty());
    assert_eq!(recognizer.decoded.get(), 0);

    let policy_xasr = make_policy(40.0, 20.0, 38.0);
    let samples = vec![0.0f32; 39 * 16_000];
    let segments = [Span {
        start: 0,
        end: 39 * 16_000,
    }];
    let request = DecodeRequest {
        model_id: "multi-xasr",
        policy: &policy_xasr,
        samples: &samples,
        sample_rate: 16_000,
        hotwords: None,
        segments: &segments,
    };
    let recognizer = FakeRecognizer::new();
    let error = decode_recording(&recognizer, &request).expect_err("over-cap window must fail");
    assert_eq!(
        error.to_string(),
        "multi-xasr window of 39.0s exceeds its 38s hard cap"
    );
    assert!(recognizer.create_calls.borrow().is_empty());
}

#[test]
fn strategy_for_matches_baseline_family_contracts() {
    let root = ModelPaths::new("/models/root");
    let xasr_plain = strategy_for(Family::Xasr).engine(
        &root,
        &FamilyOptions {
            threads: 3,
            audio_seconds: 30.0,
            hotwords: Vec::new(),
        },
    );
    assert_eq!(
        xasr_plain.tokens.as_path(),
        Path::new("/models/root/tokens.txt")
    );
    assert_eq!(xasr_plain.num_threads, 3);
    assert_eq!(xasr_plain.provider, "cpu");
    assert_eq!(xasr_plain.debug, 0);
    assert_eq!(xasr_plain.modeling_unit, None);
    assert_eq!(xasr_plain.decoding_method.as_deref(), Some("greedy_search"));
    assert_eq!(xasr_plain.max_active_paths, Some(4));
    let transducer = xasr_plain.transducer.expect("xasr transducer paths");
    assert_eq!(
        transducer.encoder.as_path(),
        Path::new("/models/root/encoder-epoch-99-avg-1.int8.onnx")
    );
    assert_eq!(
        transducer.decoder.as_path(),
        Path::new("/models/root/decoder-epoch-99-avg-1.onnx")
    );
    assert_eq!(
        transducer.joiner.as_path(),
        Path::new("/models/root/joiner-epoch-99-avg-1.int8.onnx")
    );
    assert!(xasr_plain.funasr_nano.is_none());

    let xasr_hot = strategy_for(Family::Xasr).engine(
        &root,
        &FamilyOptions {
            threads: 1,
            audio_seconds: 30.0,
            hotwords: vec!["commit".to_string()],
        },
    );
    assert_eq!(xasr_hot.modeling_unit.as_deref(), Some("cjkchar"));
    assert_eq!(
        xasr_hot.decoding_method.as_deref(),
        Some("modified_beam_search")
    );
    assert_eq!(xasr_hot.max_active_paths, Some(4));

    let funasr_root = ModelPaths::new("/f");
    let funasr = strategy_for(Family::Funasr).engine(
        &funasr_root,
        &FamilyOptions {
            threads: 1,
            audio_seconds: 20.0,
            hotwords: Vec::new(),
        },
    );
    assert_eq!(
        funasr.tokens.as_path(),
        Path::new("/f/tokenizer/merges.txt")
    );
    assert_eq!(funasr.num_threads, 1);
    assert_eq!(funasr.provider, "cpu");
    assert_eq!(funasr.modeling_unit, None);
    assert_eq!(funasr.decoding_method, None);
    assert_eq!(funasr.max_active_paths, None);
    assert!(funasr.transducer.is_none());
    let nano = funasr.funasr_nano.expect("funasr nano paths");
    assert_eq!(
        nano.encoder_adaptor.as_path(),
        Path::new("/f/encoder_adaptor.int8.onnx")
    );
    assert_eq!(nano.llm.as_path(), Path::new("/f/llm.int8.onnx"));
    assert_eq!(
        nano.embedding.as_path(),
        Path::new("/f/embedding.int8.onnx")
    );
    assert_eq!(nano.tokenizer.as_path(), Path::new("/f/tokenizer"));
    assert_eq!(nano.hotwords, None);

    let terms: Vec<String> = (0..150).map(|index| format!("term{index}")).collect();
    let funasr_hot = strategy_for(Family::Funasr).engine(
        &funasr_root,
        &FamilyOptions {
            threads: 1,
            audio_seconds: 20.0,
            hotwords: terms.clone(),
        },
    );
    let prompt = funasr_hot
        .funasr_nano
        .expect("funasr nano paths")
        .hotwords
        .expect("funasr hotword prompt");
    let expected = terms[..100].join("、");
    assert_eq!(prompt, expected);
    assert_eq!(prompt.matches('、').count(), 99);

    assert_eq!(Family::from_id("xasr"), Some(Family::Xasr));
    assert_eq!(Family::from_id("funasr"), Some(Family::Funasr));
    assert_eq!(Family::from_id("qwen3"), None);
    assert_eq!(strategy_for(Family::Xasr).family(), Family::Xasr);
    assert_eq!(
        strategy_for_id("funasr").map(|strategy| strategy.family()),
        Some(Family::Funasr)
    );
    assert!(strategy_for_id("unknown").is_none());
}
