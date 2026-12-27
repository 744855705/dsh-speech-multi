//! Boundary and bad-sample tests for speech-audio.

use speech_audio::chunking::{
    assert_within_hard_cap, plan_blocks, ChunkingPolicy, PlanInput, Span,
};
use speech_audio::detect::{parse_mvn, spans_from_flags, DetectionOptions};
use speech_audio::fbank::{lfr, log_mel, FEATURE_DIM};
use speech_audio::vad::{detect_speech, VadOptions};
use speech_audio::wav::{decode_wave, encode_wave};

fn valid_wav() -> Vec<u8> {
    let samples: Vec<f32> = (0..1600)
        .map(|index| 0.5 * (index as f32 / 10.0).sin())
        .collect();
    encode_wave(&samples, 16_000)
}

#[test]
fn encode_wave_round_trips_and_clamps() {
    let samples = vec![-2.0, -1.0, -0.5, 0.0, 0.25, 0.5, 1.0, 2.0];
    let wav = encode_wave(&samples, 16_000);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(wav.len(), 44 + samples.len() * 2);
    let data_bytes = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);
    assert_eq!(data_bytes as usize, samples.len() * 2);
    let decoded = decode_wave(&wav).expect("round trip must decode");
    assert_eq!(decoded.sample_rate, 16_000);
    assert_eq!(decoded.samples.len(), samples.len());
    assert!((decoded.seconds - samples.len() as f64 / 16_000.0).abs() < 1e-12);
    let expected = [-1.0f32, -1.0, -0.5, 0.0, 0.25, 0.5, 1.0, 1.0];
    for (actual, wanted) in decoded.samples.iter().zip(expected) {
        let reencoded = (f64::from(*actual) * 32_768.0).round() as f32 / 32_767.0;
        assert!(
            (reencoded - wanted).abs() < 1e-3,
            "got {actual}, wanted {wanted}"
        );
    }
}

#[test]
fn corrupt_and_zero_length_wavs_are_rejected() {
    let valid = valid_wav();
    let short = decode_wave(&valid[..10]).expect_err("short input must fail");
    assert_eq!(
        short.to_string(),
        "speech audio is too short to be a WAV file"
    );

    let mut bad_header = valid.clone();
    bad_header[0] = b'X';
    let error = decode_wave(&bad_header).expect_err("bad RIFF must fail");
    assert_eq!(error.to_string(), "speech audio is not a RIFF/WAVE file");

    let empty = encode_wave(&[], 16_000);
    let error = decode_wave(&empty).expect_err("zero-length audio must fail");
    assert_eq!(error.to_string(), "speech audio carries no samples");

    let mut bad_format = valid.clone();
    bad_format[20] = 3;
    bad_format[21] = 0;
    let error = decode_wave(&bad_format).expect_err("float PCM must fail");
    assert!(
        error.to_string().contains("uncompressed PCM, got format 3"),
        "{error}"
    );

    let mut bad_rate = valid.clone();
    bad_rate[24..28].copy_from_slice(&44_100u32.to_le_bytes());
    let error = decode_wave(&bad_rate).expect_err("44.1 kHz must fail");
    assert!(
        error.to_string().contains("must be 16 kHz, got 44100 Hz"),
        "{error}"
    );

    let mut bad_channels = valid.clone();
    bad_channels[22] = 2;
    let error = decode_wave(&bad_channels).expect_err("stereo must fail");
    assert!(
        error.to_string().contains("must be mono, got 2 channels"),
        "{error}"
    );

    let mut bad_bits = valid.clone();
    bad_bits[34] = 8;
    let error = decode_wave(&bad_bits).expect_err("8-bit must fail");
    assert!(
        error.to_string().contains("must be 16-bit PCM, got 8-bit"),
        "{error}"
    );

    let mut truncated_fmt = valid.clone();
    truncated_fmt[16..20].copy_from_slice(&10_000u32.to_le_bytes());
    let error = decode_wave(&truncated_fmt).expect_err("truncated fmt must fail");
    assert_eq!(error.to_string(), "speech audio has a truncated fmt chunk");

    let mut missing_data = valid[..36].to_vec();
    missing_data.extend_from_slice(b"JUNK");
    missing_data.extend_from_slice(&4u32.to_le_bytes());
    missing_data.extend_from_slice(&[0, 0, 0, 0]);
    let error = decode_wave(&missing_data).expect_err("no data chunk must fail");
    assert_eq!(error.to_string(), "speech audio has no data chunk");

    let mut missing_fmt = valid.clone();
    missing_fmt[12..16].copy_from_slice(b"JUNK");
    let error = decode_wave(&missing_fmt).expect_err("no fmt chunk must fail");
    assert_eq!(error.to_string(), "speech audio has no fmt chunk");
}

#[test]
fn zero_length_audio_is_handled_by_every_stage() {
    let empty: [f32; 0] = [];
    assert!(log_mel(&empty, 16_000).data.is_empty());
    assert_eq!(log_mel(&empty, 16_000).frames, 0);
    assert!(detect_speech(&empty, 16_000, &VadOptions::default()).is_empty());
    assert!(spans_from_flags(&[], &detection_options()).is_empty());
    assert!(plan_blocks(&PlanInput {
        total_samples: 0,
        sample_rate: 16_000,
        segments: &[],
        policy: &policy(10.0, 6.0, 20.0),
        find_cut: None,
    })
    .is_empty());
    let short = vec![0.0f32; 300];
    assert_eq!(log_mel(&short, 16_000).frames, 0);
    assert!(detect_speech(&short[..100], 16_000, &VadOptions::default()).is_empty());
}

fn policy(block: f64, min_block: f64, hard_cap: f64) -> ChunkingPolicy {
    ChunkingPolicy {
        block_seconds: block,
        min_block_seconds: min_block,
        hard_cap_seconds: hard_cap,
    }
}

fn detection_options() -> DetectionOptions {
    DetectionOptions {
        threshold: 0.5,
        min_silence_seconds: 0.8,
        min_speech_seconds: 0.1,
        max_speech_seconds: 3.0,
        threads: 1,
    }
}

#[test]
fn over_hard_cap_windows_are_rejected_with_exact_message() {
    let cap = policy(34.0, 20.0, 38.0);
    let blocks = [Span {
        start: 0,
        end: 39 * 16_000,
    }];
    let error = assert_within_hard_cap(&blocks, 16_000, &cap, "multi-xasr")
        .expect_err("39s window must exceed 38s hard cap");
    assert_eq!(
        error.to_string(),
        "multi-xasr window of 39.0s exceeds its 38s hard cap"
    );
    let boundary = [Span {
        start: 0,
        end: 38 * 16_000,
    }];
    assert!(assert_within_hard_cap(&boundary, 16_000, &cap, "multi-xasr").is_ok());

    let overlong = plan_blocks(&PlanInput {
        total_samples: 45 * 16_000,
        sample_rate: 16_000,
        segments: &[Span {
            start: 0,
            end: 45 * 16_000,
        }],
        policy: &cap,
        find_cut: Some(&|_from, _to| 25 * 16_000),
    });
    for block in &overlong {
        assert!(block.end - block.start <= 34 * 16_000);
    }
    assert!(assert_within_hard_cap(&overlong, 16_000, &cap, "multi-xasr").is_ok());
}

#[test]
fn parse_mvn_reads_vectors_and_reports_missing_tags() {
    let text = "<Nnet>\n<AddShift> 2 2\n<LearnRateCoef> 0 [ -1 -2 ]\n<Rescale> 2 2\n<LearnRateCoef> 0 [ 0.5 0.25 ]\n";
    let mvn = parse_mvn(text).expect("sample vad.mvn must parse");
    assert_eq!(mvn.shift, vec![-1.0, -2.0]);
    assert_eq!(mvn.scale, vec![0.5, 0.25]);
    let error = parse_mvn("<Nnet>").expect_err("missing tags must fail");
    assert!(error.to_string().contains("AddShift"), "{error}");
    let error = parse_mvn("<AddShift>\n<Rescale>").expect_err("missing values must fail");
    assert!(
        error.to_string().contains("no values after <AddShift>"),
        "{error}"
    );
}

#[test]
fn spans_from_flags_follow_baseline_cases() {
    let options = detection_options();
    let flags: Vec<bool> = (0..120).map(|index| !(50..70).contains(&index)).collect();
    assert_eq!(spans_from_flags(&flags, &options).len(), 1);

    let flags: Vec<bool> = (0..200).map(|index| !(50..150).contains(&index)).collect();
    assert_eq!(spans_from_flags(&flags, &options).len(), 2);

    let flags: Vec<bool> = (0..200).map(|index| (40..45).contains(&index)).collect();
    assert!(spans_from_flags(&flags, &options).is_empty());

    let flags = vec![true; 1000];
    let regions = spans_from_flags(&flags, &options);
    assert!(regions.len() > 3);
    for region in &regions {
        assert!(region.end - region.start <= 3 * 16_000);
        assert!(region.start < region.end);
    }
}

#[test]
fn log_mel_distinguishes_tone_from_silence_and_lfr_repeats_first_frame() {
    let rate = 16_000usize;
    let tone: Vec<f32> = (0..rate)
        .map(|index| {
            0.5 * (2.0 * std::f64::consts::PI * 440.0 * index as f64 / rate as f64).sin() as f32
        })
        .collect();
    let loud = log_mel(&tone[..rate / 2], rate);
    let quiet = log_mel(&vec![0.0f32; rate / 2], rate);
    assert_eq!(log_mel(&tone, rate).frames, 98);
    assert_eq!(log_mel(&tone, rate).data.len(), 98 * FEATURE_DIM);
    let peak = |data: &[f32]| data.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    assert!(peak(&loud.data) > peak(&quiet.data));

    let frames = 4usize;
    let data: Vec<f32> = (0..frames * FEATURE_DIM)
        .map(|index| index as f32)
        .collect();
    let stacked = lfr(&data, frames, 5);
    assert_eq!(stacked.len(), frames * 400);
    assert_eq!(&stacked[0..FEATURE_DIM], &data[0..FEATURE_DIM]);
    assert_eq!(
        &stacked[FEATURE_DIM..2 * FEATURE_DIM],
        &data[0..FEATURE_DIM]
    );
}

#[test]
fn short_speech_and_gap_options_match_baseline_expectations() {
    let short = vec![0.0f32; 64];
    assert!(detect_speech(&short, 16_000, &VadOptions::default()).is_empty());
    let mut samples = vec![0.0f32; 6 * 16_000];
    for (index, sample) in samples
        .iter_mut()
        .enumerate()
        .take(3 * 16_000)
        .skip(2 * 16_000)
    {
        *sample = 0.4 * (index as f32 / 8.0).sin();
    }
    for (index, sample) in samples
        .iter_mut()
        .enumerate()
        .take(5 * 16_000)
        .skip(4 * 16_000)
    {
        *sample = 0.4 * (index as f32 / 8.0).sin();
    }
    let regions = detect_speech(&samples, 16_000, &VadOptions::default());
    assert_eq!(regions.len(), 2);
    assert!(regions[0].start < 2 * 16_000 + 1000);
    assert!(regions[1].start > 3 * 16_000 + 8000);
    for pair in regions.windows(2) {
        assert!(pair[0].end <= pair[1].start);
    }
}
