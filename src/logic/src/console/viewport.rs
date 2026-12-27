//! Bounded scrollback indices. Row storage belongs to the renderer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum View {
    Select(usize),
    Older,
    Newer,
    Live,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Row {
    Past(usize),
    Live(usize),
}

pub struct History<const N: usize> {
    next: usize,
    len: usize,
    offset: usize,
}

impl<const N: usize> History<N> {
    pub const EMPTY: Self = Self {
        next: 0,
        len: 0,
        offset: 0,
    };

    pub fn push(&mut self) -> usize {
        let slot = self.next;
        self.next = (slot + 1) % N;
        self.len = (self.len + 1).min(N);
        if self.offset > 0 {
            self.offset = (self.offset + 1).min(self.len);
        }
        slot
    }

    pub fn live(&self) -> bool {
        self.offset == 0
    }

    pub fn move_view(&mut self, action: View, rows: usize) -> bool {
        let page = rows.saturating_sub(1).max(1);
        let old = self.offset;
        self.offset = match action {
            View::Older => (old + page).min(self.len),
            View::Newer => old.saturating_sub(page),
            View::Live => 0,
            View::Select(_) => old,
        };
        old != self.offset
    }

    pub fn row(&self, y: usize) -> Row {
        if y < self.offset {
            Row::Past((self.next + N - self.offset + y) % N)
        } else {
            Row::Live(y - self.offset)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ring_wrap_and_page_anchor() {
        let mut h = History::<4>::EMPTY;
        assert!(!h.move_view(View::Older, 3));
        for i in 0..6 {
            assert_eq!(h.push(), i % 4);
        }
        assert!(h.move_view(View::Older, 3));
        assert_eq!(
            [h.row(0), h.row(1), h.row(2)],
            [Row::Past(0), Row::Past(1), Row::Live(0)]
        );
        h.push();
        assert_eq!(h.row(0), Row::Past(0));
        assert!(h.move_view(View::Older, 3));
        assert_eq!(h.row(0), Row::Past(3));
        assert!(!h.move_view(View::Older, 3));
        assert!(h.move_view(View::Newer, 3));
        assert!(h.move_view(View::Live, 3));
        assert_eq!(h.row(0), Row::Live(0));
    }
}
