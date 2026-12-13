// Throwaway: can a phone scan three invite sizes in a terminal?
// Left/right changes the fixture, up/down compares L2, L4, M2 and M4.
mod paint;
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{
        self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind,
        KeyModifiers,
    },
    execute, queue,
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use data_encoding::BASE32_NOPAD;
use qrcode::{EcLevel, Version, bits::Bits};
use std::io::{self, Write};

#[allow(dead_code)]
#[path = "../../../../tests/support/qr_code.rs"]
mod reader;

#[allow(dead_code)]
mod qr {
    include!(concat!(env!("OUT_DIR"), "/renderer.rs"));
    use super::{Bits, Version};

    pub fn draw(text: &str, level: EcLevel, margin: usize) -> Option<InviteQrCode> {
        let code = (1..=40).find_map(|v| {
            let mut bits = Bits::new(Version::Normal(v));
            bits.push_byte_data(&text.as_bytes()[..10]).ok()?;
            bits.push_alphanumeric_data(&text.as_bytes()[10..]).ok()?;
            bits.push_terminator(level).ok()?;
            QrCode::with_bits(bits, level).ok()
        })?;
        let w = code.width();
        let side = w + 2 * margin;
        let mut dark = vec![false; side * side];
        for (i, color) in code.into_colors().iter().enumerate() {
            dark[(margin + i / w) * side + margin + i % w] = *color == Color::Dark;
        }
        Some(InviteQrCode { side, dark })
    }
}

const CASES: [&str; 4] = ["LAN+relay", "LAN", "Multi", "Overflow"];
const MODES: [(EcLevel, usize); 4] = [
    (EcLevel::L, 2),
    (EcLevel::L, 4),
    (EcLevel::M, 2),
    (EcLevel::M, 4),
];

fn fixture(case: usize) -> (usize, String) {
    // Public deterministic dummy bytes. Nothing is issued or registered.
    let mut raw = blake3::hash(b"fake fingerprint").as_bytes().to_vec();
    raw.extend(blake3::hash(b"fake token").as_bytes());
    if case == 1 {
        raw.extend(b"\x04desk");
    } else {
        raw.extend(b"\x12office-workstation");
    }
    raw.extend([1, 6, 192, 168, 1, 20, 0x1e, 0x61]);
    if case >= 2 {
        raw.extend([1, 6, 100, 101, 102, 103, 0x1e, 0x61]);
        raw.extend([1, 6, 10, 0, 0, 8, 0x1e, 0x61]);
        raw.extend([2, 18]);
        raw.extend(
            "fd7a:115c:a1e0::1234:5678"
                .parse::<std::net::Ipv6Addr>()
                .unwrap()
                .octets(),
        );
        raw.extend(7777u16.to_be_bytes());
    }
    if case != 1 {
        raw.extend(b"\x03\x11relay.example.com");
    }
    if case == 3 {
        for n in 1..=15 {
            let relay = format!("relay{n}.example.com/{}", "x".repeat(200));
            raw.extend([3, relay.len() as u8]);
            raw.extend(relay.bytes());
        }
    }
    (
        raw.len(),
        format!("shaman-v2-{}", BASE32_NOPAD.encode(&raw)),
    )
}

fn report() {
    for (case, name) in CASES.iter().enumerate() {
        let (bytes, text) = fixture(case);
        println!("\n{name}  {bytes} bytes  {} characters", text.len());
        if case != 3 {
            println!("{text}");
        }
        for (level, margin) in MODES {
            if let Some(code) = qr::draw(&text, level, margin) {
                if level == EcLevel::L && margin == 2 {
                    for (style, name) in paint::NAMES.iter().enumerate() {
                        println!(
                            "{name} simulated exact at full / quarter resolution = {} / {}",
                            paint::simulated(&code, style, &text, 1),
                            paint::simulated(&code, style, &text, 4)
                        );
                    }
                }
                let exact = reader::read_back(&code.lines()).as_deref() == Some(&text);
                println!(
                    "{level:?}{margin}  {}x{}  software exact = {exact}",
                    code.columns(),
                    code.rows() + 1
                );
            } else {
                println!("{level:?}{margin}  copy only");
            }
        }
    }
}

fn run(out: &mut impl Write) -> io::Result<()> {
    let (mut case, mut mode) = (0, 0);
    let mut style = 0;
    let mut status = String::new();
    let mut clipboard = None;
    loop {
        let (w, h) = terminal::size()?;
        let (_, text) = fixture(case);
        let (level, margin) = MODES[mode];
        let code = qr::draw(&text, level, margin);
        let mut lines = vec![];
        let mut size = String::new();
        if let Some(code) = code {
            let (cols, rows) = if style == 1 {
                (2 * code.columns(), code.columns() + 1)
            } else {
                (code.columns(), code.rows() + 1)
            };
            size = format!("{cols}x{rows}");
            if cols <= w as usize && rows <= h as usize {
                lines = paint::lines(&code, style);
            } else {
                lines.push(format!("Need {size}  c copy"));
            }
        } else {
            lines.push("Too long for QR  c copy".to_owned());
        }
        let caption = if status.is_empty() {
            format!(
                "{} {} {level:?}{margin} {size} in {w}x{h}  {} [r]  1-4  v check  c copy  q quit",
                case + 1,
                CASES[case],
                paint::NAMES[style]
            )
        } else {
            status.clone()
        };
        let top = h.saturating_sub(lines.len() as u16 + 1) / 2;
        queue!(out, Clear(ClearType::All))?;
        for (i, line) in lines.iter().chain([&caption]).take(h as usize).enumerate() {
            let width = if line.starts_with('\x1b') {
                line.chars()
                    .filter(|c| matches!(c, ' ' | '█' | '▀' | '▄'))
                    .count()
            } else {
                line.len()
            };
            let x = w.saturating_sub(width as u16) / 2;
            queue!(out, MoveTo(x, top + i as u16))?;
            if width > w as usize {
                write!(out, "{}", &line[..w as usize])?;
            } else {
                write!(out, "{line}")?;
            }
        }
        out.flush()?;
        let input = match event::read()? {
            Event::Key(key)
                if key.code == KeyCode::Char('v') && key.kind == KeyEventKind::Press =>
            {
                match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
                    Ok(text) => Event::Paste(text),
                    Err(_) => {
                        status = "No text on clipboard".into();
                        continue;
                    }
                }
            }
            other => other,
        };
        match input {
            Event::Paste(value) => {
                status = if value == text {
                    format!(
                        "{} {level:?}{margin} EXACT MATCH  {} characters",
                        CASES[case],
                        text.len()
                    )
                } else {
                    "Mismatch. Paste the exact scan.".into()
                };
            }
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
                            .is_some_and(|c| c.set_text(text.clone()).is_ok())
                        {
                            format!("Copied {} synthetic characters", text.len())
                        } else {
                            "Clipboard unavailable".into()
                        };
                    }
                    KeyCode::Char('r') => style = (style + 1) % paint::NAMES.len(),
                    KeyCode::Right => case = (case + 1) % 4,
                    KeyCode::Left => case = (case + 3) % 4,
                    KeyCode::Char(n @ '1'..='4') => case = n as usize - '1' as usize,
                    KeyCode::Up => mode = (mode + 1) % 4,
                    KeyCode::Down => mode = (mode + 3) % 4,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    if std::env::args().any(|s| s == "--report") {
        report();
        return Ok(());
    }
    let mut out = io::stdout();
    terminal::enable_raw_mode()?;
    execute!(out, EnterAlternateScreen, Hide, EnableBracketedPaste)?;
    let result = run(&mut out);
    execute!(out, DisableBracketedPaste, Show, LeaveAlternateScreen)?;
    terminal::disable_raw_mode()?;
    result
}
