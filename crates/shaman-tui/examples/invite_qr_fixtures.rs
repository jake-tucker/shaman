//! Reproducible synthetic v2 Invite QR fixtures for the physical iPhone
//! scanner validation pass (issue #1142, Spec #1130, ADR-0118).
//!
//! Uses the production [`shaman_tui::InviteQrCode`] Compact renderer with
//! public deterministic dummy bytes (zero real keys or tokens, no Server
//! contacted, nothing logged).
//!
//! Usage:
//! - Interactive terminal pass (start at 80 × 24, enlarge to ≥ 80 × 28 for fixture 3):
//!   `cargo run --locked -p shaman-tui --example invite_qr_fixtures`
//! - Non-interactive summary and software round-trip verification:
//!   `cargo run --locked -p shaman-tui --example invite_qr_fixtures -- --report`

use std::{
    io::{self, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
};

use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, queue,
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use shaman_pairing::invite_v2::{
    IdentityPin, InviteToken, InviteV2, encode_invite_v2, encode_invite_v2_binary, parse_invite_v2,
};
use shaman_protocol::Way;
use shaman_tui::InviteQrCode;

#[path = "../../../tests/support/qr_code.rs"]
mod qr_check;

struct Fixture {
    name: &'static str,
    binary_bytes: usize,
    invite: String,
}

fn synthetic_fixtures() -> Vec<Fixture> {
    // Public deterministic dummy pin and token from the confirmed #1127
    // synthetic reference fixture (blake3("fake fingerprint") / blake3("fake token")).
    let reference = parse_invite_v2(qr_check::SYNTHETIC_V2_LAN_RELAY)
        .expect("confirmed synthetic reference fixture parses");
    let pin: IdentityPin = reference.serving_pin;
    let token: InviteToken = reference.token;

    let lan_way = Way::Direct(SocketAddr::from((Ipv4Addr::new(192, 168, 1, 20), 7777)));
    let relay_way = Way::Relay("https://relay.example.com".to_owned());

    let mut multi_ways = vec![
        lan_way.clone(),
        Way::Direct(SocketAddr::from((Ipv4Addr::new(100, 101, 102, 103), 7777))),
        Way::Direct(SocketAddr::from((Ipv4Addr::new(10, 0, 0, 8), 7777))),
        Way::Direct(SocketAddr::from((
            "fd7a:115c:a1e0::1234:5678"
                .parse::<Ipv6Addr>()
                .expect("valid IPv6 literal"),
            7777,
        ))),
        relay_way.clone(),
    ];

    let mut overflow_ways = multi_ways.clone();
    for n in 1..=15 {
        overflow_ways.push(Way::Relay(format!(
            "https://relay{n}.example.com/{}",
            "x".repeat(200)
        )));
    }

    let specs = [
        (
            "LAN + relay",
            "office-workstation",
            vec![lan_way.clone(), relay_way],
            Some(qr_check::SYNTHETIC_V2_LAN_RELAY),
        ),
        (
            "LAN only",
            "desk",
            vec![lan_way],
            Some(qr_check::SYNTHETIC_V2_LAN_ONLY),
        ),
        (
            "Multi-address",
            "office-workstation",
            std::mem::take(&mut multi_ways),
            Some(qr_check::SYNTHETIC_V2_MULTI_ADDRESS),
        ),
        (
            "Above QR capacity",
            "office-workstation",
            overflow_ways,
            None,
        ),
    ];

    specs
        .into_iter()
        .map(|(name, hostname, ways, expected)| {
            let invite = InviteV2 {
                serving_pin: pin,
                token: token.clone(),
                hostname: hostname.to_owned(),
                ways,
            };
            let binary_bytes = encode_invite_v2_binary(&invite)
                .expect("synthetic fixture binary encoding")
                .len();
            let encoded = encode_invite_v2(&invite).expect("synthetic fixture text encoding");
            if let Some(expected) = expected {
                assert_eq!(
                    encoded.0, expected,
                    "synthetic fixture {name} drifted from confirmed string"
                );
            }
            Fixture {
                name,
                binary_bytes,
                invite: encoded.0,
            }
        })
        .collect()
}

fn print_report(fixtures: &[Fixture]) {
    println!("Shaman v2 Compact QR synthetic scanner fixtures (zero real secrets)\n");
    for (index, fixture) in fixtures.iter().enumerate() {
        let number = index + 1;
        match InviteQrCode::of(&fixture.invite) {
            Ok(code) => {
                let compact = code.compact_rows();
                let tuples: Vec<Vec<(u8, u8, char)>> = compact
                    .iter()
                    .map(|row| row.iter().map(|c| (c.fg, c.bg, c.glyph)).collect())
                    .collect();
                let decoded = qr_check::read_back_compact(&tuples);
                assert_eq!(
                    decoded.as_deref(),
                    Some(fixture.invite.as_str()),
                    "fixture {number} must round-trip decode"
                );
                println!(
                    "{number}. {} — {} bytes, {} chars, {} modules, {}x{} cells (with caption), software decode: exact",
                    fixture.name,
                    fixture.binary_bytes,
                    fixture.invite.len(),
                    code.modules(),
                    code.columns(),
                    code.rows() + 1,
                );
                println!("   {}\n", fixture.invite);
            }
            Err(_) => {
                println!(
                    "{number}. {} — {} bytes, {} chars, copy only (exceeds QR 40-L capacity)\n",
                    fixture.name,
                    fixture.binary_bytes,
                    fixture.invite.len(),
                );
            }
        }
    }
}

fn run_interactive(fixtures: &[Fixture], out: &mut impl Write) -> io::Result<()> {
    let mut selected = 0_usize;
    let mut status = String::new();
    let mut clipboard = None;

    loop {
        let (width, height) = terminal::size()?;
        let fixture = &fixtures[selected];
        let mut drawn_lines = Vec::new();
        let mut size_label = String::from("copy");

        match InviteQrCode::of(&fixture.invite) {
            Ok(code) => {
                let cols = code.columns();
                let rows = code.rows() + 1;
                size_label = format!("{cols}x{rows}");
                if cols <= usize::from(width) && rows <= usize::from(height) {
                    drawn_lines = code.compact_ansi_lines();
                } else {
                    drawn_lines.push(format!(
                        "Need {cols} columns by {rows} rows (this terminal is {width} by {height}) · c copy invite"
                    ));
                }
            }
            Err(_) => {
                drawn_lines.push("Too long for QR · c copy invite".to_owned());
            }
        }

        let caption = if status.is_empty() {
            format!(
                "[{}/{}] {} ({size_label} in {width}x{height}) · 1-4 switch · c copy · q quit",
                selected + 1,
                fixtures.len(),
                fixture.name,
            )
        } else {
            status.clone()
        };

        let total_rows = u16::try_from(drawn_lines.len() + 1).unwrap_or(height);
        let top = height.saturating_sub(total_rows) / 2;
        queue!(out, Clear(ClearType::All))?;
        for (offset, line) in drawn_lines
            .iter()
            .chain(std::iter::once(&caption))
            .take(usize::from(height))
            .enumerate()
        {
            let visual_width = if line.starts_with('\x1b') {
                line.chars().filter(|c| matches!(c, ' ' | '▄')).count()
            } else {
                line.chars().count()
            };
            let x = width.saturating_sub(u16::try_from(visual_width).unwrap_or(width)) / 2;
            let y = top + u16::try_from(offset).unwrap_or(0);
            queue!(out, MoveTo(x, y))?;
            if !line.starts_with('\x1b') && visual_width > usize::from(width) {
                let truncated: String = line.chars().take(usize::from(width)).collect();
                write!(out, "{truncated}")?;
            } else {
                write!(out, "{line}")?;
            }
        }
        out.flush()?;

        match event::read()? {
            Event::Resize(_, _) => {}
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                status.clear();
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => break,
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break,
                    KeyCode::Char('c') => {
                        if clipboard.is_none() {
                            clipboard = arboard::Clipboard::new().ok();
                        }
                        status = if clipboard
                            .as_mut()
                            .is_some_and(|c| c.set_text(fixture.invite.clone()).is_ok())
                        {
                            format!(
                                "Copied {} synthetic characters ({})",
                                fixture.invite.len(),
                                fixture.name
                            )
                        } else {
                            "Clipboard unavailable".to_owned()
                        };
                    }
                    KeyCode::Right => selected = (selected + 1) % fixtures.len(),
                    KeyCode::Left => selected = (selected + fixtures.len() - 1) % fixtures.len(),
                    KeyCode::Char(n @ '1'..='4') => selected = (n as u8 - b'1') as usize,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let fixtures = synthetic_fixtures();
    if std::env::args().any(|arg| arg == "--report") {
        print_report(&fixtures);
        return Ok(());
    }
    let mut out = io::stdout();
    terminal::enable_raw_mode()?;
    execute!(out, EnterAlternateScreen, Hide)?;
    let result = run_interactive(&fixtures, &mut out);
    execute!(out, Show, LeaveAlternateScreen)?;
    terminal::disable_raw_mode()?;
    result
}
