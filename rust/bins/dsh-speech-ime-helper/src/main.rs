//! Skeleton entry point for the dsh-speech-ime-helper binary.

/// Version banner printed by the placeholder binary.
pub fn banner() -> String {
    format!("{} {}", ime_helper::CRATE_NAME, ime_helper::CRATE_VERSION)
}

fn main() {
    println!("{}", banner());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_names_the_hosted_crate() {
        assert!(banner().starts_with("ime-helper "));
    }
}
