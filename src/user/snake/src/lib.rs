//! Deterministic game state. Rendering, file operations and input live in the ELF.
#![no_std]

pub const COLS: i16 = 28;
pub const ROWS: i16 = 16;
pub const CELLS: usize = COLS as usize * ROWS as usize;
pub type Cell = (i16, i16);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub fn delta(self) -> Cell {
        match self {
            Self::Left => (-1, 0),
            Self::Right => (1, 0),
            Self::Up => (0, -1),
            Self::Down => (0, 1),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Ready,
    Moving,
    Paused,
    Lost,
    Won,
}

pub struct Game {
    cells: [Cell; CELLS],
    length: usize,
    direction: Direction,
    turn: Option<Direction>,
    food: Cell,
    phase: Phase,
    seed: u32,
}

impl Game {
    pub fn new(seed: u32) -> Self {
        let mut cells = [(0, 0); CELLS];
        cells[..4].copy_from_slice(&[(12, 8), (11, 8), (10, 8), (9, 8)]);
        Self {
            cells,
            length: 4,
            direction: Direction::Right,
            turn: None,
            food: (15, 8),
            phase: Phase::Ready,
            seed,
        }
    }
    pub fn body(&self) -> &[Cell] {
        &self.cells[..self.length]
    }
    pub fn food(&self) -> Cell {
        self.food
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn direction(&self) -> Direction {
        self.direction
    }
    pub fn score(&self) -> u32 {
        self.length as u32 - 4
    }
    pub fn period_ms(&self) -> u64 {
        180 - u64::from(self.score().min(20)) * 5
    }

    pub fn toggle(&mut self) {
        self.phase = match self.phase {
            Phase::Ready | Phase::Paused => Phase::Moving,
            Phase::Moving => Phase::Paused,
            Phase::Lost | Phase::Won => {
                *self = Self::new(self.seed.wrapping_add(1));
                Phase::Moving
            }
        }
    }

    pub fn steer(&mut self, d: Direction) {
        if !matches!(self.phase, Phase::Ready | Phase::Moving) || self.turn.is_some() {
            return;
        }
        let (x, y) = self.direction.delta();
        if d.delta() == (-x, -y) {
            return;
        }
        self.phase = Phase::Moving;
        if d != self.direction {
            self.turn = Some(d);
        }
    }

    pub fn step(&mut self) {
        if self.phase != Phase::Moving {
            return;
        }
        if let Some(d) = self.turn.take() {
            self.direction = d;
        }
        let (dx, dy) = self.direction.delta();
        let (x, y) = self.cells[0];
        let next = (x + dx, y + dy);
        let eats = next == self.food;
        let keep = self.length - usize::from(!eats);
        if !(0..COLS).contains(&next.0)
            || !(0..ROWS).contains(&next.1)
            || self.cells[..keep].contains(&next)
        {
            self.phase = Phase::Lost;
            return;
        }
        self.cells.copy_within(..keep, 1);
        self.cells[0] = next;
        if eats {
            self.length += 1;
            if self.length == CELLS {
                self.phase = Phase::Won;
                return;
            }
            self.seed = self.seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let mut rank = self.seed as usize % (CELLS - self.length);
            for i in 0..CELLS as i16 {
                let pos = (i % COLS, i / COLS);
                if !self.body().contains(&pos) {
                    if rank == 0 {
                        self.food = pos;
                        break;
                    }
                    rank -= 1;
                }
            }
        }
    }
}

/// A spare record keeps the previous high score when a write is interrupted.
pub fn encode(value: u32) -> [u8; 12] {
    let mut data = *b"SNK1........";
    data[4..8].copy_from_slice(&value.to_le_bytes());
    data[8..].copy_from_slice(&(!value).to_le_bytes());
    data
}

pub fn decode(data: &[u8]) -> Option<u32> {
    let value = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?);
    (value <= CELLS as u32 - 4 && data == encode(value)).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn growth_pause_wall_and_restart() {
        let mut g = Game::new(12);
        g.step();
        assert_eq!(g.phase(), Phase::Ready);
        g.toggle();
        for _ in 0..3 {
            g.step();
        }
        assert_eq!(g.score(), 1);
        assert!(!g.body().contains(&g.food()));
        g.toggle();
        g.step();
        assert_eq!(g.body()[0], (15, 8));
        g.toggle();
        for _ in 0..COLS {
            g.step();
        }
        assert_eq!(g.phase(), Phase::Lost);
        g.toggle();
        assert_eq!((g.score(), g.phase()), (0, Phase::Moving));
    }

    #[test]
    fn reject_reversal_and_double_turn() {
        let mut g = Game::new(1);
        g.steer(Direction::Left);
        assert_eq!(g.phase(), Phase::Ready);
        g.steer(Direction::Up);
        g.steer(Direction::Left);
        g.step();
        assert_eq!(g.body()[0], (12, 7));
    }

    #[test]
    fn tail_can_vacate_but_body_blocks() {
        let mut g = Game::new(42);
        g.cells[..4].copy_from_slice(&[(1, 0), (0, 0), (0, 1), (1, 1)]);
        g.steer(Direction::Down);
        g.step();
        assert_eq!(g.body()[0], (1, 1));
        g.cells[..5].copy_from_slice(&[(2, 1), (2, 0), (1, 0), (1, 1), (1, 2)]);
        g.length = 5;
        g.steer(Direction::Left);
        g.step();
        assert_eq!(g.phase(), Phase::Lost);
    }

    #[test]
    fn last_cell_wins() {
        let mut g = Game::new(0);
        g.length = CELLS - 1;
        g.cells[0] = (COLS - 2, ROWS - 1);
        g.food = (COLS - 1, ROWS - 1);
        g.toggle();
        g.step();
        assert_eq!(g.phase(), Phase::Won);
    }

    #[test]
    fn reject_truncated_and_damaged_scores() {
        let mut data = encode(37);
        assert_eq!(decode(&data), Some(37));
        for i in 0..12 {
            assert_eq!(decode(&data[..i]), None);
        }
        data[5] ^= 1;
        assert_eq!(decode(&data), None);
        assert_eq!(decode(&encode(u32::MAX)), None);
    }
}
