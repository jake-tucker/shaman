// Compare terminal-cell backgrounds with glyphs that leave line spacing blank.
use super::qr::{DARK, InviteQrCode, LIGHT};

pub const NAMES: [&str; 3] = ["Compact", "Large", "Original"];

#[derive(Clone, Copy)]
struct Cell {
    black_bg: bool,
    glyph: char,
}

fn cells(code: &InviteQrCode, style: usize) -> Vec<Vec<Cell>> {
    let grid = code.lines();
    let rows: Vec<Vec<bool>> = grid
        .iter()
        .flat_map(|line| {
            [
                line.chars().map(|c| matches!(c, '▀' | '█')).collect(),
                line.chars().map(|c| matches!(c, '▄' | '█')).collect(),
            ]
        })
        .collect();
    if style == 1 {
        return rows
            .iter()
            .take(code.columns())
            .map(|row| {
                row.iter()
                    .flat_map(|&black_bg| {
                        [Cell {
                            black_bg,
                            glyph: ' ',
                        }; 2]
                    })
                    .collect()
            })
            .collect();
    }
    grid.iter()
        .map(|line| {
            line.chars()
                .map(|glyph| {
                    let black_bg = style == 0 && matches!(glyph, '█' | '▀');
                    let glyph = if black_bg {
                        match glyph {
                            '▀' => '▄',
                            '▄' => '▀',
                            _ => ' ',
                        }
                    } else {
                        glyph
                    };
                    Cell { black_bg, glyph }
                })
                .collect()
        })
        .collect()
}

pub fn lines(code: &InviteQrCode, style: usize) -> Vec<String> {
    cells(code, style)
        .iter()
        .map(|row| {
            let mut s = String::new();
            let mut last = None;
            for cell in row {
                if last != Some(cell.black_bg) {
                    let (fg, bg) = if cell.black_bg {
                        (LIGHT, DARK)
                    } else {
                        (DARK, LIGHT)
                    };
                    s.push_str(&format!("\x1b[38;5;{fg};48;5;{bg}m"));
                    last = Some(cell.black_bg);
                }
                s.push(cell.glyph);
            }
            s.push_str("\x1b[0m");
            s
        })
        .collect()
}

// Estimate from the supplied screenshot: 14x30 cells and a 24px glyph.
pub fn simulated(code: &InviteQrCode, style: usize, text: &str, scale: usize) -> bool {
    let rows = cells(code, style);
    let sample = |x: usize, y: usize| {
        let cell = rows[y / 30][x / 14];
        let ink = match cell.glyph {
            '█' => (5..29).contains(&(y % 30)),
            '▀' => (5..17).contains(&(y % 30)),
            '▄' => (17..29).contains(&(y % 30)),
            _ => false,
        };
        if cell.black_bg ^ ink { 0 } else { 255 }
    };
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(
        rows[0].len() * 14 / scale,
        rows.len() * 30 / scale,
        |x, y| {
            let mut sum = 0;
            for dx in 0..scale {
                for dy in 0..scale {
                    sum += sample(x * scale + dx, y * scale + dy);
                }
            }
            (sum / (scale * scale)) as u8
        },
    );
    image
        .detect_grids()
        .iter()
        .any(|g| g.decode().is_ok_and(|(_, s)| s == text))
}
