//! Skeleton entry point for the dsh-speech-engine binary.

/// Version banner printed by the placeholder binary.
pub fn banner() -> String {
    format!(
        "{} {}",
        speech_engine::CRATE_NAME,
        speech_engine::CRATE_VERSION
    )
}

fn main() {
    println!("{}", banner());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_names_the_hosted_crate() {
        assert!(banner().starts_with("speech-engine "));
    }
}
