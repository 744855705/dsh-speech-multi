//! `dsh-speech-engine serve` entry.

use std::path::PathBuf;

use speech_engine::backend::{start_backend, BackendOptions};

/// Serve one provider backend until shutdown, idle exit or a signal.
pub async fn serve(data_root: PathBuf, provider_id: String) -> Result<(), String> {
    let Some(mut running) = start_backend(BackendOptions {
        data_root,
        provider_id,
    })
    .await?
    else {
        return Ok(());
    };
    let close = running.close_token();
    let mut wait_task = tokio::spawn(async move {
        running.wait().await;
    });
    tokio::select! {
        () = wait_for_signal() => {
            close.cancel();
            let _ = wait_task.await;
        }
        _ = &mut wait_task => {}
    }
    Ok(())
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
