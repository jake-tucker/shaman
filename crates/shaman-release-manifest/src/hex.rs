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
/// anything else, uppercase included. Usable where a constant is evaluated, so the embedded key table is read by it
/// as it compiles.
pub(crate) const fn decode<const N: usize>(text: &[u8]) -> Option<[u8; N]> {
    if text.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    let mut index = 0;
    while index < N {
        let (Some(high), Some(low)) = (digit(text[index * 2]), digit(text[index * 2 + 1])) else {
            return None;
        };
        out[index] = (high << 4) | low;
        index += 1;
    }
    Some(out)
}

/// Whether every byte of `text` is a lowercase hexadecimal digit.
pub(crate) const fn is_lowercase_hex(text: &[u8]) -> bool {
    let mut index = 0;
    while index < text.len() {
        if digit(text[index]).is_none() {
            return false;
        }
        index += 1;
    }
    true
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
        assert_eq!(decode::<4>(b"007fa5ff"), Some(bytes));
    }

    #[test]
    fn refuses_uppercase_odd_lengths_and_other_characters() {
        assert_eq!(decode::<2>(b"A5FF"), None);
        assert_eq!(decode::<2>(b"a5f"), None);
        assert_eq!(decode::<2>(b"a5ffff"), None);
        assert_eq!(decode::<2>(b"a5fg"), None);
    }
}
