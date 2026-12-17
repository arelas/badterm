//! Mouse selection of terminal text: a run of cells from where the drag
//! started to where it is now, wrapping across lines like selected text in
//! an editor, or with Alt or Ctrl held a rectangle; of characters, words (a
//! double click) or lines (a third). And the web addresses in the text.

use badterm_core::Cell;

/// A cell on screen: (column, row).
pub type At = (usize, usize);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shape {
    #[default]
    Run,
    Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    /// Where the drag started.
    pub anchor: At,
    /// Where it is now.
    pub head: At,
    pub shape: Shape,
}

impl Selection {
    /// First and last selected cells, in reading order.
    fn ends(&self) -> (At, At) {
        let key = |(x, y): At| (y, x);
        if key(self.anchor) <= key(self.head) { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    /// A rectangle's first and last columns.
    fn columns(&self) -> (usize, usize) {
        (self.anchor.0.min(self.head.0), self.anchor.0.max(self.head.0))
    }

    pub fn contains(&self, x: usize, y: usize) -> bool {
        let ((x0, y0), (x1, y1)) = self.ends();
        let (left, right) = self.columns();
        (y0..=y1).contains(&y)
            && match self.shape {
                Shape::Run => (y > y0 || x >= x0) && (y < y1 || x <= x1),
                Shape::Rect => (left..=right).contains(&x),
            }
    }

    /// The web address the selection is, if it is exactly one (a double
    /// click on it): its text whole, over the end of a row too, as it is
    /// opened.
    pub fn url(&self, rows: &[&[Cell]]) -> Option<String> {
        let (first, last) = self.ends();
        let cols = rows.first()?.len();
        let found = url_at(rows, first).filter(|&(_, a, b)| self.shape == Shape::Run && (a, b) == (first, last));
        found.map(|_| {
            (first.1 * cols + first.0..=last.1 * cols + last.0).map(|i| rows[i / cols][i % cols].ch as char).collect()
        })
    }

    /// The selected part of each row in `rows`.
    pub fn lines<'a>(&self, rows: &[&'a [Cell]]) -> Vec<&'a [Cell]> {
        let ((x0, y0), (x1, y1)) = self.ends();
        let (left, right) = self.columns();
        (y0..=y1.min(rows.len().saturating_sub(1)))
            .map(|y| {
                let row = rows[y];
                let (from, to) = match self.shape {
                    Shape::Run => (if y == y0 { x0 } else { 0 }, if y == y1 { x1 + 1 } else { row.len() }),
                    Shape::Rect => (left, right + 1),
                };
                let start = from.min(row.len());
                &row[start..to.min(row.len()).max(start)]
            })
            .collect()
    }
}

/// How much a drag takes at a time: by how many clicks it began with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grain {
    Character,
    Word,
    Line,
}

impl Grain {
    pub fn of_clicks(n: u8) -> Grain {
        match n {
            0 | 1 => Grain::Character,
            2 => Grain::Word,
            _ => Grain::Line,
        }
    }

    /// The first and last cells of what is at `at`.
    pub fn around(self, rows: &[&[Cell]], at: At) -> (At, At) {
        match self {
            Grain::Character => (at, at),
            Grain::Word => word(rows, at),
            Grain::Line => ((0, at.1), (rows.get(at.1).map_or(0, |r| r.len().saturating_sub(1)), at.1)),
        }
    }
}

/// A drag from `start` (the first and last cells of what it began on) to
/// what is at `at`.
pub fn stretch(start: (At, At), to: (At, At), shape: Shape) -> Selection {
    let key = |(x, y): At| (y, x);
    if key(to.0) < key(start.0) {
        Selection { anchor: start.1, head: to.0, shape }
    } else {
        Selection { anchor: start.0, head: to.1, shape }
    }
}

/// The word at a cell: an address whole, over the end of a line too; letters,
/// digits and the signs that names, paths and addresses have; or the one
/// cell.
fn word(rows: &[&[Cell]], at: At) -> (At, At) {
    if let Some((_, from, to)) = url_at(rows, at) {
        return (from, to);
    }
    let Some(row) = rows.get(at.1) else { return (at, at) };
    let part = |x: usize| {
        // (The accented and Greek letters of CP437, whatever its code page.)
        row.get(x).is_some_and(|c| c.ch.is_ascii_alphanumeric() || b"-_.:@~/+#&=%".contains(&c.ch) || is_letter(c.ch))
    };
    if !part(at.0) {
        return (at, at);
    }
    let from = (0..=at.0).rev().take_while(|&x| part(x)).last().unwrap_or(at.0);
    let mut to = (at.0..row.len()).take_while(|&x| part(x)).last().unwrap_or(at.0);
    // The end of a sentence is no part of its last word.
    while to > at.0 && b".:".contains(&row[to].ch) {
        to -= 1;
    }
    ((from, at.1), (to, at.1))
}

fn is_letter(ch: u8) -> bool {
    matches!(ch, 0x80..=0xA5 | 0xE0..=0xEB | 0xED..=0xEE)
}

/// What a web address can start with, and nothing else: the BBS says what is
/// on the screen, and a click must not run something on this computer.
const SCHEMES: [&str; 5] = ["https://", "http://", "ftps://", "ftp://", "www."];

/// Whether BadTerm opens this address: only the web's kinds.
pub fn can_open(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    SCHEMES[..4].iter().any(|s| lower.len() > s.len() && lower.starts_with(s))
        && !url.chars().any(|c| c.is_whitespace() || c.is_control() || c == '"')
}

/// The web address a cell is in, if it is in one, with its first and last
/// cells. It may go on from the end of a row to the next.
pub fn url_at(rows: &[&[Cell]], (x, y): At) -> Option<(String, At, At)> {
    let part = |b: u8| b.is_ascii_graphic() && !b"\"<>\\^`{|}".contains(&b);
    let cols = rows.first()?.len();
    if x >= cols || rows.iter().any(|r| r.len() != cols) {
        return None;
    }
    let cell = |i: usize| rows.get(i / cols).map(|r| r[i % cols].ch);
    let at = y * cols + x;
    cell(at).filter(|&c| part(c))?;
    let from = (0..=at).rev().take(2048).take_while(|&i| cell(i).is_some_and(part)).last()?;
    let to = (at..).take(2048).take_while(|&i| cell(i).is_some_and(part)).last()?;
    let text: String = (from..=to).filter_map(cell).map(char::from).collect();
    let lower = text.to_ascii_lowercase();
    // The last address that starts at or before the cell.
    let starts = |i: usize| SCHEMES.iter().any(|s| lower[i..].starts_with(s));
    let mut start = (0..=at - from).rev().find(|&i| starts(i))?;
    // (The `www.` of `http://www.` is not where it starts.)
    if let Some(whole) = SCHEMES[..4].iter().find(|s| lower[..start].ends_with(*s)) {
        start -= whole.len();
    }
    // What ends a sentence or closes a bracket round it is not its own.
    let mut url = &text[start..];
    loop {
        let open = |a: char, b: char| url.matches(a).count() < url.matches(b).count();
        url = match url.chars().last()? {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' => &url[..url.len() - 1],
            ')' if open('(', ')') => &url[..url.len() - 1],
            ']' if open('[', ']') => &url[..url.len() - 1],
            _ => break,
        };
    }
    let (first, last) = (from + start, from + start + url.len() - 1);
    let whole = if url.to_ascii_lowercase().starts_with("www.") { format!("http://{url}") } else { url.to_string() };
    let place = |i: usize| (i % cols, i / cols);
    (at <= last && can_open(&whole)).then(|| (whole, place(first), place(last)))
}

#[cfg(test)]
mod tests {
    use badterm_core::Terminal;
    use badterm_core::export;

    use super::*;

    fn rows(t: &Terminal) -> Vec<&[Cell]> {
        (0..t.screen.rows()).map(|y| t.screen.row(y)).collect()
    }

    #[test]
    fn selects_a_run_across_lines() {
        let mut t = Terminal::new(10, 3, 0);
        // Held at the last column, so the full first row and CR LF are one row.
        t.screen.wrap = badterm_core::screen::Wrap::Vt;
        t.feed(b"first line\r\nsecond\r\nthird");
        let rows = rows(&t);
        let run = |anchor, head| Selection { anchor, head, shape: Shape::Run };

        // Dragged backwards, from "th" of "third" up to "line".
        let s = run((1, 2), (6, 0));
        assert!(s.contains(6, 0) && s.contains(0, 1) && s.contains(9, 1) && s.contains(1, 2));
        assert!(!s.contains(5, 0) && !s.contains(2, 2));
        assert_eq!(export::text(&s.lines(&rows)), "line\nsecond\nth\n");
        assert_eq!(export::text(&run((0, 1), (2, 1)).lines(&rows)), "sec\n");
    }

    #[test]
    fn selects_a_rectangle() {
        let mut t = Terminal::new(20, 3, 0);
        t.feed(b"one   two   three\r\nfour  five  six\r\nseven eight nine");
        let s = Selection { anchor: (10, 2), head: (6, 0), shape: Shape::Rect };
        assert!(s.contains(6, 1) && s.contains(10, 0) && !s.contains(5, 1) && !s.contains(11, 1));
        assert_eq!(export::text(&s.lines(&rows(&t))), "two\nfive\neight\n");
    }

    #[test]
    fn a_double_click_takes_a_word_and_a_third_the_line() {
        let mut t = Terminal::new(40, 2, 0);
        t.feed(b"Write to sysop@vortexbbs.com. Ask (me)\r\nnext line");
        let rows = rows(&t);
        let text = |grain: Grain, from: At, to: At| {
            let s = stretch(grain.around(&rows, from), grain.around(&rows, to), Shape::Run);
            export::text(&s.lines(&rows)).trim_end().to_string()
        };
        assert_eq!(text(Grain::Word, (14, 0), (14, 0)), "sysop@vortexbbs.com");
        assert_eq!(text(Grain::Word, (36, 0), (36, 0)), "me");
        assert_eq!(text(Grain::Word, (34, 0), (34, 0)), "(");
        // Dragged on, either way, by words.
        assert_eq!(text(Grain::Word, (7, 0), (12, 0)), "to sysop@vortexbbs.com");
        assert_eq!(text(Grain::Word, (7, 0), (2, 0)), "Write to");
        assert_eq!(text(Grain::Line, (7, 0), (7, 0)), "Write to sysop@vortexbbs.com. Ask (me)");
        assert_eq!(text(Grain::Line, (7, 1), (7, 0)), "Write to sysop@vortexbbs.com. Ask (me)\nnext line");
        assert_eq!([0, 1, 2, 3].map(Grain::of_clicks), [Grain::Character, Grain::Character, Grain::Word, Grain::Line]);
    }

    #[test]
    fn addresses_are_found() {
        let mut t = Terminal::new(40, 6, 0);
        t.feed(b"See (https://badterm.com/x_(y)).\r\nGo to www.vortexbbs.com, now!\r\n");
        t.feed(b"or at this one http://example.org/a/long/one?q=1.\r\nfile:///etc/passwd javascript:x");
        let rows = rows(&t);
        let url = |x, y| url_at(&rows, (x, y)).map(|(u, ..)| u);
        // In brackets, with brackets of its own, before a full stop.
        for x in [5, 12, 28] {
            assert_eq!(url(x, 0).as_deref(), Some("https://badterm.com/x_(y)"), "{x}");
        }
        assert_eq!((url(0, 0), url(4, 0), url(30, 0), url(31, 0)), (None, None, None, None));
        assert_eq!(url(8, 1).as_deref(), Some("http://www.vortexbbs.com"));
        // Over the end of a row.
        assert_eq!(url(20, 2).as_deref(), Some("http://example.org/a/long/one?q=1"));
        assert_eq!(url(3, 3), url(20, 2));
        assert_eq!(url_at(&rows, (3, 3)).map(|(_, a, b)| (a, b)), Some(((15, 2), (7, 3))));
        // A double click on one copies it whole, as it is written.
        let picked = |at: At| {
            let (a, b) = Grain::Word.around(&rows, at);
            stretch((a, b), (a, b), Shape::Run).url(&rows)
        };
        assert_eq!(picked((3, 3)).as_deref(), Some("http://example.org/a/long/one?q=1"));
        assert_eq!(picked((8, 1)).as_deref(), Some("www.vortexbbs.com"));
        assert_eq!(picked((0, 2)), None);
        // Nothing that is not the web's.
        assert_eq!((url(10, 4), url(22, 4)), (None, None));
        for bad in ["file:///etc/passwd", "javascript:alert(1)", "https://", "calc.exe", "http://a b", "-http://x"] {
            assert!(!can_open(bad), "{bad}");
        }
    }
}
