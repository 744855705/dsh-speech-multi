use std::path::PathBuf;

use serde_json::Value;
use speech_protocol::{
    decode_messages, encode_message, engine_endpoint, DecodedMessages, EngineEvent, EngineRequest,
    EngineResponse, HelloResult, PlatformId, StatusResult, TranscribeResult,
    ENGINE_PROTOCOL_VERSION,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn fixture() -> Result<Value, Box<dyn std::error::Error>> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/protocol_and_state.json");
    let text = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str(&text)?)
}

#[test]
fn endpoint_matches_golden_fixture() -> TestResult {
    let fixture = fixture()?;
    assert_eq!(
        u64::from(ENGINE_PROTOCOL_VERSION),
        fixture["engineProtocolVersion"]
            .as_u64()
            .ok_or("engineProtocolVersion")?
    );
    let cases = fixture["endpoints"].as_array().ok_or("endpoints")?;
    assert!(!cases.is_empty());
    for case in cases {
        let data_root = case["dataRoot"].as_str().ok_or("dataRoot")?;
        let provider_id = case["providerId"].as_str().ok_or("providerId")?;
        let platform_name = case["platform"].as_str().ok_or("platform")?;
        let platform: PlatformId = platform_name.parse()?;
        let endpoint = engine_endpoint(data_root, provider_id, platform);
        let actual = serde_json::to_value(&endpoint)?;
        assert_eq!(
            &actual, &case["endpoint"],
            "endpoint mismatch for {provider_id}"
        );
    }
    Ok(())
}

#[test]
fn messages_roundtrip_matches_golden_fixture() -> TestResult {
    let fixture = fixture()?;
    let messages = fixture["messages"].as_object().ok_or("messages")?;
    assert_eq!(messages.len(), 14);
    for (name, sample) in messages {
        let value = &sample["value"];
        let encoded_line = sample["encodedLine"].as_str().ok_or("encodedLine")?;
        let canonical = sample["canonicalJson"].as_str().ok_or("canonicalJson")?;
        let canonical_value: Value = serde_json::from_str(canonical)?;
        assert_eq!(&canonical_value, value, "canonical mismatch for {name}");
        let typed_line = match name.as_str() {
            "hello" | "status" | "prepare" | "cancel" | "unload" | "subscribe" | "shutdown"
            | "transcribe" => {
                let request: EngineRequest = serde_json::from_value(value.clone())?;
                encode_message(&request)?
            }
            "responseOk" | "responseError" => {
                let response: EngineResponse = serde_json::from_value(value.clone())?;
                encode_message(&response)?
            }
            "eventState" => {
                let event: EngineEvent = serde_json::from_value(value.clone())?;
                encode_message(&event)?
            }
            "helloResult" => {
                let result: HelloResult = serde_json::from_value(value.clone())?;
                encode_message(&result)?
            }
            "statusResult" => {
                let result: StatusResult = serde_json::from_value(value.clone())?;
                encode_message(&result)?
            }
            "transcribeResult" => {
                let result: TranscribeResult = serde_json::from_value(value.clone())?;
                encode_message(&result)?
            }
            other => return Err(format!("unexpected message sample {other}").into()),
        };
        assert_eq!(typed_line, encoded_line, "typed encode mismatch for {name}");
        let decoded: DecodedMessages<Value> = decode_messages(encoded_line)?;
        assert_eq!(
            &Value::Array(decoded.messages),
            &sample["decodedMessages"],
            "decoded fixture mismatch for {name}"
        );
        assert_eq!(decoded.rest, sample["rest"].as_str().unwrap_or(""));
    }
    Ok(())
}

#[test]
fn stream_decoding_matches_golden_fixture() -> TestResult {
    let fixture = fixture()?;
    let stream = &fixture["stream"];
    let joined = stream["joined"].as_str().ok_or("joined")?;
    let splits = stream["splits"].as_array().ok_or("splits")?;
    for case in splits {
        let split = case["split"].as_u64().ok_or("split")?;
        let units: Vec<u16> = joined.encode_utf16().take(split as usize).collect();
        let prefix = String::from_utf16(&units)?;
        let decoded: DecodedMessages<Value> = decode_messages(&prefix)?;
        assert_eq!(
            &Value::Array(decoded.messages),
            &case["messages"],
            "messages mismatch at split {split}"
        );
        assert_eq!(
            decoded.rest,
            case["rest"].as_str().unwrap_or(""),
            "rest mismatch at split {split}"
        );
    }
    let full: DecodedMessages<Value> = decode_messages(joined)?;
    assert_eq!(&Value::Array(full.messages), &stream["full"]["messages"]);
    assert_eq!(full.rest, stream["full"]["rest"].as_str().unwrap_or(""));
    let empty: DecodedMessages<Value> = decode_messages("\n\n\n")?;
    assert!(empty.messages.is_empty());
    assert_eq!(empty.rest, "");
    Ok(())
}

#[test]
fn malformed_lines_and_partial_buffers_behave() -> TestResult {
    assert!(decode_messages::<Value>("{not json}\n").is_err());
    assert!(decode_messages::<Value>("\n{bad}\n").is_err());
    let partial: DecodedMessages<Value> = decode_messages("{\"type\":\"status\",\"id\":2}")?;
    assert!(partial.messages.is_empty());
    assert_eq!(partial.rest, "{\"type\":\"status\",\"id\":2}");
    let mixed: DecodedMessages<Value> =
        decode_messages("\n  {\"type\":\"status\",\"id\":2}  \n\n{\"partial\":1")?;
    assert_eq!(mixed.messages.len(), 1);
    assert_eq!(mixed.messages[0]["id"], 2);
    assert_eq!(mixed.rest, "{\"partial\":1");
    let bad_response: Result<EngineResponse, _> =
        serde_json::from_str("{\"type\":\"response\",\"id\":1,\"ok\":false}");
    assert!(bad_response.is_err());
    Ok(())
}
