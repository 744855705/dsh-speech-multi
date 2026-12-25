//! Command-line parsing and dispatch for dsh-speech-engine.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};
use speech_engine::catalog::{
    catalog_json, find_provider_descriptor, provider_info, visible_providers, ResolvedProvider,
};
use speech_engine::local_inspect::inspect_provider_local;
use speech_engine::selection::{release_client_selection, switch_selection_with_pid};
use speech_protocol::PlatformId;

use crate::{serve, worker};

enum Command {
    Serve {
        data_root: String,
        provider: String,
    },
    Worker {
        payload: String,
    },
    Catalog {
        data_root: String,
        platform: Option<PlatformId>,
    },
    Inspect {
        data_root: String,
        provider: String,
    },
    Select {
        data_root: String,
        client_id: String,
        role: String,
        provider: String,
        pid: Option<u32>,
    },
    ReleaseSelection {
        data_root: String,
        client_id: String,
    },
    LocksList {
        data_root: String,
    },
    LocksClear {
        data_root: String,
        key: String,
    },
}

fn parse_flags(args: &[String], allowed: &[&str]) -> Result<BTreeMap<String, String>, String> {
    let mut values = BTreeMap::new();
    let mut index = 0usize;
    while index < args.len() {
        let flag = &args[index];
        if !flag.starts_with("--") || !allowed.contains(&flag.as_str()) {
            return Err(format!("unknown or invalid argument: {flag}"));
        }
        let value = args
            .get(index + 1)
            .ok_or_else(|| format!("missing value for {flag}"))?;
        if values.insert(flag.clone(), value.clone()).is_some() {
            return Err(format!("duplicate argument {flag}"));
        }
        index += 2;
    }
    Ok(values)
}

fn required(flags: &BTreeMap<String, String>, key: &str) -> Result<String, String> {
    flags
        .get(key)
        .cloned()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("missing required argument {key}"))
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    let Some(command) = args.first() else {
        return Err(String::from(
            "usage: dsh-speech-engine <serve|worker|catalog|inspect|select|release-selection|locks> ...",
        ));
    };
    let rest = &args[1..];
    match command.as_str() {
        "serve" => {
            let flags = parse_flags(rest, &["--data-root", "--provider"])?;
            Ok(Command::Serve {
                data_root: required(&flags, "--data-root")?,
                provider: required(&flags, "--provider")?,
            })
        }
        "worker" => {
            let flags = parse_flags(rest, &["--payload"])?;
            Ok(Command::Worker {
                payload: required(&flags, "--payload")?,
            })
        }
        "catalog" => {
            let flags = parse_flags(rest, &["--data-root", "--platform"])?;
            let platform = match flags.get("--platform").map(String::as_str) {
                None => None,
                Some("linux") => Some(PlatformId::Linux),
                Some("darwin") => Some(PlatformId::Darwin),
                Some("win32") => Some(PlatformId::Windows),
                Some(other) => return Err(format!("unknown platform: {other}")),
            };
            Ok(Command::Catalog {
                data_root: required(&flags, "--data-root")?,
                platform,
            })
        }
        "inspect" => {
            let flags = parse_flags(rest, &["--data-root", "--provider"])?;
            Ok(Command::Inspect {
                data_root: required(&flags, "--data-root")?,
                provider: required(&flags, "--provider")?,
            })
        }
        "select" => {
            let flags = parse_flags(
                rest,
                &[
                    "--data-root",
                    "--client-id",
                    "--role",
                    "--provider",
                    "--pid",
                ],
            )?;
            let role = required(&flags, "--role")?;
            if role != "plugin" && role != "ime" {
                return Err(format!("invalid role: {role}"));
            }
            let pid = match flags.get("--pid") {
                None => None,
                Some(text) => Some(
                    text.parse::<u32>()
                        .ok()
                        .filter(|value| *value > 0)
                        .ok_or_else(|| format!("invalid pid: {text}"))?,
                ),
            };
            Ok(Command::Select {
                data_root: required(&flags, "--data-root")?,
                client_id: required(&flags, "--client-id")?,
                role,
                provider: required(&flags, "--provider")?,
                pid,
            })
        }
        "release-selection" => {
            let flags = parse_flags(rest, &["--data-root", "--client-id"])?;
            Ok(Command::ReleaseSelection {
                data_root: required(&flags, "--data-root")?,
                client_id: required(&flags, "--client-id")?,
            })
        }
        "locks" => {
            let Some(subcommand) = rest.first() else {
                return Err(String::from(
                    "usage: dsh-speech-engine locks <list|clear> ...",
                ));
            };
            let flags_args = &rest[1..];
            match subcommand.as_str() {
                "list" => {
                    let flags = parse_flags(flags_args, &["--data-root"])?;
                    Ok(Command::LocksList {
                        data_root: required(&flags, "--data-root")?,
                    })
                }
                "clear" => {
                    let flags = parse_flags(flags_args, &["--data-root", "--key"])?;
                    Ok(Command::LocksClear {
                        data_root: required(&flags, "--data-root")?,
                        key: required(&flags, "--key")?,
                    })
                }
                other => Err(format!("unknown locks subcommand: {other}")),
            }
        }
        other => Err(format!("unknown command: {other}")),
    }
}

fn print_json(value: &Value) -> Result<(), String> {
    let text = serde_json::to_string(value).map_err(|error| error.to_string())?;
    println!("{text}");
    Ok(())
}

/// Run one CLI invocation.
pub async fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&args)? {
        Command::Serve {
            data_root,
            provider,
        } => serve::serve(data_root.into(), provider).await,
        Command::Worker { payload } => worker::run_worker(&payload).await,
        Command::Catalog {
            data_root,
            platform,
        } => {
            let host_facts = speech_engine::current_host_facts();
            let config = speech_engine::load_shared_config(Path::new(&data_root), &host_facts)
                .await
                .map_err(|error| error.to_string())?;
            let response = catalog_json(&host_facts, &config, platform);
            print_json(&response)
        }
        Command::Inspect {
            data_root,
            provider,
        } => {
            let host_facts = speech_engine::current_host_facts();
            let config = speech_engine::load_shared_config(Path::new(&data_root), &host_facts)
                .await
                .map_err(|error| error.to_string())?;
            let visible = visible_providers(&host_facts, &config);
            let resolved = visible
                .all
                .into_iter()
                .find(|item| item.descriptor.id == provider)
                .or_else(|| {
                    find_provider_descriptor(&provider).map(|descriptor| ResolvedProvider {
                        descriptor,
                        device: None,
                        capabilities: None,
                    })
                })
                .ok_or_else(|| format!("unknown provider: {provider}"))?;
            let state = inspect_provider_local(&resolved.descriptor, &config, &resolved);
            print_json(&state)
        }
        Command::Select {
            data_root,
            client_id,
            role,
            provider,
            pid,
        } => {
            let host_facts = speech_engine::current_host_facts();
            let config = speech_engine::load_shared_config(Path::new(&data_root), &host_facts)
                .await
                .map_err(|error| error.to_string())?;
            let visible = visible_providers(&host_facts, &config);
            let Some(resolved) = visible
                .all
                .iter()
                .find(|item| item.descriptor.id == provider)
            else {
                return print_json(&json!({
                    "ok": false,
                    "error": format!("speech-multi provider {provider} is not available on this host"),
                }));
            };
            let descriptor = &resolved.descriptor;
            let expected_gpu_bytes = match descriptor.kind.as_str() {
                "gpu" | "mimo" => descriptor.required_bytes.unwrap_or(0),
                "xasr" if descriptor.device == "gpu" => descriptor.required_bytes.unwrap_or(0),
                _ => 0,
            };
            let gpu = if expected_gpu_bytes > 0 {
                let capacity = resolved
                    .device
                    .as_ref()
                    .map(|device| device.vram_bytes)
                    .or(config.gpu_vram_override_bytes)
                    .unwrap_or(0);
                Some((expected_gpu_bytes, capacity))
            } else {
                None
            };
            let outcome = switch_selection_with_pid(
                Path::new(&data_root),
                &client_id,
                &role,
                &provider,
                expected_gpu_bytes,
                gpu,
                pid,
            )
            .await
            .map_err(|error| error.to_string())?;
            if outcome.ok {
                print_json(&json!({ "ok": true }))
            } else {
                print_json(&json!({
                    "ok": false,
                    "error": outcome.error.unwrap_or_else(|| String::from("selection failed")),
                }))
            }
        }
        Command::ReleaseSelection {
            data_root,
            client_id,
        } => {
            release_client_selection(Path::new(&data_root), &client_id)
                .await
                .map_err(|error| error.to_string())?;
            print_json(&json!({ "ok": true }))
        }
        Command::LocksList { data_root } => {
            let locks = speech_platform::list_prepare_locks(Path::new(&data_root))
                .await
                .map_err(|error| error.to_string())?;
            let items: Vec<Value> = locks
                .iter()
                .map(|view| {
                    json!({
                        "name": view.name,
                        "path": view.path,
                        "stale": view.stale,
                        "purpose": view.purpose,
                        "owner": view.owner,
                    })
                })
                .collect();
            print_json(&Value::Array(items))
        }
        Command::LocksClear { data_root, key } => {
            let removed = speech_platform::clear_prepare_lock(Path::new(&data_root), &key)
                .await
                .map_err(|error| error.to_string())?;
            print_json(&json!({ "ok": true, "removed": removed }))
        }
    }
}

/// Expose provider info builder to the binary for diagnostics/tests.
#[allow(dead_code)]
fn describe_provider(resolved: &ResolvedProvider) -> Value {
    provider_info(resolved)
}
