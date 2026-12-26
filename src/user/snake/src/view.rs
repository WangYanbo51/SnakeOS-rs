use crate::score::Score;
use snake_game::{Cell, Game, Phase, COLS, ROWS};
use snake_user_libgfx::{Canvas, Rect};

pub const W: u32 = 640;
pub const H: u32 = 448;
const BG: u32 = 0x0b1722;
const INK: u32 = 0xf1f9de;
const MINT: u32 = 0x66edb1;
const DIM: u32 = 0x86aeb6;
const LIME: u32 = 0xd8fc72;
const PINK: u32 = 0xff6c83;
const OX: i32 = 40;
const OY: i32 = 80;
const CELL: i32 = 20;

fn point((x, y): Cell) -> (i32, i32) {
    (OX + CELL * i32::from(x), OY + CELL * i32::from(y))
}

fn tile(c: &mut Canvas<'_>, p: Cell) {
    let (x, y) = point(p);
    c.fill_rect(
        x,
        y,
        20,
        20,
        if (p.0 + p.1) % 2 == 0 {
            0x102331
        } else {
            0x122735
        },
    );
    c.pixel(x, y, 0x29505a);
}

pub fn fruit(c: &mut Canvas<'_>, p: Cell, pulse: u32) -> Rect {
    tile(c, p);
    let (x, y) = point(p);
    let r = pulse.abs_diff(15) as i32 / 5;
    c.fill_rect(x + 5, y + 4, 10, 14, 0xab3d66);
    c.fill_rect(x + 3, y + 6, 14, 9, PINK);
    c.fill_rect(x + 5, y + 4, 10, 12, PINK);
    c.fill_rect(x + 10, y + 1, 5, 3, MINT);
    c.fill_rect(x + 6, y + 6, 3, 3, INK);
    c.pixel(x + 3 - r, y + 3, INK);
    c.pixel(x + 16 + r, y + 16, INK);
    Rect {
        x: x as u32,
        y: y as u32,
        width: 20,
        height: 20,
    }
}

fn number(c: &mut Canvas<'_>, x: i32, y: i32, n: u32, scale: u8, color: u32) {
    for (i, div) in [100, 10, 1].into_iter().enumerate() {
        let digit = b'0' + ((n / div) % 10) as u8;
        c.draw_char(
            x + i as i32 * 8 * i32::from(scale),
            y,
            digit as char,
            scale,
            color,
        );
    }
}

pub fn draw(c: &mut Canvas<'_>, g: &Game, score: &Score, fps: u32) {
    c.clear(BG);
    // Pixel-art S mark and scoreboard.
    for (row, bits) in [0x7f, 0x40, 0x40, 0x7f, 1, 1, 0x7f].into_iter().enumerate() {
        for col in 0..7 {
            if bits & (64 >> col) != 0 {
                c.fill_rect(40 + col * 5, 24 + row as i32 * 5, 5, 5, MINT);
            }
        }
    }
    c.fill_rect(68, 22, 9, 9, LIME);
    c.pixel(74, 24, BG);
    c.draw_text(90, 18, "SNAKE", 3, INK);
    c.draw_text(233, 20, "SCORE", 1, DIM);
    number(c, 232, 35, g.score(), 2, INK);
    c.draw_text(320, 20, "BEST", 1, DIM);
    number(c, 319, 35, score.best, 2, LIME);
    c.draw_text(407, 20, "SAVE", 1, DIM);
    c.draw_text(
        407,
        42,
        score.label(),
        1,
        if score.failed { PINK } else { MINT },
    );
    c.draw_text(521, 20, "FRAME RATE", 1, DIM);
    if g.phase() == Phase::Moving {
        number(c, 521, 42, fps, 1, INK);
        c.draw_text(553, 42, "FPS", 1, INK);
    } else {
        c.draw_text(521, 42, "IDLE", 1, MINT);
    }
    c.fill_rect(37, 77, 566, 326, 0x275461);
    for y in 0..ROWS {
        for x in 0..COLS {
            tile(c, (x, y));
        }
    }
    if g.phase() != Phase::Won {
        fruit(c, g.food(), 0);
    }
    for (i, &p) in g.body().iter().enumerate().rev() {
        let (x, y) = point(p);
        let color = if i == 0 {
            LIME
        } else if i % 2 == 0 {
            0x35cc96
        } else {
            MINT
        };
        c.fill_rect(x + 1, y + 3, 18, 14, color);
        c.fill_rect(x + 3, y + 1, 14, 18, color);
        if i == 0 {
            let (dx, dy) = g.direction().delta();
            for side in [-4, 4] {
                c.fill_rect(
                    x + 8 + 4 * i32::from(dx) + side * i32::from(dy),
                    y + 8 + 4 * i32::from(dy) + side * i32::from(dx),
                    4,
                    4,
                    BG,
                );
            }
        }
    }
    let prompt = match g.phase() {
        Phase::Ready => "SPACE TO START",
        Phase::Moving => "",
        Phase::Paused => "PAUSED  /  SPACE TO RESUME",
        Phase::Lost => "GAME OVER  /  SPACE TO RETRY",
        Phase::Won => "BOARD CLEARED  /  PLAY AGAIN",
    };
    if !prompt.is_empty() {
        let w = prompt.len() as i32 * 8;
        c.fill_rect(304 - w / 2, 151, w as u32 + 32, 34, 0x254551);
        c.fill_rect(304 - w / 2, 149, w as u32 + 32, 34, BG);
        c.draw_text(320 - w / 2, 158, prompt, 1, INK);
    }
    c.draw_text(40, 416, "ARROWS / WASD", 1, MINT);
    c.draw_text(152, 416, "Move", 1, DIM);
    c.draw_text(234, 416, "SPACE / CLICK", 1, MINT);
    c.draw_text(346, 416, "Play or pause", 1, DIM);
    c.draw_text(528, 416, "ESC", 1, MINT);
    c.draw_text(560, 416, "Exit", 1, DIM);
}
