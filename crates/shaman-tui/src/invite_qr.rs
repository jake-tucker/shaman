//! An Invite drawn as a QR code, for a phone to scan (issue #677, ADR-0118).
//!
//! For version 2 Invites (`shaman-v2-` followed by uppercase unpadded RFC 4648
//! Base32), the code uses two explicit QR segments — the 10-byte lowercase
//! prefix in byte mode and the uppercase payload in alphanumeric mode — in the
//! smallest fitting `EcLevel::L` symbol. This keeps the reference 110-byte
//! LAN + Relay Invite in QR 6-L (41 modules, 45 × 24 cells including the
//! caption row) so it fits an 80 × 24 terminal.
//!
//! Compact terminal rendering paints the upper module of each cell as the cell
//! background, draws `▄` in the lower module's colour when the two halves
//! differ, and draws a space when they match, padding an odd final row with
//! light. Colours are always fixed black and white in the 256-colour cube
//! ([`DARK`] and [`LIGHT`]), independent of theme, inside a margin of
//! [`MARGIN`] light modules on every edge.

use std::fmt::Write as _;

use qrcode::{Color, EcLevel, QrCode, Version, bits::Bits};

/// The light modules drawn around the code on every side. The standard asks for
/// four; two is what scanners need in practice, and keeps the code inside
/// terminals that would not fit four.
pub const MARGIN: usize = 2;

/// The 256-colour palette's black, `#000000`, in the colour cube no theme sets.
pub const DARK: u8 = 16;

/// The 256-colour palette's white, `#ffffff`, in the colour cube no theme sets.
pub const LIGHT: u8 = 231;

/// Prefix of a version 2 Invite, encoded as an explicit 10-byte QR byte segment
/// ahead of its uppercase Base32 alphanumeric segment.
const INVITE_V2_PREFIX: &str = "shaman-v2-";

/// One terminal cell of a Compact QR code.
///
/// The upper module is painted as `bg` (`DARK` or `LIGHT`), `fg` is the
/// opposite colour, and `glyph` is `' '` when upper and lower modules match or
/// `'▄'` when the lower module differs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QrCell {
    pub fg: u8,
    pub bg: u8,
    pub glyph: char,
}

/// An Invite encoded, its margin included, ready to be drawn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InviteQrCode {
    /// Modules on a side, the margin included.
    side: usize,
    /// Whether each module is dark, row by row.
    dark: Vec<bool>,
}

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

fn encode_qr(invite: &str) -> Result<QrCode, String> {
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

impl InviteQrCode {
    /// Encodes `invite` as it is, or says why it cannot be: only an Invite longer
    /// than the largest QR code holds.
    pub fn of(invite: &str) -> Result<Self, String> {
        let code = encode_qr(invite)?;
        let width = code.width();
        let side = width + 2 * MARGIN;
        let colors = code.into_colors();
        let dark = (0..side * side)
            .map(|index| {
                let (row, column) = (index / side, index % side);
                let inside = |at: usize| (MARGIN..MARGIN + width).contains(&at);
                inside(row)
                    && inside(column)
                    && colors[(row - MARGIN) * width + (column - MARGIN)] == Color::Dark
            })
            .collect();
        Ok(Self { side, dark })
    }

    /// The QR symbol's width in modules, excluding the light margin.
    pub fn modules(&self) -> usize {
        self.side - 2 * MARGIN
    }

    /// The character cells the code takes across.
    pub fn columns(&self) -> usize {
        self.side
    }

    /// The character cells the code takes down, two modules to each. An odd
    /// module left over is drawn above light.
    pub fn rows(&self) -> usize {
        self.side.div_ceil(2)
    }

    fn is_dark(&self, row: usize, column: usize) -> bool {
        row < self.side && self.dark[row * self.side + column]
    }

    /// The code as Compact terminal cells, one `Vec<QrCell>` per row of cells.
    ///
    /// Upper module is painted as cell background (`DARK` or `LIGHT`); when the
    /// lower module differs, `'▄'` is drawn in its colour; when equal, `' '` is
    /// drawn. Any odd final row is padded with light.
    pub fn compact_rows(&self) -> Vec<Vec<QrCell>> {
        (0..self.rows())
            .map(|row| {
                (0..self.side)
                    .map(|column| {
                        let upper = self.is_dark(2 * row, column);
                        let lower = self.is_dark(2 * row + 1, column);
                        let (fg, bg) = if upper { (LIGHT, DARK) } else { (DARK, LIGHT) };
                        let glyph = if upper == lower { ' ' } else { '▄' };
                        QrCell { fg, bg, glyph }
                    })
                    .collect()
            })
            .collect()
    }

    /// [`Self::compact_rows`] encoded as ANSI lines with fixed 256-colour black
    /// and white escapes and a reset at the end of each line.
    pub fn compact_ansi_lines(&self) -> Vec<String> {
        self.compact_rows()
            .into_iter()
            .map(|row| {
                let mut line = String::new();
                let mut last: Option<(u8, u8)> = None;
                for cell in row {
                    if last != Some((cell.fg, cell.bg)) {
                        let _ = write!(line, "\x1b[38;5;{};48;5;{}m", cell.fg, cell.bg);
                        last = Some((cell.fg, cell.bg));
                    }
                    line.push(cell.glyph);
                }
                line.push_str("\x1b[0m");
                line
            })
            .collect()
    }

    /// The code as text, one line per row of cells. Draw the characters
    /// in black on a white background so a scanner can read the code.
    pub fn lines(&self) -> Vec<String> {
        (0..self.rows())
            .map(|row| {
                (0..self.side)
                    .map(|column| {
                        match (
                            self.is_dark(2 * row, column),
                            self.is_dark(2 * row + 1, column),
                        ) {
                            (true, true) => '█',
                            (true, false) => '▀',
                            (false, true) => '▄',
                            (false, false) => ' ',
                        }
                    })
                    .collect()
            })
            .collect()
    }

    /// [`Self::lines`] with ANSI escapes for black on white and a reset
    /// at the end of each line.
    pub fn ansi_lines(&self) -> Vec<String> {
        self.lines()
            .into_iter()
            .map(|line| format!("\x1b[38;5;{DARK};48;5;{LIGHT}m{line}\x1b[0m"))
            .collect()
    }
}

/// What the tests of a drawn code share with `tests/`: an Invite as a Server
/// issues one, and a reader of a drawn code.
#[cfg(test)]
#[path = "../../../tests/support/qr_code.rs"]
pub(crate) mod reading;

#[cfg(test)]
mod tests {
    use super::{
        reading::{
            LONG_INVITE as INVITE, SYNTHETIC_V2_LAN_ONLY, SYNTHETIC_V2_LAN_RELAY,
            SYNTHETIC_V2_MULTI_ADDRESS, parse_compact_ansi_lines, read_back, read_back_compact,
        },
        *,
    };
    use shaman_pairing::invite_v2::{
        IdentityPin, InviteToken, InviteV2, encode_invite_v2, encode_invite_v2_binary,
        parse_invite_v2,
    };
    use shaman_protocol::Way;

    /// An Invite offering `ways`, shaped as a Server issues one (`shaman-v2-`):
    /// a 32-byte identity pin and a 32-byte token.
    fn an_invite(ways: &[&str]) -> String {
        let invite = InviteV2 {
            ways: ways
                .iter()
                .map(|way| match way.parse() {
                    Ok(address) => Way::Direct(address),
                    Err(_) => Way::Relay((*way).to_owned()),
                })
                .collect(),
            serving_pin: IdentityPin::from_bytes([0xa5_u8; 32]),
            token: InviteToken::from_bytes([0x5a_u8; 32]),
            hostname: "jakes-macbook-pro".to_owned(),
        };
        encode_invite_v2(&invite).unwrap().to_string()
    }

    fn synthetic_v2_overflow() -> InviteV2 {
        let base = parse_invite_v2(SYNTHETIC_V2_MULTI_ADDRESS).unwrap();
        let mut ways = base.ways;
        for n in 1..=15 {
            ways.push(Way::Relay(format!(
                "https://relay{n}.example.com/{}",
                "x".repeat(200)
            )));
        }
        InviteV2 {
            serving_pin: base.serving_pin,
            token: base.token,
            hostname: base.hostname,
            ways,
        }
    }

    /// Simulates macOS Terminal's 14 × 30 px cell grid with a 24 px tall glyph
    /// (leaving horizontal line-spacing seams above/below glyphs) and decodes
    /// after 4 × 4 averaging, matching the prototype's physical-failure check.
    fn decodes_with_simulated_glyph_gaps(code: &InviteQrCode, expected: &str) -> bool {
        let rows = code.compact_rows();
        let sample = |x: usize, y: usize| {
            let cell = rows[y / 30][x / 14];
            let ink = match cell.glyph {
                '▄' => (17..29).contains(&(y % 30)),
                _ => false,
            };
            let dark_bg = cell.bg == DARK;
            if dark_bg ^ ink { 0 } else { 255 }
        };
        const SCALE: usize = 4;
        let mut image = rqrr::PreparedImage::prepare_from_greyscale(
            rows[0].len() * 14 / SCALE,
            rows.len() * 30 / SCALE,
            |x, y| {
                let mut sum = 0;
                for dx in 0..SCALE {
                    for dy in 0..SCALE {
                        sum += sample(x * SCALE + dx, y * SCALE + dy);
                    }
                }
                (sum / (SCALE * SCALE)) as u8
            },
        );
        image
            .detect_grids()
            .iter()
            .any(|grid| grid.decode().is_ok_and(|(_, text)| text == expected))
    }

    /// The three confirmed synthetic v2 fixtures from the physical iPhone trial
    /// (#1127) must match `encode_invite_v2` byte-for-byte, fit exact L2
    /// module and cell dimensions, obey every Compact cell invariant, and
    /// round-trip through software and simulated-gap decoding.
    #[test]
    fn v2_synthetic_fixtures_match_exact_strings_dimensions_glyphs_and_decode() {
        let parsed_ref = parse_invite_v2(SYNTHETIC_V2_LAN_RELAY).unwrap();
        let pin = parsed_ref.serving_pin;
        let token = parsed_ref.token.clone();

        let cases = [
            (
                "LAN + relay",
                InviteV2 {
                    serving_pin: pin,
                    token: token.clone(),
                    hostname: "office-workstation".to_owned(),
                    ways: vec![
                        Way::Direct("192.168.1.20:7777".parse().unwrap()),
                        Way::Relay("https://relay.example.com".to_owned()),
                    ],
                },
                SYNTHETIC_V2_LAN_RELAY,
                110_usize,
                186_usize,
                41_usize,
                (45_usize, 24_usize),
            ),
            (
                "LAN only",
                InviteV2 {
                    serving_pin: pin,
                    token: token.clone(),
                    hostname: "desk".to_owned(),
                    ways: vec![Way::Direct("192.168.1.20:7777".parse().unwrap())],
                },
                SYNTHETIC_V2_LAN_ONLY,
                77,
                134,
                37,
                (41, 22),
            ),
            (
                "Multi-address",
                InviteV2 {
                    serving_pin: pin,
                    token,
                    hostname: "office-workstation".to_owned(),
                    ways: vec![
                        Way::Direct("192.168.1.20:7777".parse().unwrap()),
                        Way::Direct("100.101.102.103:7777".parse().unwrap()),
                        Way::Direct("10.0.0.8:7777".parse().unwrap()),
                        Way::Direct("[fd7a:115c:a1e0::1234:5678]:7777".parse().unwrap()),
                        Way::Relay("https://relay.example.com".to_owned()),
                    ],
                },
                SYNTHETIC_V2_MULTI_ADDRESS,
                146,
                244,
                49,
                (53, 28),
            ),
        ];

        for (
            name,
            invite,
            expected_text,
            expected_bytes,
            expected_chars,
            expected_modules,
            (cols, rows_with_caption),
        ) in cases
        {
            let binary = encode_invite_v2_binary(&invite).unwrap();
            assert_eq!(binary.len(), expected_bytes, "{name}: binary byte count");
            let encoded = encode_invite_v2(&invite).unwrap();
            assert_eq!(encoded.0, expected_text, "{name}: exact synthetic string");
            assert_eq!(encoded.0.len(), expected_chars, "{name}: character count");

            let code = InviteQrCode::of(&encoded.0).unwrap();
            assert_eq!(code.modules(), expected_modules, "{name}: QR modules");
            assert_eq!(code.columns(), cols, "{name}: columns");
            assert_eq!(
                code.rows() + 1,
                rows_with_caption,
                "{name}: rows including caption"
            );

            let compact = code.compact_rows();
            assert_eq!(compact.len(), code.rows(), "{name}: compact row count");
            // Two-module light margin on top, bottom, left, right, and final odd
            // module row padded light.
            assert!(
                compact[0].iter().all(|cell| *cell
                    == QrCell {
                        fg: DARK,
                        bg: LIGHT,
                        glyph: ' '
                    }),
                "{name}: top 2-module light margin"
            );
            assert!(
                compact.last().unwrap().iter().all(|cell| *cell
                    == QrCell {
                        fg: DARK,
                        bg: LIGHT,
                        glyph: ' '
                    }),
                "{name}: bottom margin and light padding on odd last row"
            );
            for (row_idx, row) in compact.iter().enumerate() {
                assert_eq!(row.len(), cols, "{name}: row {row_idx} width");
                for &margin_cell in [&row[0], &row[1], &row[cols - 2], &row[cols - 1]] {
                    assert_eq!(
                        margin_cell,
                        QrCell {
                            fg: DARK,
                            bg: LIGHT,
                            glyph: ' ',
                        },
                        "{name}: 2-module light side margin on row {row_idx}"
                    );
                }
                for cell in row {
                    assert!(
                        matches!(cell.glyph, ' ' | '▄'),
                        "{name}: Compact must only draw space or lower half block, got {:?}",
                        cell.glyph
                    );
                    assert!(
                        (cell.fg == DARK && cell.bg == LIGHT)
                            || (cell.fg == LIGHT && cell.bg == DARK),
                        "{name}: fixed black/white palette, got {cell:?}"
                    );
                }
            }

            let tuples: Vec<Vec<(u8, u8, char)>> = compact
                .iter()
                .map(|row| row.iter().map(|c| (c.fg, c.bg, c.glyph)).collect())
                .collect();
            assert_eq!(
                read_back_compact(&tuples).as_deref(),
                Some(expected_text),
                "{name}: Compact cell round-trip decode"
            );

            let ansi = code.compact_ansi_lines();
            let parsed_ansi = parse_compact_ansi_lines(&ansi)
                .unwrap_or_else(|| panic!("{name}: valid Compact ANSI"));
            assert_eq!(parsed_ansi, tuples, "{name}: ANSI matches Compact cells");
            assert_eq!(
                read_back_compact(&parsed_ansi).as_deref(),
                Some(expected_text),
                "{name}: Compact ANSI round-trip decode"
            );
            assert!(
                decodes_with_simulated_glyph_gaps(&code, expected_text),
                "{name}: Compact decodes under simulated terminal glyph gaps"
            );
        }
    }

    /// Explicit byte + alphanumeric segments always fit 110-byte v2 invites in
    /// QR 6-L (41 modules, 45 × 24 cells with caption), whereas pure byte mode
    /// cannot fit QR 6-L (134-byte capacity < 186 chars) and automatic
    /// segmentation spills to QR 7-L (45 modules, 49 × 26 cells) on payloads
    /// with digit runs (decision #1114).
    #[test]
    fn explicit_segments_fit_reference_v2_invite_in_qr_6_l() {
        let mut byte_only = Bits::new(Version::Normal(6));
        let byte_only_fits = byte_only
            .push_byte_data(SYNTHETIC_V2_LAN_RELAY.as_bytes())
            .and_then(|()| byte_only.push_terminator(EcLevel::L))
            .is_ok();
        assert!(
            !byte_only_fits,
            "pure byte mode cannot fit 186 bytes into QR 6-L"
        );

        let segmented = InviteQrCode::of(SYNTHETIC_V2_LAN_RELAY).unwrap();
        assert_eq!(segmented.modules(), 41, "explicit segments fit QR 6-L");
        assert_eq!((segmented.columns(), segmented.rows() + 1), (45, 24));

        // Automatic segmentation splits numeric runs into extra segments and
        // overflows QR 6-L on some 110-byte invites; explicit segments must
        // keep every one of them at 41 modules (45 × 24).
        let mut auto_spilled = false;
        for seed in 0u8..100 {
            let mut pin = [0u8; 32];
            let mut token = [0u8; 32];
            for (i, byte) in pin.iter_mut().enumerate() {
                *byte = seed
                    .wrapping_mul(31)
                    .wrapping_add((i as u8).wrapping_mul(17));
            }
            for (i, byte) in token.iter_mut().enumerate() {
                *byte = seed
                    .wrapping_mul(43)
                    .wrapping_add((i as u8).wrapping_mul(29))
                    ^ 0xD5;
            }
            let invite = encode_invite_v2(&InviteV2 {
                serving_pin: IdentityPin::from_bytes(pin),
                token: InviteToken::from_bytes(token),
                hostname: "office-workstation".to_owned(),
                ways: vec![
                    Way::Direct("192.168.1.20:7777".parse().unwrap()),
                    Way::Relay("https://relay.example.com".to_owned()),
                ],
            })
            .unwrap();
            let auto =
                QrCode::with_error_correction_level(invite.0.as_bytes(), EcLevel::L).unwrap();
            if auto.width() > 41 {
                auto_spilled = true;
            }
            let explicit = InviteQrCode::of(&invite.0).unwrap();
            assert_eq!(
                (explicit.modules(), explicit.columns(), explicit.rows() + 1),
                (41, 45, 24),
                "seed {seed} must stay in QR 6-L"
            );
        }
        assert!(
            auto_spilled,
            "expected automatic segmentation to spill past QR 6-L on at least one 110-byte sample"
        );
    }

    /// Compact rendering must paint all four `(upper, lower)` module
    /// combinations accurately and pad an odd final dark row with light.
    #[test]
    fn compact_cell_mapping_covers_all_four_half_combinations_and_odd_row_padding() {
        // 3 × 3 synthetic grid:
        // row 0: D, D, L
        // row 1: D, L, D
        // row 2: D, L, L  (odd final row; paired with implicit light row 3)
        let grid = InviteQrCode {
            side: 3,
            dark: vec![
                true, true, false, // row 0
                true, false, true, // row 1
                true, false, false, // row 2
            ],
        };
        let rows = grid.compact_rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            vec![
                QrCell {
                    fg: LIGHT,
                    bg: DARK,
                    glyph: ' '
                }, // (D, D)
                QrCell {
                    fg: LIGHT,
                    bg: DARK,
                    glyph: '▄'
                }, // (D, L)
                QrCell {
                    fg: DARK,
                    bg: LIGHT,
                    glyph: '▄'
                }, // (L, D)
            ]
        );
        assert_eq!(
            rows[1],
            vec![
                QrCell {
                    fg: LIGHT,
                    bg: DARK,
                    glyph: '▄'
                }, // (D, padded L)
                QrCell {
                    fg: DARK,
                    bg: LIGHT,
                    glyph: ' '
                }, // (L, padded L)
                QrCell {
                    fg: DARK,
                    bg: LIGHT,
                    glyph: ' '
                }, // (L, padded L)
            ]
        );
    }

    /// A valid v2 Invite above QR 40-L capacity (3,467 binary bytes / 5,558
    /// characters) encodes cleanly in the v2 codec and reports an error from
    /// `InviteQrCode::of` so the UI offers copy fallback.
    #[test]
    fn v2_invite_above_qr_capacity_reports_undrawable_while_remaining_valid() {
        let overflow = synthetic_v2_overflow();
        let binary = encode_invite_v2_binary(&overflow).unwrap();
        assert_eq!(binary.len(), 3467);
        let encoded = encode_invite_v2(&overflow).unwrap();
        assert_eq!(encoded.0.len(), 5558);
        assert_eq!(parse_invite_v2(&encoded.0).unwrap(), overflow);

        let error = InviteQrCode::of(&encoded.0).unwrap_err();
        assert!(error.contains("cannot be drawn as a QR code"), "{error}");
    }

    /// Random v2 invites of the reference 110-byte size always fit QR 6-L
    /// (45 × 24 with caption) and round-trip cleanly with explicit segments.
    #[test]
    fn every_110_byte_v2_invite_fits_45_by_24_with_explicit_segments() {
        for seed in 0u8..32 {
            let invite = InviteV2 {
                serving_pin: IdentityPin::from_bytes([seed; 32]),
                token: InviteToken::from_bytes([seed.wrapping_mul(7).wrapping_add(13); 32]),
                hostname: "office-workstation".to_owned(),
                ways: vec![
                    Way::Direct("192.168.1.20:7777".parse().unwrap()),
                    Way::Relay("https://relay.example.com".to_owned()),
                ],
            };
            let text = encode_invite_v2(&invite).unwrap();
            assert_eq!(text.0.len(), 186);
            let code = InviteQrCode::of(&text.0).unwrap();
            assert_eq!((code.columns(), code.rows() + 1), (45, 24));
            let tuples: Vec<Vec<(u8, u8, char)>> = code
                .compact_rows()
                .iter()
                .map(|row| row.iter().map(|c| (c.fg, c.bg, c.glyph)).collect())
                .collect();
            assert_eq!(read_back_compact(&tuples).as_deref(), Some(text.0.as_str()));
        }
    }

    /// A staged Phase 1 v2 Invite carrying automatic, manual, configured/invite-only
    /// UTF-8 hostnames, dual-port records, Relay, and WSL scans back from the
    /// rendered QR code to byte-for-byte identical text as copy and paste (#1172).
    #[test]
    fn staged_v2_invite_qr_scan_matches_copied_and_pasted_bytes_identically() {
        use std::num::NonZeroU16;

        use shaman_pairing::{
            DirectHostname, DirectHostnameEndpoint, DirectIpEndpoint, DirectPorts,
            HostnameProvenance, IpProvenance, StagedDirectWay, StagedWay,
            invite_v2::{StagedInviteV2, encode_staged_invite_v2, parse_staged_user_invite_v2},
        };

        let invite = StagedInviteV2 {
            serving_pin: IdentityPin::from_bytes([0x3A; 32]),
            token: InviteToken::from_bytes([0xC5; 32]),
            hostname: "office-workstation".to_owned(),
            ways: vec![
                StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                    ip: "192.0.2.10".parse().unwrap(),
                    ports: DirectPorts::tcp_only(NonZeroU16::new(7777).unwrap()),
                    provenance: IpProvenance::Automatic,
                })),
                StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
                    host: DirectHostname::parse_exact("Büro.Example").unwrap(),
                    ports: DirectPorts::tcp_only(NonZeroU16::new(7777).unwrap()),
                    provenance: HostnameProvenance::Persistent,
                    follows_listener: false,
                })),
                StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                    ip: "192.0.2.10".parse().unwrap(),
                    ports: DirectPorts::tcp_only(NonZeroU16::new(7777).unwrap()),
                    provenance: IpProvenance::Manual,
                })),
                StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
                    host: DirectHostname::parse_exact("Workstation.Local.").unwrap(),
                    ports: DirectPorts::dual(
                        NonZeroU16::new(443).unwrap(),
                        NonZeroU16::new(443).unwrap(),
                    ),
                    provenance: HostnameProvenance::InviteOnly,
                    follows_listener: false,
                })),
                StagedWay::Relay("https://relay.example.com".to_owned()),
                StagedWay::Wsl { port: 4096 },
            ],
        };

        let copied = encode_staged_invite_v2(&invite).unwrap();
        let code = InviteQrCode::of(&copied.0).unwrap();
        let tuples: Vec<Vec<(u8, u8, char)>> = code
            .compact_rows()
            .iter()
            .map(|row| row.iter().map(|c| (c.fg, c.bg, c.glyph)).collect())
            .collect();
        let scanned = read_back_compact(&tuples).expect("QR scanner reads staged v2 invite");
        assert_eq!(
            scanned, copied.0,
            "QR scan must recover exact identical bytes as copied string"
        );
        assert_eq!(
            parse_staged_user_invite_v2(&format!(" {scanned}\n")).unwrap(),
            invite,
            "pasted and scanned bytes decode identically"
        );
    }

    /// The sizes "How a phone pairs" (#638) estimated hold for Invites shaped as
    /// a Server issues them, and each reads back.
    #[test]
    fn invites_as_issued_fit_the_sizes_estimated_and_read_back() {
        for (ways, (columns, rows)) in [
            (vec!["192.168.1.20:7777"], (69, 35)),
            (
                vec![
                    "192.168.1.20:7777",
                    "100.101.102.103:7777",
                    "https://relay.example.com",
                ],
                (77, 39),
            ),
            (
                vec![
                    "192.168.1.20:7777",
                    "100.101.102.103:7777",
                    "10.0.0.8:7777",
                    "[fd7a:115c:a1e0::1234:5678]:7777",
                    "https://relay.example.com",
                ],
                (85, 43),
            ),
        ] {
            let invite = an_invite(&ways);
            let code = InviteQrCode::of(&invite).unwrap();
            assert!(
                code.columns() <= columns && code.rows() <= rows,
                "{ways:?}: {} by {}",
                code.columns(),
                code.rows()
            );
            assert_eq!(read_back(&code.lines()).as_deref(), Some(invite.as_str()));
        }
    }

    #[test]
    fn the_code_has_its_margin_and_two_modules_to_a_row_of_cells() {
        let code = InviteQrCode::of(INVITE).unwrap();
        let lines = code.lines();
        assert_eq!(lines.len(), code.rows());
        assert_eq!(code.rows(), code.columns().div_ceil(2));
        for line in &lines {
            assert_eq!(line.chars().count(), code.columns());
            assert!(line.starts_with("  ") && line.ends_with("  "), "{line:?}");
        }
        assert!(lines[0].trim().is_empty(), "the top margin is a whole row");
        assert!(
            lines[1].starts_with("  ▄") || lines[1].starts_with("  █"),
            "{:?}",
            lines[1]
        );
    }

    #[test]
    fn the_code_is_at_the_lowest_error_correction_level() {
        let code = QrCode::with_error_correction_level(INVITE.as_bytes(), EcLevel::L).unwrap();
        assert_eq!(code.error_correction_level(), EcLevel::L);
        assert_eq!(
            InviteQrCode::of(INVITE).unwrap().columns(),
            code.width() + 2 * MARGIN
        );
    }

    #[test]
    fn a_drawn_code_reads_back_to_the_invite() {
        let code = InviteQrCode::of(INVITE).unwrap();
        assert_eq!(read_back(&code.lines()).as_deref(), Some(INVITE));
    }

    #[test]
    fn each_line_is_drawn_dark_on_light_and_leaves_no_colour_behind() {
        for line in InviteQrCode::of(INVITE).unwrap().ansi_lines() {
            assert!(line.starts_with("\x1b[38;5;16;48;5;231m"), "{line:?}");
            assert!(line.ends_with("\x1b[0m"), "{line:?}");
        }
    }

    #[test]
    fn an_invite_too_long_for_any_code_says_so() {
        let error = InviteQrCode::of(&"x".repeat(4000)).unwrap_err();
        assert!(error.contains("cannot be drawn as a QR code"), "{error}");
    }
}
