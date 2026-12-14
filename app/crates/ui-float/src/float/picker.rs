use rune::{Key, KeyEvent};

/// Written once because the loop had already been written twice and a third
/// copy was on its way.
pub struct Picker<T> {
    rows: Vec<T>,
    matches: Box<dyn Fn(&T, &str) -> bool>,
    query: String,
    /// Indices into `rows`, in row order.
    shown: Vec<usize>,
    cursor: usize,
}

impl<T> Picker<T> {
    pub fn new(matches: impl Fn(&T, &str) -> bool + 'static) -> Self {
        Self {
            rows: Vec::new(),
            matches: Box::new(matches),
            query: String::new(),
            shown: Vec::new(),
            cursor: 0,
        }
    }

    pub fn set_rows(&mut self, rows: Vec<T>) {
        self.rows = rows;
        self.refilter();
    }

    /// Callers may re-derive the query every frame, and an unchanged query
    /// must not eat the cursor position the arrow keys just set.
    pub fn set_query(&mut self, query: impl Into<String>) {
        let query = query.into();
        if query == self.query {
            return;
        }
        self.query = query;
        self.refilter();
    }

    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn shown(&self) -> impl ExactSizeIterator<Item = &T> + '_ {
        self.shown.iter().map(|&at| &self.rows[at])
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }

    #[must_use]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    #[must_use]
    pub fn current(&self) -> Option<&T> {
        self.shown.get(self.cursor).map(|&at| &self.rows[at])
    }

    #[must_use]
    pub fn get(&self, index: usize) -> Option<&T> {
        self.shown.get(index).map(|&at| &self.rows[at])
    }

    /// `None` when there is nothing to walk: the caller then neither scrolls
    /// nor redraws.
    pub fn step(&mut self, delta: isize) -> Option<usize> {
        let count = self.shown.len() as isize;
        if count == 0 {
            return None;
        }
        self.cursor = (self.cursor as isize + delta).rem_euclid(count) as usize;
        Some(self.cursor)
    }

    pub fn seek(&mut self, is: impl Fn(&T) -> bool) -> Option<usize> {
        let at = self.shown.iter().position(|&row| is(&self.rows[row]))?;
        self.cursor = at;
        Some(at)
    }

    pub fn rewind(&mut self) {
        self.cursor = 0;
    }

    /// A whitespace-only query shows everything: matching is for words.
    fn refilter(&mut self) {
        let query = self.query.trim();
        self.shown = if query.is_empty() {
            (0..self.rows.len()).collect()
        } else {
            self.rows
                .iter()
                .enumerate()
                .filter(|(_, row)| (self.matches)(row, query))
                .map(|(at, _)| at)
                .collect()
        };
        self.cursor = 0;
    }
}

/// The field holds focus but does not own the keyboard; the card reads the
/// navigation keys here, so every navigator answers the same keys the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    Dismiss,
    /// ← , or ⌫ on an empty query: a query short enough to type is short
    /// enough to delete your way out of.
    Back,
    Step(isize),
    Open,
    Submit,
}

impl Nav {
    #[must_use]
    pub fn of(event: &KeyEvent, query_empty: bool) -> Option<Self> {
        let modified = event.mods.cmd || event.mods.ctrl;
        Some(match event.key {
            Key::Escape => Self::Dismiss,
            Key::Left => Self::Back,
            Key::Backspace if query_empty => Self::Back,
            Key::Up => Self::Step(-1),
            Key::Down => Self::Step(1),
            Key::Enter if modified => Self::Submit,
            Key::Enter | Key::Right => Self::Open,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Mods;

    fn picker() -> Picker<&'static str> {
        let mut picker = Picker::new(|row: &&str, query: &str| {
            row.to_lowercase().contains(&query.to_lowercase())
        });
        picker.set_rows(vec!["alpha", "beta", "gamma", "beta_two"]);
        picker
    }

    #[test]
    fn the_picker_filters_steps_and_wraps() {
        let mut p = picker();
        assert_eq!(p.shown().count(), 4);
        assert_eq!(p.step(-1), Some(3), "stepping up from the top wraps");
        assert_eq!(p.current(), Some(&"beta_two"));

        p.set_query("BETA");
        assert_eq!(p.shown().copied().collect::<Vec<_>>(), ["beta", "beta_two"]);
        assert_eq!(p.cursor(), 0, "a new query rewinds the cursor");
        assert_eq!(p.step(1), Some(1));
        p.set_query("BETA");
        assert_eq!(p.cursor(), 1, "an unchanged query keeps the cursor");
        p.set_query("   ");
        assert_eq!(p.shown().count(), 4, "whitespace is no query");

        p.set_query("zzz");
        assert!(p.is_empty());
        assert_eq!(p.step(1), None, "nothing to walk, nothing to scroll");
        assert_eq!(p.current(), None);
    }

    #[test]
    fn the_navigator_grammar_leaves_text_keys_to_the_field() {
        let key = |key: Key, ctrl: bool| KeyEvent {
            key,
            mods: Mods {
                ctrl,
                cmd: ctrl,
                ..Mods::default()
            },
        };
        assert_eq!(Nav::of(&key(Key::Backspace, false), true), Some(Nav::Back));
        assert_eq!(Nav::of(&key(Key::Backspace, false), false), None);
        assert_eq!(Nav::of(&key(Key::Enter, false), false), Some(Nav::Open));
        assert_eq!(Nav::of(&key(Key::Right, false), false), Some(Nav::Open));
        assert_eq!(Nav::of(&key(Key::Enter, true), false), Some(Nav::Submit));
        assert_eq!(Nav::of(&key(Key::Down, false), false), Some(Nav::Step(1)));
        assert_eq!(Nav::of(&key(Key::Text("a".into()), false), true), None);
    }

    #[test]
    fn picker_get_indexes_the_filtered_rows() {
        let mut p = picker();
        p.set_query("beta");
        assert_eq!(p.get(1), Some(&"beta_two"));
        assert_eq!(p.get(2), None);
    }
}
