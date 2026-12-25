//! Golden-fixture parity tests against `rust/fixtures/*.json` (exported from baseline TS).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use speech_audio::chunking::{
    assert_within_hard_cap, plan_blocks, quietest_cut, quietest_cut_with_window, ChunkingPolicy,
    PlanInput, Span, CUT_WINDOW_SAMPLES,
};
use speech_audio::fbank::{apply_mean_scale, apply_shift_scale, lfr, log_mel, FEATURE_DIM};
use speech_audio::health::{
    check_transcript, content_length, sanitize, trim_short_trailing_marks, HealthInput,
    HealthResult, PUNCTUATED_FROM_CHARS,
};
use speech_audio::hotwords::{
    merge_hotwords, phrases_for, prompt_for, DEFAULT_HOTWORDS, HOTWORD_CONFIG_LIMIT,
    HOTWORD_CPU_PROMPT_TERMS,
};
use speech_audio::vad::{
    detect_speech, VadOptions, ABSOLUTE_FLOOR, FRAME_SAMPLES, MIN_GAP_SECONDS, MIN_SPEECH_SECONDS,
    THRESHOLD_RATIO,
};
use speech_audio::wav::decode_wave;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn load_json<T: for<'de> Deserialize<'de>>(name: &str) -> T {
    let path = fixture_dir().join(name);
    let text = fs::read_to_string(&path).expect("fixture must be readable");
    serde_json::from_str(&text).expect("fixture JSON must match test schema")
}

fn decode_base64(input: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for byte in input.bytes() {
        if byte == b'=' || byte.is_ascii_whitespace() {
            continue;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("invalid base64 byte in fixture"),
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xFF) as u8);
        }
    }
    out
}

fn max_abs_diff(left: &[f32], right: &[f32]) -> f64 {
    assert_eq!(left.len(), right.len(), "length mismatch");
    left.iter()
        .zip(right)
        .map(|(a, b)| (f64::from(*a) - f64::from(*b)).abs())
        .fold(0.0f64, f64::max)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WavFixture {
    feature_sample_rate: usize,
    feature_dim: usize,
    lfr_m: usize,
    clips: Vec<WavClip>,
    lfr: LfrFixture,
    apply_mean_scale: ScaleFixture,
    apply_shift_scale: ShiftFixture,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WavClip {
    name: String,
    wav_base64: String,
    sample_rate: u32,
    seconds: f64,
    sample_count: usize,
    samples: Vec<f32>,
    log_mel: LogMelFixture,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogMelFixture {
    frames: usize,
    feature_dim: usize,
    values: Vec<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LfrFixture {
    lfr_m: usize,
    frames: usize,
    frame_dim: usize,
    values: Vec<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScaleFixture {
    dim: usize,
    input: Vec<f32>,
    means: Vec<f32>,
    scales: Vec<f32>,
    output: Vec<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShiftFixture {
    dim: usize,
    input: Vec<f32>,
    shift: Vec<f32>,
    scales: Vec<f32>,
    output: Vec<f32>,
}

#[test]
fn wav_and_fbank_match_golden_fixtures() {
    let fixture: WavFixture = load_json("wav_and_fbank.json");
    assert_eq!(fixture.feature_sample_rate, 16_000);
    assert_eq!(fixture.feature_dim, FEATURE_DIM);
    assert_eq!(fixture.lfr_m, 5);
    assert!(!fixture.clips.is_empty());
    for clip in &fixture.clips {
        let bytes = decode_base64(&clip.wav_base64);
        let wave = decode_wave(&bytes).expect("golden WAV must decode");
        assert_eq!(wave.sample_rate, clip.sample_rate, "{}", clip.name);
        assert_eq!(wave.samples.len(), clip.sample_count, "{}", clip.name);
        assert_eq!(wave.samples.len(), clip.samples.len(), "{}", clip.name);
        assert!((wave.seconds - clip.seconds).abs() < 1e-12, "{}", clip.name);
        let sample_diff = max_abs_diff(&wave.samples, &clip.samples);
        assert!(
            sample_diff < 1e-7,
            "{} sample diff {sample_diff}",
            clip.name
        );

        let mel = log_mel(&wave.samples, fixture.feature_sample_rate);
        assert_eq!(mel.frames, clip.log_mel.frames, "{}", clip.name);
        assert_eq!(mel.data.len(), clip.log_mel.values.len(), "{}", clip.name);
        assert_eq!(clip.log_mel.feature_dim, FEATURE_DIM);
        let mel_diff = max_abs_diff(&mel.data, &clip.log_mel.values);
        assert!(
            mel_diff < 1e-5,
            "{} logMel max abs diff {mel_diff} >= 1e-5",
            clip.name
        );
    }

    let first = &fixture.clips[0];
    let wave = decode_wave(&decode_base64(&first.wav_base64)).expect("golden WAV");
    let mel = log_mel(&wave.samples, fixture.feature_sample_rate);
    let stacked = lfr(&mel.data, mel.frames, fixture.lfr.lfr_m);
    assert_eq!(fixture.lfr.lfr_m, fixture.lfr_m);
    assert_eq!(mel.frames, fixture.lfr.frames);
    assert_eq!(fixture.lfr.frame_dim, FEATURE_DIM * fixture.lfr_m);
    assert_eq!(stacked.len(), fixture.lfr.values.len());
    let lfr_diff = max_abs_diff(&stacked, &fixture.lfr.values);
    assert!(lfr_diff < 1e-5, "lfr max abs diff {lfr_diff} >= 1e-5");

    assert_eq!(fixture.apply_mean_scale.dim, FEATURE_DIM);
    let mut mean_data = fixture.apply_mean_scale.input.clone();
    apply_mean_scale(
        &mut mean_data,
        &fixture.apply_mean_scale.means,
        &fixture.apply_mean_scale.scales,
    );
    let mean_diff = max_abs_diff(&mean_data, &fixture.apply_mean_scale.output);
    assert!(
        mean_diff < 1e-5,
        "applyMeanScale max abs diff {mean_diff} >= 1e-5"
    );

    assert_eq!(fixture.apply_shift_scale.dim, 400);
    let mut shift_data = fixture.apply_shift_scale.input.clone();
    apply_shift_scale(
        &mut shift_data,
        &fixture.apply_shift_scale.shift,
        &fixture.apply_shift_scale.scales,
    );
    let shift_diff = max_abs_diff(&shift_data, &fixture.apply_shift_scale.output);
    assert!(
        shift_diff < 1e-5,
        "applyShiftScale max abs diff {shift_diff} >= 1e-5"
    );
}

#[derive(Debug, Deserialize)]
struct ChunkingHealthFixture {
    chunking: ChunkingSection,
    health: HealthSection,
    hotwords: HotwordsSection,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChunkingSection {
    cut_window_samples: usize,
    policies: HashMap<String, ChunkingPolicy>,
    plan_blocks_cases: Vec<PlanCase>,
    quietest_cut: QuietestSection,
    assert_within_hard_cap_cases: Vec<HardCapCase>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanCase {
    name: String,
    input: PlanInputJson,
    find_cut: Option<String>,
    blocks: Vec<Span>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanInputJson {
    total_samples: usize,
    sample_rate: usize,
    segments: Vec<Span>,
    policy: ChunkingPolicy,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuietestSection {
    samples_f32_base64: String,
    cases: Vec<QuietestCase>,
}

#[derive(Debug, Deserialize)]
struct QuietestCase {
    from: i64,
    to: i64,
    window: usize,
    cut: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HardCapCase {
    name: String,
    blocks: Vec<Span>,
    policy: ChunkingPolicy,
    model_id: String,
    accepted: bool,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HealthSection {
    punctuated_from_chars: usize,
    sanitize_cases: Vec<SanitizeCase>,
    trim_short_trailing_marks_cases: Vec<TrimCase>,
    check_transcript_cases: Vec<CheckCase>,
}

#[derive(Debug, Deserialize)]
struct SanitizeCase {
    input: String,
    output: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrimCase {
    input: String,
    content_length: usize,
    output: String,
}

#[derive(Debug, Deserialize)]
struct CheckCase {
    name: String,
    input: HealthInputJson,
    result: serde_json::Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HealthInputJson {
    text: String,
    audio_seconds: f64,
    speech_seconds: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HotwordsSection {
    builtin_count: usize,
    builtin_hotwords: Vec<String>,
    hotword_config_limit: usize,
    hotword_cpu_prompt_terms: usize,
    merge_no_extra: Vec<String>,
    merge_extra_input: Vec<String>,
    merge_extra: Vec<String>,
    phrases_cases: Vec<TermsCase>,
    prompt_cases: Vec<PromptCase>,
}

#[derive(Debug, Deserialize)]
struct TermsCase {
    terms: Vec<String>,
    output: String,
}

#[derive(Debug, Deserialize)]
struct PromptCase {
    terms: Vec<String>,
    limit: usize,
    output: String,
}

#[test]
fn chunking_matches_golden_fixtures() {
    let fixture: ChunkingHealthFixture = load_json("chunking_and_health.json");
    assert_eq!(fixture.chunking.cut_window_samples, CUT_WINDOW_SAMPLES);
    assert_eq!(fixture.chunking.policies.len(), 2);
    for case in &fixture.chunking.plan_blocks_cases {
        let cut: Option<Box<dyn Fn(usize, usize) -> usize>> = match case.find_cut.as_deref() {
            None => None,
            Some("from + floor((to - from) / 3)") => {
                Some(Box::new(|from: usize, to: usize| from + (to - from) / 3))
            }
            Some(other) => panic!("unknown findCut expression in fixture: {other}"),
        };
        let blocks = plan_blocks(&PlanInput {
            total_samples: case.input.total_samples,
            sample_rate: case.input.sample_rate,
            segments: &case.input.segments,
            policy: &case.input.policy,
            find_cut: cut.as_deref(),
        });
        assert_eq!(blocks, case.blocks, "planBlocks case {}", case.name);
    }

    let raw = decode_base64(&fixture.chunking.quietest_cut.samples_f32_base64);
    assert_eq!(raw.len() % 4, 0);
    let (chunks, remainder) = raw.as_chunks::<4>();
    assert!(remainder.is_empty());
    let samples: Vec<f32> = chunks
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect();
    assert_eq!(samples.len(), 8000);
    for case in &fixture.chunking.quietest_cut.cases {
        let cut = quietest_cut_with_window(&samples, case.from, case.to, case.window);
        assert_eq!(
            cut, case.cut,
            "quietestCut({}, {}, {})",
            case.from, case.to, case.window
        );
        if case.window == CUT_WINDOW_SAMPLES {
            assert_eq!(quietest_cut(&samples, case.from, case.to), case.cut);
        }
    }

    for case in &fixture.chunking.assert_within_hard_cap_cases {
        let result = assert_within_hard_cap(&case.blocks, 16_000, &case.policy, &case.model_id);
        match (case.accepted, result) {
            (true, Ok(())) => {}
            (false, Err(error)) => {
                let expected = case.error.as_deref().unwrap_or("");
                assert_eq!(error.to_string(), expected, "hard cap case {}", case.name);
            }
            (accepted, other) => panic!(
                "hard cap case {} unexpected accepted={accepted} result={other:?}",
                case.name
            ),
        }
    }
}

#[test]
fn health_matches_golden_fixtures() {
    let fixture: ChunkingHealthFixture = load_json("chunking_and_health.json");
    assert_eq!(fixture.health.punctuated_from_chars, PUNCTUATED_FROM_CHARS);
    for case in &fixture.health.sanitize_cases {
        assert_eq!(
            sanitize(&case.input),
            case.output,
            "sanitize({:?})",
            case.input
        );
    }
    for case in &fixture.health.trim_short_trailing_marks_cases {
        assert_eq!(
            content_length(&case.input),
            case.content_length,
            "contentLength({:?})",
            case.input
        );
        assert_eq!(
            trim_short_trailing_marks(&case.input),
            case.output,
            "trimShortTrailingMarks({:?})",
            case.input
        );
    }
    for case in &fixture.health.check_transcript_cases {
        let actual = check_transcript(&HealthInput {
            text: &case.input.text,
            audio_seconds: case.input.audio_seconds,
            speech_seconds: case.input.speech_seconds,
        });
        let expected_ok = case
            .result
            .get("ok")
            .and_then(serde_json::Value::as_bool)
            .expect("fixture result ok boolean");
        if expected_ok {
            assert!(actual.is_ok(), "{}: expected ok, got {actual:?}", case.name);
        } else {
            let expected_check = case
                .result
                .get("check")
                .and_then(serde_json::Value::as_str)
                .expect("fixture result check");
            let expected_detail = case
                .result
                .get("detail")
                .and_then(serde_json::Value::as_str)
                .expect("fixture result detail");
            match &actual {
                HealthResult::Failed { check, detail } => {
                    assert_eq!(check.as_str(), expected_check, "{}", case.name);
                    assert_eq!(detail, expected_detail, "{}", case.name);
                }
                other => panic!(
                    "{}: expected failure {expected_check}, got {other:?}",
                    case.name
                ),
            }
        }
    }
}

#[test]
fn hotwords_match_golden_fixtures() {
    let fixture: ChunkingHealthFixture = load_json("chunking_and_health.json");
    assert_eq!(DEFAULT_HOTWORDS.len(), 401);
    assert_eq!(fixture.hotwords.builtin_count, DEFAULT_HOTWORDS.len());
    assert_eq!(fixture.hotwords.builtin_hotwords.len(), 401);
    let builtin: Vec<String> = DEFAULT_HOTWORDS
        .iter()
        .map(|term| (*term).to_string())
        .collect();
    assert_eq!(builtin, fixture.hotwords.builtin_hotwords);
    assert_eq!(HOTWORD_CONFIG_LIMIT, fixture.hotwords.hotword_config_limit);
    assert_eq!(
        HOTWORD_CPU_PROMPT_TERMS,
        fixture.hotwords.hotword_cpu_prompt_terms
    );
    assert_eq!(HOTWORD_CONFIG_LIMIT, 400);
    assert_eq!(HOTWORD_CPU_PROMPT_TERMS, 100);

    assert_eq!(
        merge_hotwords(Vec::<&str>::new()),
        fixture.hotwords.merge_no_extra
    );
    let extra = fixture
        .hotwords
        .merge_extra_input
        .iter()
        .map(String::as_str);
    assert_eq!(merge_hotwords(extra), fixture.hotwords.merge_extra);
    for case in &fixture.hotwords.phrases_cases {
        assert_eq!(phrases_for(&case.terms), case.output);
    }
    for case in &fixture.hotwords.prompt_cases {
        assert_eq!(prompt_for(&case.terms, case.limit), case.output);
    }

    let corrected = merge_hotwords(["mysql"]);
    assert_eq!(corrected.len(), DEFAULT_HOTWORDS.len());
    let mysql: Vec<&str> = corrected
        .iter()
        .filter(|term| term.eq_ignore_ascii_case("mysql"))
        .map(String::as_str)
        .collect();
    assert_eq!(mysql, vec!["mysql"]);
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VadEnergyFixture {
    frame_samples: usize,
    sample_rate: usize,
    defaults: VadDefaults,
    clips: Vec<VadEnergyClip>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VadDefaults {
    min_speech_seconds: f64,
    min_gap_seconds: f64,
    threshold_ratio: f64,
    absolute_floor: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VadEnergyClip {
    name: String,
    wav_base64: String,
    segments_with_default_options: Vec<Span>,
    variants: Vec<VadVariant>,
}

#[derive(Debug, Deserialize)]
struct VadVariant {
    name: String,
    options: VadOptions,
    segments: Vec<Span>,
}

#[test]
fn energy_vad_matches_golden_fixtures() {
    let fixture: VadEnergyFixture = load_json("vad_energy.json");
    assert_eq!(fixture.frame_samples, FRAME_SAMPLES);
    assert_eq!(fixture.sample_rate, 16_000);
    assert_eq!(fixture.defaults.min_speech_seconds, MIN_SPEECH_SECONDS);
    assert_eq!(fixture.defaults.min_gap_seconds, MIN_GAP_SECONDS);
    assert_eq!(fixture.defaults.threshold_ratio, THRESHOLD_RATIO);
    assert_eq!(fixture.defaults.absolute_floor, ABSOLUTE_FLOOR);
    for clip in &fixture.clips {
        let wave = decode_wave(&decode_base64(&clip.wav_base64)).expect("VAD golden WAV");
        let default_segments = detect_speech(&wave.samples, 16_000, &VadOptions::default());
        assert_eq!(
            default_segments, clip.segments_with_default_options,
            "{} default segments",
            clip.name
        );
        for variant in &clip.variants {
            let segments = detect_speech(&wave.samples, 16_000, &variant.options);
            assert_eq!(
                segments, variant.segments,
                "{} variant {}",
                clip.name, variant.name
            );
        }
    }
}
