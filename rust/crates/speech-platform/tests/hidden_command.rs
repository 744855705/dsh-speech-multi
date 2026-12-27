use std::process::Stdio;

use speech_platform::{hidden_command, hidden_tokio_command};

#[cfg(unix)]
fn std_command() -> std::process::Command {
    let mut command = hidden_command("sh");
    command.args(["-c", "printf hidden-stdout"]);
    command
}

#[cfg(windows)]
fn std_command() -> std::process::Command {
    let mut command = hidden_command("cmd.exe");
    command.args(["/C", "echo hidden-stdout"]);
    command
}

#[cfg(not(any(unix, windows)))]
fn std_command() -> std::process::Command {
    hidden_command("echo")
}

#[cfg(unix)]
fn tokio_command() -> tokio::process::Command {
    let mut command = hidden_tokio_command("sh");
    command.args(["-c", "printf hidden-tokio-stdout"]);
    command
}

#[cfg(windows)]
fn tokio_command() -> tokio::process::Command {
    let mut command = hidden_tokio_command("cmd.exe");
    command.args(["/C", "echo hidden-tokio-stdout"]);
    command
}

#[cfg(not(any(unix, windows)))]
fn tokio_command() -> tokio::process::Command {
    hidden_tokio_command("echo")
}

#[test]
fn hidden_command_runs_and_captures_stdout() {
    let output = std_command()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .expect("hidden_command should spawn");
    assert!(output.status.success());
    #[cfg(any(unix, windows))]
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "hidden-stdout"
    );
}

#[tokio::test]
async fn hidden_tokio_command_runs_and_captures_stdout() {
    let output = tokio_command()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .expect("hidden_tokio_command should spawn");
    assert!(output.status.success());
    #[cfg(any(unix, windows))]
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "hidden-tokio-stdout"
    );
}
