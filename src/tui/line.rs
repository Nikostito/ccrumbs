//! A one-line text field: the search bar, the note prompt and the viewer's `/`.
//!
//! Keys follow the shell (readline) and macOS conventions, including what macOS
//! terminals send for Option and Cmd:
//! - ← → move; Alt/Option or Ctrl + ← → (and Alt-b / Alt-f) move by word;
//!   Home / End, ^a / ^e and Cmd + ← → go to the start / end.
//! - Shift + any of those selects; typing or pasting replaces the selection.
//! - Backspace / Delete; Alt or Ctrl + Backspace delete the word before the
//!   cursor, ^w back to the previous space; Alt + Delete, Alt-d the word after it;
//!   ^u (Cmd + Backspace) deletes to the start, ^k to the end.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Style;
use ratatui::text::Span;

#[derive(Debug, Default, Clone)]
pub struct LineEdit {
    text: String,
    /// Byte offset of the cursor, always on a char boundary.
    cursor: usize,
    /// The other end of the selection, when there is one.
    anchor: Option<usize>,
}

/// What a key did to the field.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Edit {
    /// Not a key for the field.
    Ignored,
    /// The cursor or selection moved; the text is the same.
    Moved,
    /// The text changed.
    Changed,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl LineEdit {
    pub fn new(text: &str) -> LineEdit {
        LineEdit {
            text: text.to_string(),
            cursor: text.len(),
            anchor: None,
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Replace the whole text; the cursor goes to the end.
    pub fn set(&mut self, text: &str) {
        *self = LineEdit::new(text);
    }

    pub fn clear(&mut self) {
        self.set("");
    }

    pub fn has_selection(&self) -> bool {
        self.selection().is_some()
    }

    pub fn deselect(&mut self) {
        self.anchor = None;
    }

    /// Selected byte range, if any and not empty.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let a = self.anchor?;
        (a != self.cursor).then(|| (a.min(self.cursor), a.max(self.cursor)))
    }

    /// Insert text at the cursor, replacing the selection.
    pub fn insert(&mut self, s: &str) {
        self.delete_selection();
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
    }

    fn delete_selection(&mut self) -> bool {
        match self.selection() {
            Some((a, b)) => {
                self.text.replace_range(a..b, "");
                self.cursor = a;
                self.anchor = None;
                true
            }
            None => {
                self.anchor = None;
                false
            }
        }
    }

    fn prev(&self, at: usize) -> usize {
        self.text[..at]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }

    fn next(&self, at: usize) -> usize {
        self.text[at..]
            .chars()
            .next()
            .map(|c| at + c.len_utf8())
            .unwrap_or(at)
    }

    /// Start of the word before `at` (skipping the separators right before it).
    fn word_start(&self, at: usize) -> usize {
        let mut i = at;
        while i > 0 && !self.text[..i].chars().next_back().is_some_and(is_word) {
            i = self.prev(i);
        }
        while i > 0 && self.text[..i].chars().next_back().is_some_and(is_word) {
            i = self.prev(i);
        }
        i
    }

    /// Start of the space-separated chunk before `at`, like a shell's ^w.
    fn chunk_start(&self, at: usize) -> usize {
        let before = self.text[..at].trim_end();
        before
            .rfind(char::is_whitespace)
            .map(|i| i + 1)
            .unwrap_or(0)
    }

    /// End of the word after `at` (skipping the separators right after it).
    fn word_end(&self, at: usize) -> usize {
        let mut i = at;
        while i < self.text.len() && !self.text[i..].chars().next().is_some_and(is_word) {
            i = self.next(i);
        }
        while i < self.text.len() && self.text[i..].chars().next().is_some_and(is_word) {
            i = self.next(i);
        }
        i
    }

    /// Move the cursor to `to`, extending the selection when `select`.
    fn go(&mut self, to: usize, select: bool) -> Edit {
        if select {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = to;
        Edit::Moved
    }

    /// Delete from the cursor to `to` (either side), or the selection if there is one.
    fn delete_to(&mut self, to: usize) -> Edit {
        if self.delete_selection() {
            return Edit::Changed;
        }
        let (a, b) = (to.min(self.cursor), to.max(self.cursor));
        if a == b {
            return Edit::Moved;
        }
        self.text.replace_range(a..b, "");
        self.cursor = a;
        Edit::Changed
    }

    /// Apply an editing key. Callers handle their own shortcuts first.
    pub fn key(&mut self, k: &KeyEvent) -> Edit {
        let m = k.modifiers;
        let shift = m.contains(KeyModifiers::SHIFT);
        let ctrl = m.contains(KeyModifiers::CONTROL);
        let alt = m.contains(KeyModifiers::ALT);
        let cmd = m.intersects(KeyModifiers::SUPER | KeyModifiers::META);
        let (start, end) = (0, self.text.len());
        match k.code {
            KeyCode::Left if cmd => self.go(start, shift),
            KeyCode::Right if cmd => self.go(end, shift),
            KeyCode::Left if alt || ctrl => self.go(self.word_start(self.cursor), shift),
            KeyCode::Right if alt || ctrl => self.go(self.word_end(self.cursor), shift),
            KeyCode::Left => {
                if !shift && let Some((a, _)) = self.selection() {
                    self.anchor = None;
                    self.cursor = a;
                    return Edit::Moved;
                }
                self.go(self.prev(self.cursor), shift)
            }
            KeyCode::Right => {
                if !shift && let Some((_, b)) = self.selection() {
                    self.anchor = None;
                    self.cursor = b;
                    return Edit::Moved;
                }
                self.go(self.next(self.cursor), shift)
            }
            KeyCode::Home => self.go(start, shift),
            KeyCode::End => self.go(end, shift),
            KeyCode::Backspace if cmd => self.delete_to(start),
            KeyCode::Backspace if alt || ctrl => self.delete_to(self.word_start(self.cursor)),
            KeyCode::Backspace => self.delete_to(self.prev(self.cursor)),
            KeyCode::Delete if cmd => self.delete_to(end),
            KeyCode::Delete if alt || ctrl => self.delete_to(self.word_end(self.cursor)),
            KeyCode::Delete => self.delete_to(self.next(self.cursor)),
            // AltGr arrives as Ctrl+Alt on Windows: `@`, `#`, `{` … are text.
            KeyCode::Char(c) if ctrl && alt && !c.is_ascii_alphabetic() => {
                self.insert(c.encode_utf8(&mut [0; 4]));
                Edit::Changed
            }
            KeyCode::Char(c) if ctrl || alt => match c.to_ascii_lowercase() {
                'a' if ctrl => self.go(start, shift),
                'e' if ctrl => self.go(end, shift),
                'b' if alt => self.go(self.word_start(self.cursor), shift),
                'f' if alt => self.go(self.word_end(self.cursor), shift),
                'b' if ctrl => self.go(self.prev(self.cursor), shift),
                'f' if ctrl => self.go(self.next(self.cursor), shift),
                'd' if alt => self.delete_to(self.word_end(self.cursor)),
                'd' if ctrl => self.delete_to(self.next(self.cursor)),
                'h' if ctrl => self.delete_to(self.prev(self.cursor)),
                'w' if ctrl => self.delete_to(self.chunk_start(self.cursor)),
                'u' if ctrl => self.delete_to(start),
                'k' if ctrl => self.delete_to(end),
                _ => Edit::Ignored,
            },
            KeyCode::Char(c) => {
                self.insert(c.encode_utf8(&mut [0; 4]));
                Edit::Changed
            }
            _ => Edit::Ignored,
        }
    }

    /// The field drawn into `width` columns: text, a block cursor and the selection,
    /// scrolled so the cursor stays in view.
    pub fn spans(
        &self,
        width: usize,
        text: Style,
        cursor: Style,
        sel: Style,
    ) -> Vec<Span<'static>> {
        use unicode_width::UnicodeWidthChar;
        let w = |c: char| c.width().unwrap_or(0);
        let sel_range = self.selection();
        // Cells: (byte offset, char) plus a final cursor cell after the text.
        let cells: Vec<(usize, char)> = self.text.char_indices().collect();
        let at = cells
            .iter()
            .position(|(i, _)| *i >= self.cursor)
            .unwrap_or(cells.len());
        let width = width.max(2);
        // First visible cell: as far left as possible while the cursor fits.
        let mut first = 0;
        let used = |from: usize| -> usize {
            cells[from..at].iter().map(|(_, c)| w(*c)).sum::<usize>() + 1
        };
        while first < at && used(first) > width {
            first += 1;
        }
        let mut out: Vec<Span<'static>> = Vec::new();
        let mut room = width;
        let push = |s: String, st: Style, out: &mut Vec<Span<'static>>| match out.last_mut() {
            Some(last) if last.style == st => last.content.to_mut().push_str(&s),
            _ => out.push(Span::styled(s, st)),
        };
        for (k, &(i, c)) in cells.iter().enumerate().skip(first) {
            let cw = w(c);
            if cw > room {
                break;
            }
            room -= cw;
            let st = if k == at {
                cursor
            } else if sel_range.is_some_and(|(a, b)| i >= a && i < b) {
                sel
            } else {
                text
            };
            push(c.to_string(), st, &mut out);
        }
        if at == cells.len() && room > 0 {
            push(" ".into(), cursor, &mut out);
        }
        out
    }

    /// Columns `spans` takes for this text (at most `width`).
    pub fn width(&self, width: usize) -> usize {
        (crate::text::width(&self.text) + 1).min(width.max(2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, m)
    }
    fn press(l: &mut LineEdit, code: KeyCode, m: KeyModifiers) -> Edit {
        l.key(&key(code, m))
    }
    const N: KeyModifiers = KeyModifiers::NONE;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

    #[test]
    fn moves_and_inserts_mid_text() {
        let mut l = LineEdit::new("helo world");
        press(&mut l, KeyCode::Home, N);
        for _ in 0..3 {
            press(&mut l, KeyCode::Right, N);
        }
        press(&mut l, KeyCode::Char('l'), N);
        assert_eq!(l.as_str(), "hello world");
        press(&mut l, KeyCode::End, N);
        press(&mut l, KeyCode::Char('!'), N);
        assert_eq!(l.as_str(), "hello world!");
    }

    #[test]
    fn word_moves_like_macos_option_arrows() {
        let mut l = LineEdit::new("fix rate-limit bug");
        // Option+← in Terminal.app / iTerm2 / Ghostty arrives as Alt-b.
        press(&mut l, KeyCode::Char('b'), ALT);
        assert_eq!(&l.as_str()[l.cursor..], "bug");
        press(&mut l, KeyCode::Left, ALT);
        assert_eq!(&l.as_str()[l.cursor..], "limit bug");
        press(&mut l, KeyCode::Left, CTRL);
        assert_eq!(&l.as_str()[l.cursor..], "rate-limit bug");
        press(&mut l, KeyCode::Char('f'), ALT);
        assert_eq!(&l.as_str()[l.cursor..], "-limit bug");
        press(&mut l, KeyCode::Right, ALT);
        assert_eq!(&l.as_str()[l.cursor..], " bug");
        // Cmd+← / Cmd+→ arrive as ^a / ^e.
        press(&mut l, KeyCode::Char('a'), CTRL);
        assert_eq!(l.cursor, 0);
        press(&mut l, KeyCode::Char('e'), CTRL);
        assert_eq!(l.cursor, l.as_str().len());
    }

    #[test]
    fn deletes_words_and_lines() {
        let mut l = LineEdit::new("one p:two three");
        press(&mut l, KeyCode::Backspace, ALT);
        assert_eq!(l.as_str(), "one p:two ");
        // ^w deletes back to the space, like a shell; Alt-Backspace stops at `:`.
        press(&mut l, KeyCode::Char('w'), CTRL);
        assert_eq!(l.as_str(), "one ");
        let mut l = LineEdit::new("one two three");
        press(&mut l, KeyCode::Home, N);
        press(&mut l, KeyCode::Char('d'), ALT);
        assert_eq!(l.as_str(), " two three");
        press(&mut l, KeyCode::Delete, ALT);
        assert_eq!(l.as_str(), " three");
        press(&mut l, KeyCode::Right, ALT);
        press(&mut l, KeyCode::Left, N);
        press(&mut l, KeyCode::Char('u'), CTRL);
        assert_eq!(l.as_str(), "e");
        press(&mut l, KeyCode::Char('k'), CTRL);
        assert_eq!(l.as_str(), "");
    }

    #[test]
    fn selection_is_replaced_by_typing() {
        let mut l = LineEdit::new("p:api bucket");
        press(&mut l, KeyCode::Left, ALT | SHIFT);
        assert_eq!(l.selection(), Some((6, 12)));
        press(&mut l, KeyCode::Char('R'), SHIFT);
        assert_eq!(l.as_str(), "p:api R");
        press(&mut l, KeyCode::Home, SHIFT);
        press(&mut l, KeyCode::Backspace, N);
        assert_eq!(l.as_str(), "");
        let mut l = LineEdit::new("abcdef");
        press(&mut l, KeyCode::Left, SHIFT);
        press(&mut l, KeyCode::Left, SHIFT);
        l.insert("XY");
        assert_eq!(l.as_str(), "abcdXY");
        // An arrow without Shift collapses the selection.
        press(&mut l, KeyCode::Left, SHIFT);
        press(&mut l, KeyCode::Left, N);
        assert!(!l.has_selection());
        assert_eq!(l.cursor, 5);
    }

    #[test]
    fn altgr_types() {
        let mut l = LineEdit::default();
        press(&mut l, KeyCode::Char('#'), CTRL | ALT);
        press(&mut l, KeyCode::Char('q'), CTRL | ALT);
        assert_eq!(l.as_str(), "#");
    }

    #[test]
    fn multibyte_text() {
        let mut l = LineEdit::new("café ñ");
        press(&mut l, KeyCode::Left, N);
        press(&mut l, KeyCode::Left, N);
        press(&mut l, KeyCode::Backspace, N);
        assert_eq!(l.as_str(), "caf ñ");
        assert_eq!(press(&mut l, KeyCode::F(5), N), Edit::Ignored);
    }

    #[test]
    fn scrolls_to_keep_the_cursor_visible() {
        let l = LineEdit::new("0123456789");
        let s = l.spans(5, Style::new(), Style::new(), Style::new());
        let shown: String = s.iter().map(|s| s.content.to_string()).collect();
        assert_eq!(shown, "6789 ");
    }
}
