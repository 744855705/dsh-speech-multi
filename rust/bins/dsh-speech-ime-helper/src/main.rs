//! Entry point for the native dsh-speech-ime-helper binary.

use ime_helper::cli::{process_environment, run_cli};

#[tokio::main]
async fn main() {
    let environment = process_environment();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if let Err(error) = run_cli(&argv, &environment).await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
