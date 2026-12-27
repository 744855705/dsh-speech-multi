//! Canonical spelling of a Bluetooth address.

/// Normalise a Bluetooth address to upper-case colon form.
pub fn normalize_address(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let hex: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_hexdigit())
        .map(|ch| ch.to_ascii_uppercase())
        .collect();
    if hex.len() != 12 {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut parts = Vec::with_capacity(6);
    for pair in bytes.chunks(2) {
        let mut piece = String::with_capacity(2);
        for byte in pair {
            piece.push(*byte as char);
        }
        parts.push(piece);
    }
    Some(parts.join(":"))
}
