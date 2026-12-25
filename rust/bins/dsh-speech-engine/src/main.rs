//! Native speech inference engine CLI.

mod cli;
mod serve;
mod worker;

#[tokio::main]
async fn main() {
    if let Err(error) = cli::run().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
