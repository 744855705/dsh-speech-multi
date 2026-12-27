use ime_remote::adpcm::{AdpcmDecoder, FrameAccumulator};
use ime_remote::atvv::{
    get_capabilities_frame, microphone_close_frame, microphone_extend_frame, microphone_open_frame,
    op, parse_capabilities, parse_control, uuids, ControlEvent, ControlLayout,
    REFERENCE_CONTROL_LAYOUT,
};
use ime_remote::device_assignment::frame_belongs_to;
use ime_remote::frame_classifier::{classify_frame, FrameKind, MAX_CONTROL_BYTES};
use ime_remote::keys::KeyEdge;
use ime_remote::keys::{edges_of, keys_of, usage_to_key, EdgeKind, RemoteKey, INDEXED_USAGE};
use ime_remote::link::hex_decode;
use ime_remote::platform::RemoteFrameSource;
use serde_json::Value;

const FIXTURE: &str = include_str!("../../../fixtures/remote_adpcm_and_frames.json");

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).expect("fixture JSON")
}

fn bytes(text: &str) -> Vec<u8> {
    hex_decode(text).expect("hex")
}

fn hex_of(data: &[u8]) -> String {
    ime_remote::link::hex_encode(data)
}

fn key_of(text: &str) -> RemoteKey {
    RemoteKey::parse(text).expect("known remote key")
}

#[test]
fn atvv_constants_match_fixture() {
    let root = fixture();
    let constants = &root["atvvConstants"];
    let atvv = &constants["ATVV"];
    assert_eq!(atvv["service"], uuids::SERVICE);
    assert_eq!(atvv["transmit"], uuids::TRANSMIT);
    assert_eq!(atvv["audio"], uuids::AUDIO);
    assert_eq!(atvv["control"], uuids::CONTROL);
    let op_values = &constants["OP"];
    assert_eq!(op_values["getCapabilities"], op::GET_CAPABILITIES);
    assert_eq!(op_values["microphoneOpen"], op::MICROPHONE_OPEN);
    assert_eq!(op_values["microphoneClose"], op::MICROPHONE_CLOSE);
    assert_eq!(op_values["microphoneExtend"], op::MICROPHONE_EXTEND);
    let layout = &constants["REFERENCE_CONTROL_LAYOUT"];
    assert_eq!(layout["startOpcode"], REFERENCE_CONTROL_LAYOUT.start_opcode);
    assert_eq!(layout["stopOpcode"], REFERENCE_CONTROL_LAYOUT.stop_opcode);
    assert_eq!(
        layout["startEpisodeOffset"]
            .as_u64()
            .map(|value| value as usize),
        REFERENCE_CONTROL_LAYOUT.start_episode_offset
    );
    assert!(layout["stopEpisodeOffset"].is_null());
    assert_eq!(REFERENCE_CONTROL_LAYOUT.stop_episode_offset, None);
}

#[test]
fn atvv_frames_match_fixture() {
    let root = fixture();
    let frames = &root["atvv"]["frames"];
    assert_eq!(hex_of(&get_capabilities_frame()), frames["capabilities"]);
    assert_eq!(
        hex_of(&microphone_open_frame(0x0100, 0x02)),
        frames["openV1"]
    );
    assert_eq!(
        hex_of(&microphone_open_frame(0x0000, 0x02)),
        frames["openV0DefaultCodec"]
    );
    assert_eq!(
        hex_of(&microphone_open_frame(0x0000, 0x01)),
        frames["openV0Codec1"]
    );
    assert_eq!(
        hex_of(&microphone_close_frame(0x0100, 42)),
        frames["closeV1"]
    );
    assert_eq!(
        hex_of(&microphone_close_frame(0x0100, 42)),
        frames["closeV1Wrap"]
    );
    assert_eq!(
        hex_of(&microphone_close_frame(0x0000, 42)),
        frames["closeV0"]
    );
    assert_eq!(
        microphone_extend_frame(0x0100, 42).map(|frame| hex_of(&frame)),
        frames["extendV1"].as_str().map(str::to_string)
    );
    assert!(microphone_extend_frame(0x0000, 42).is_none());
    assert!(frames["extendV0"].is_null());
}

#[test]
fn capability_cases_match_fixture() {
    let root = fixture();
    let cases = root["atvv"]["capabilityCases"]
        .as_array()
        .expect("capability cases");
    for case in cases {
        let data = bytes(case["inputHex"].as_str().expect("inputHex"));
        let parsed = parse_capabilities(&data);
        if case["result"].is_null() {
            assert!(parsed.is_none(), "expected null capabilities for inputHex");
            continue;
        }
        let parsed = parsed.expect("capabilities");
        let expected = &case["result"];
        assert_eq!(
            parsed.version as u64,
            expected["version"].as_u64().expect("version")
        );
        assert_eq!(
            parsed.codecs as u64,
            expected["codecs"].as_u64().expect("codecs")
        );
        assert_eq!(
            parsed.interaction as u64,
            expected["interaction"].as_u64().expect("interaction")
        );
        assert_eq!(
            parsed.frame_size as u64,
            expected["frameSize"].as_u64().expect("frameSize")
        );
        assert_eq!(
            parsed.selected_codec as u64,
            expected["selectedCodec"].as_u64().expect("selectedCodec")
        );
        assert_eq!(
            parsed.sample_rate as u64,
            expected["sampleRate"].as_u64().expect("sampleRate")
        );
    }
}

#[test]
fn control_cases_match_fixture() {
    let root = fixture();
    let custom = ControlLayout {
        start_opcode: 0x05,
        stop_opcode: 0x01,
        start_episode_offset: Some(3),
        stop_episode_offset: Some(1),
    };
    let cases = root["atvv"]["controlCases"]
        .as_array()
        .expect("control cases");
    for case in cases {
        let data = bytes(case["inputHex"].as_str().expect("inputHex"));
        let layout = if case["layout"] == "custom" {
            &custom
        } else {
            &REFERENCE_CONTROL_LAYOUT
        };
        assert_eq!(
            data.len() as u64,
            case["dataLength"].as_u64().expect("dataLength")
        );
        let event = parse_control(&data, layout);
        let expected = &case["event"];
        match expected["kind"].as_str().expect("kind") {
            "audio-start" => match event {
                ControlEvent::AudioStart { session_id } => {
                    assert_eq!(session_id.map(u64::from), expected["sessionId"].as_u64());
                }
                other => panic!("unexpected event: {other:?}"),
            },
            "audio-stop" => match event {
                ControlEvent::AudioStop { session_id } => {
                    assert_eq!(session_id.map(u64::from), expected["sessionId"].as_u64());
                }
                other => panic!("unexpected event: {other:?}"),
            },
            "sync" => match event {
                ControlEvent::Sync {
                    predictor,
                    step_index,
                } => {
                    assert_eq!(
                        predictor as i64,
                        expected["predictor"].as_i64().expect("predictor")
                    );
                    assert_eq!(
                        step_index as u64,
                        expected["stepIndex"].as_u64().expect("stepIndex")
                    );
                }
                other => panic!("unexpected event: {other:?}"),
            },
            "unknown" => match event {
                ControlEvent::Unknown { opcode } => {
                    assert_eq!(opcode as u64, expected["opcode"].as_u64().expect("opcode"));
                }
                other => panic!("unexpected event: {other:?}"),
            },
            other => panic!("unknown expected kind: {other}"),
        }
    }
}

#[test]
fn adpcm_decode_cases_match_fixture() {
    let root = fixture();
    let cases = root["adpcm"]["decodeCases"]
        .as_array()
        .expect("decode cases");
    for case in cases {
        let mut decoder = AdpcmDecoder::new();
        for step in case["steps"].as_array().expect("steps") {
            if let Some(reset) = step["reset"].as_object() {
                let predictor = reset["predictor"].as_i64().expect("predictor") as i32;
                let step_index = reset["stepIndex"].as_i64().expect("stepIndex") as i32;
                decoder.reset(predictor, step_index);
            }
            let data = bytes(step["bytesHex"].as_str().expect("bytesHex"));
            let decoded = decoder.decode(&data);
            let expected: Vec<i16> = step["samples"]
                .as_array()
                .expect("samples")
                .iter()
                .map(|value| value.as_i64().expect("sample") as i16)
                .collect();
            assert_eq!(decoded, expected, "case {}", case["name"]);
        }
    }
}

#[test]
fn frame_accumulator_scenarios_match_fixture() {
    let root = fixture();
    let accumulator_root = &root["adpcm"]["frameAccumulator"];
    for scenario in accumulator_root["scenarios"].as_array().expect("scenarios") {
        let frame_size = scenario["frameSize"].as_u64().expect("frameSize") as usize;
        let mut accumulator = FrameAccumulator::default();
        for step in scenario["steps"].as_array().expect("steps") {
            let data = bytes(step["bytesHex"].as_str().expect("bytesHex"));
            let chunks = accumulator.append(&data, frame_size);
            let chunk_hexes: Vec<String> = chunks.iter().map(|chunk| hex_of(chunk)).collect();
            let expected: Vec<String> = step["chunksHex"]
                .as_array()
                .expect("chunksHex")
                .iter()
                .map(|value| value.as_str().expect("chunk").to_string())
                .collect();
            assert_eq!(chunk_hexes, expected, "scenario {}", scenario["name"]);
            assert_eq!(
                accumulator.pending_bytes() as u64,
                step["pendingBytes"].as_u64().expect("pendingBytes"),
                "scenario {}",
                scenario["name"]
            );
        }
    }
    let reset = &accumulator_root["resetScenario"];
    let mut accumulator = FrameAccumulator::default();
    let before = accumulator.append(&[0x01], 3);
    assert!(before.is_empty());
    assert_eq!(
        accumulator.pending_bytes() as u64,
        reset["pendingBeforeReset"]
            .as_u64()
            .expect("pendingBeforeReset")
    );
    accumulator.reset();
    assert_eq!(
        accumulator.pending_bytes() as u64,
        reset["pendingAfterReset"]
            .as_u64()
            .expect("pendingAfterReset")
    );
    let after = accumulator.append(&[0x02, 0x03], 3);
    let expected: Vec<String> = reset["afterClearChunks"]
        .as_array()
        .expect("afterClearChunks")
        .iter()
        .map(|value| value.as_str().expect("chunk").to_string())
        .collect();
    assert_eq!(
        after.iter().map(|chunk| hex_of(chunk)).collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn g9n9n_tables_and_decoders_match_fixture() {
    let root = fixture();
    let g9n9n = &root["g9n9n"];
    let keys: Vec<String> = g9n9n["keys"]
        .as_array()
        .expect("keys")
        .iter()
        .map(|value| value.as_str().expect("key").to_string())
        .collect();
    let ours: Vec<String> = RemoteKey::ALL
        .iter()
        .map(|key| key.as_str().to_string())
        .collect();
    assert_eq!(ours, keys);
    for (usage_text, key_text) in g9n9n["usage"].as_object().expect("usage") {
        let usage: u16 = usage_text.parse().expect("usage number");
        assert_eq!(
            usage_to_key(usage),
            Some(key_of(key_text.as_str().expect("key name")))
        );
    }
    let indexed: Vec<u16> = g9n9n["indexedUsage"]
        .as_array()
        .expect("indexedUsage")
        .iter()
        .map(|value| value.as_u64().expect("usage") as u16)
        .collect();
    assert_eq!(indexed, INDEXED_USAGE.to_vec());

    for case in g9n9n["keysOfCases"].as_array().expect("keysOfCases") {
        let data = bytes(case["input"]["dataHex"].as_str().expect("dataHex"));
        let report_id = case["input"]["reportId"].as_u64().map(|value| value as u8);
        let actual: Vec<String> = keys_of(&data, report_id)
            .into_iter()
            .map(|key| key.as_str().to_string())
            .collect();
        let expected: Vec<String> = case["keys"]
            .as_array()
            .expect("keys")
            .iter()
            .map(|value| value.as_str().expect("key").to_string())
            .collect();
        assert_eq!(actual, expected, "keysOf case");
    }

    for case in g9n9n["edgesOfCases"].as_array().expect("edgesOfCases") {
        let previous: Vec<RemoteKey> = case["previous"]
            .as_array()
            .expect("previous")
            .iter()
            .map(|value| key_of(value.as_str().expect("key")))
            .collect();
        let next: Vec<RemoteKey> = case["next"]
            .as_array()
            .expect("next")
            .iter()
            .map(|value| key_of(value.as_str().expect("key")))
            .collect();
        let actual = edges_of(&previous, &next);
        let expected: Vec<KeyEdge> = case["edges"]
            .as_array()
            .expect("edges")
            .iter()
            .map(|edge| KeyEdge {
                key: key_of(edge["key"].as_str().expect("key")),
                kind: if edge["kind"] == "up" {
                    EdgeKind::Up
                } else {
                    EdgeKind::Down
                },
            })
            .collect();
        assert_eq!(actual, expected);
    }
}

#[test]
fn frame_classifier_cases_match_fixture() {
    let root = fixture();
    let classifier = &root["frameClassifier"];
    assert_eq!(
        classifier["maxControlBytes"]
            .as_u64()
            .expect("maxControlBytes") as usize,
        MAX_CONTROL_BYTES
    );
    for case in classifier["cases"].as_array().expect("cases") {
        let length = case["length"].as_u64().expect("length") as usize;
        let frame_size = case["frameSize"].as_u64().map(|value| value as usize);
        let data = vec![0u8; length];
        let actual = match classify_frame(&data, frame_size) {
            FrameKind::Unknown => "unknown",
            FrameKind::Control => "control",
            FrameKind::Audio => "audio",
        };
        assert_eq!(actual, case["expected"].as_str().expect("expected"));
    }
}

#[test]
fn device_assignment_cases_match_fixture() {
    let root = fixture();
    let assignment = &root["deviceAssignment"];
    for case in assignment["addressCases"].as_array().expect("addressCases") {
        let input = case["input"].as_str();
        let normalized = ime_remote::address::normalize_address(input);
        assert_eq!(
            normalized,
            case["normalized"].as_str().map(str::to_string),
            "address case {:?}",
            case["input"]
        );
    }
    for case in assignment["belongsCases"].as_array().expect("belongsCases") {
        let selected = case["selected"].as_str().expect("selected");
        let source = case["source"]
            .as_object()
            .map(|object| RemoteFrameSource::new(object["address"].as_str().expect("address")));
        let belongs = frame_belongs_to(selected, source.as_ref());
        assert_eq!(belongs, case["belongs"].as_bool().expect("belongs"));
    }
}
