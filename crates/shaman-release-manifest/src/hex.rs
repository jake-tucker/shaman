//! Lowercase hexadecimal, the only spelling a digest, a public key or a `key_id` takes here.

const DIGITS: &[u8; 16] = b"0123456789abcdef";

/// `bytes` as lowercase hexadecimal.
pub(crate) fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

/// The `N` bytes `text` spells in lowercase hexadecimal, or `None` where it is of another length or spells them in
/// anything else, uppercase included.
pub(crate) fn decode<const N: usize>(text: &str) -> Option<[u8; N]> {
    let text = text.as_bytes();
    if text.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (index, [high, low]) in text.as_chunks::<2>().0.iter().enumerate() {
        out[index] = (digit(*high)? << 4) | digit(*low)?;
    }
    Some(out)
}

/// The value of one lowercase hexadecimal digit, usable where a constant is evaluated.
pub(crate) const fn digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_lowercase() {
        let bytes = [0x00, 0x7f, 0xa5, 0xff];
        assert_eq!(encode(&bytes), "007fa5ff");
        assert_eq!(decode::<4>("007fa5ff"), Some(bytes));
    }

    #[test]
    fn refuses_uppercase_odd_lengths_and_other_characters() {
        assert_eq!(decode::<2>("A5FF"), None);
        assert_eq!(decode::<2>("a5f"), None);
        assert_eq!(decode::<2>("a5ffff"), None);
        assert_eq!(decode::<2>("a5fg"), None);
    }
}
