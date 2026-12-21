//! Truncated SHA-1 hex, the form used for conversation hashes and the model stamp.
use sha1::{Digest, Sha1};

pub fn sha1_hex(text: &str, chars: usize) -> String {
    let hex: String = Sha1::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    hex[..chars.min(hex.len())].to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn known_digest() {
        assert_eq!(super::sha1_hex("abc", 40), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(super::sha1_hex("abc", 8), "a9993e36");
    }
}
