//! What the tests of an Invite's QR code share, wherever they draw it: an Invite
//! shaped as a Server issues one, and a reader that reads a drawn code back as a
//! phone's scanner would. The terminal client, CLI and integration tests share this fixture.

/// An Invite shaped as a Server issues one offering one LAN address: its
/// identity key is a P-256 public key's 91 bytes, and its token 32. Its code is
/// the smallest a real one has.
#[allow(dead_code)]
pub const LONG_INVITE: &str = "shaman-v1-eyJ3IjpbeyJkaXJlY3QiOiIxOTIuMTY4LjEuMjA6Nzc3NyJ9XSwiayI6IkFBRUNBd1FGQm\
     djSUNRb0xEQTBPRHhBUkVoTVVGUllYR0JrYUd4d2RIaDhnSVNJakpDVW1KeWdwS2lzc0xTNHZNREV5TX\
     pRMU5qYzRPVG83UEQwLVAwQkJRa05FUlVaSFNFbEtTMHhOVGs5UVVWSlRWRlZXVjFoWldnIiwidCI6Il\
     pHVm1aMmhwYW10c2JXNXZjSEZ5YzNSMWRuZDRlWHA3ZkgxLWY0Q0Jnb00iLCJoIjoid29ya3N0YXRpb2\
     4ifQ";

/// Confirmed deterministic synthetic v2 Invite fixture 1 (`LAN + relay`):
/// `office-workstation`, `192.168.1.20:7777`, `https://relay.example.com`
/// (110 binary bytes, 186 text characters, QR 6-L = 41 modules, 45 × 24 cells with caption).
/// Uses public dummy bytes (`blake3("fake fingerprint")` / `blake3("fake token")`).
#[allow(dead_code)]
pub const SYNTHETIC_V2_LAN_RELAY: &str = "shaman-v2-TTLFK3N4MCTRBU3YUMAR2AOX5UKXS4CXIK6ODXE5VKWHTX7AA2YFUBFPWBZ5DMKU6RDSP4WOZJ3NOTTH5MMUBOVQTXMVBCAG52SGJGASN5TGM2LDMUWXO33SNNZXIYLUNFXW4AIGYCUACFA6MEBRC4TFNRQXSLTFPBQW24DMMUXGG33N";

/// Confirmed deterministic synthetic v2 Invite fixture 2 (`LAN only`):
/// `desk`, `192.168.1.20:7777`
/// (77 binary bytes, 134 text characters, QR 5-L = 37 modules, 41 × 22 cells with caption).
/// Uses public dummy bytes (`blake3("fake fingerprint")` / `blake3("fake token")`).
#[allow(dead_code)]
pub const SYNTHETIC_V2_LAN_ONLY: &str = "shaman-v2-TTLFK3N4MCTRBU3YUMAR2AOX5UKXS4CXIK6ODXE5VKWHTX7AA2YFUBFPWBZ5DMKU6RDSP4WOZJ3NOTTH5MMUBOVQTXMVBCAG52SGJGAEMRSXG2YBA3AKQAIUDZQQ";

/// Confirmed deterministic synthetic v2 Invite fixture 3 (`Multi-address`):
/// `office-workstation`, `192.168.1.20:7777`, `100.101.102.103:7777`,
/// `10.0.0.8:7777`, `[fd7a:115c:a1e0::1234:5678]:7777`, `https://relay.example.com`
/// (146 binary bytes, 244 text characters, QR 8-L = 49 modules, 53 × 28 cells with caption).
/// Uses public dummy bytes (`blake3("fake fingerprint")` / `blake3("fake token")`).
#[allow(dead_code)]
pub const SYNTHETIC_V2_MULTI_ADDRESS: &str = "shaman-v2-TTLFK3N4MCTRBU3YUMAR2AOX5UKXS4CXIK6ODXE5VKWHTX7AA2YFUBFPWBZ5DMKU6RDSP4WOZJ3NOTTH5MMUBOVQTXMVBCAG52SGJGASN5TGM2LDMUWXO33SNNZXIYLUNFXW4AIGYCUACFA6MEAQMZDFMZTR4YIBAYFAAAAIDZQQEEX5PIIVZIPAAAAAAAAAAAJDIVTYDZQQGELSMVWGC6JOMV4GC3LQNRSS4Y3PNU";

/// Reads drawn half-block `lines` back to the text they hold, as a phone's
/// scanner would, so a test sees a drawn code says what it was drawn for. Only
/// the code's own margin is around it: nothing is added for the reader.
#[allow(dead_code)]
pub fn read_back<S: AsRef<str>>(lines: &[S]) -> Option<String> {
    /// Pixels to a module on a side.
    const SCALE: usize = 4;
    let cells = lines
        .iter()
        .map(|line| line.as_ref().chars().collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let columns = cells.iter().map(Vec::len).max()?;
    let dark = |x: usize, y: usize| {
        let (column, module_row) = (x / SCALE, y / SCALE);
        let cell = cells[module_row / 2].get(column).copied().unwrap_or(' ');
        matches!((cell, module_row % 2), ('█', _) | ('▀', 0) | ('▄', 1))
    };
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(
        columns * SCALE,
        cells.len() * 2 * SCALE,
        |x, y| if dark(x, y) { 0 } else { 255 },
    );
    let grids = image.detect_grids();
    grids.first()?.decode().ok().map(|(_, text)| text)
}

/// Reads drawn Compact cells (`(fg, bg, glyph)`) back to the text they hold,
/// verifying every cell obeys Compact rendering invariants:
/// - `bg` is `16` (black) or `231` (white), independent of theme
/// - `fg` is the opposite colour
/// - `glyph` is `' '` (both halves match `bg`) or `'▄'` (lower half is `fg`)
///
/// Only the code's own margin is around it: nothing is added for the reader.
#[allow(dead_code)]
pub fn read_back_compact(rows: &[Vec<(u8, u8, char)>]) -> Option<String> {
    const DARK: u8 = 16;
    const LIGHT: u8 = 231;
    const SCALE: usize = 4;

    if rows.is_empty() {
        return None;
    }
    let columns = rows.iter().map(Vec::len).max()?;
    if columns == 0 || rows.iter().any(|row| row.len() != columns) {
        return None;
    }
    for row in rows {
        for &(fg, bg, glyph) in row {
            let valid_colors = (fg == DARK && bg == LIGHT) || (fg == LIGHT && bg == DARK);
            let valid_glyph = matches!(glyph, ' ' | '▄');
            if !valid_colors || !valid_glyph {
                return None;
            }
        }
    }
    let dark = |x: usize, y: usize| {
        let (column, module_row) = (x / SCALE, y / SCALE);
        let (fg, bg, glyph) = rows[module_row / 2][column];
        if module_row.is_multiple_of(2) || glyph == ' ' {
            bg == DARK
        } else {
            fg == DARK
        }
    };
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(
        columns * SCALE,
        rows.len() * 2 * SCALE,
        |x, y| if dark(x, y) { 0 } else { 255 },
    );
    let grids = image.detect_grids();
    grids.first()?.decode().ok().map(|(_, text)| text)
}

/// Parses Compact ANSI lines (`\x1b[38;5;{fg};48;5;{bg}m...` ending in `\x1b[0m`)
/// back into `(fg, bg, glyph)` cells for verification and round-trip decoding.
#[allow(dead_code)]
pub fn parse_compact_ansi_lines(lines: &[String]) -> Option<Vec<Vec<(u8, u8, char)>>> {
    let mut rows = Vec::with_capacity(lines.len());
    for line in lines {
        let mut rest = line.strip_suffix("\x1b[0m")?;
        let mut row = Vec::new();
        let mut current: Option<(u8, u8)> = None;
        while !rest.is_empty() {
            if let Some(after_esc) = rest.strip_prefix("\x1b[38;5;") {
                let (fg_str, after_fg) = after_esc.split_once(";48;5;")?;
                let (bg_str, after_bg) = after_fg.split_once('m')?;
                let fg: u8 = fg_str.parse().ok()?;
                let bg: u8 = bg_str.parse().ok()?;
                current = Some((fg, bg));
                rest = after_bg;
            } else {
                let (fg, bg) = current?;
                let ch = rest.chars().next()?;
                row.push((fg, bg, ch));
                rest = &rest[ch.len_utf8()..];
            }
        }
        rows.push(row);
    }
    Some(rows)
}
