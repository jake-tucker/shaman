//! Encode the complete copyable invite for either renderer (ADR-0118).
use qrcode::{EcLevel, QrCode, Version, bits::Bits};
/// Prefix of a version 2 Invite, encoded as an explicit 10-byte QR byte segment
/// ahead of its uppercase Base32 alphanumeric segment.
const INVITE_V2_PREFIX: &str = "shaman-v2-";

fn is_qr_alphanumeric(byte: u8) -> bool {
    matches!(
        byte,
        b'0'..=b'9'
            | b'A'..=b'Z'
            | b' '
            | b'$'
            | b'%'
            | b'*'
            | b'+'
            | b'-'
            | b'.'
            | b'/'
            | b':'
    )
}

pub fn encode_qr(invite: &str) -> Result<QrCode, String> {
    if let Some(payload) = invite.strip_prefix(INVITE_V2_PREFIX)
        && !payload.is_empty()
        && payload.bytes().all(is_qr_alphanumeric)
    {
        return (1..=40)
            .find_map(|version| {
                let mut bits = Bits::new(Version::Normal(version));
                bits.push_byte_data(INVITE_V2_PREFIX.as_bytes()).ok()?;
                bits.push_alphanumeric_data(payload.as_bytes()).ok()?;
                bits.push_terminator(EcLevel::L).ok()?;
                QrCode::with_bits(bits, EcLevel::L).ok()
            })
            .ok_or_else(|| "the invite cannot be drawn as a QR code: data too long".to_owned());
    }
    QrCode::with_error_correction_level(invite.as_bytes(), EcLevel::L)
        .map_err(|error| format!("the invite cannot be drawn as a QR code: {error}"))
}
