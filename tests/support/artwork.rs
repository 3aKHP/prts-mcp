//! Oversized fixtures remain otherwise valid, including their signature or JSON syntax.
pub fn oversized_png() -> Vec<u8> {
    let mut bytes = vec![0; 32 * 1024 * 1024 + 1];
    bytes[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    bytes
}

pub fn oversized_index(index: &serde_json::Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(index).unwrap();
    bytes.resize(64 * 1024 * 1024 + 1, b' ');
    bytes
}
