//! Run one user-configured shell command without waiting for it to finish.

/// Run one locally saved command string.
pub async fn run_shell_command(command: &str) -> Result<(), String> {
    let mut builder = if cfg!(windows) {
        let mut builder = speech_platform::hidden_tokio_command("cmd.exe");
        builder.arg("/C").arg(command);
        builder
    } else {
        let mut builder = speech_platform::hidden_tokio_command("/bin/sh");
        builder.arg("-c").arg(command);
        builder
    };
    builder
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = builder
        .spawn()
        .map_err(|error| format!("cannot start command: {error}"))?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}
