//! The text of a file that the editor has opened, with the edits of
//! texpresso's protocol applied to it exactly as texpresso applies them
//! (see `realize_change` in texpresso's `main.c`).

/// The bytes of one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Buffer {
    bytes: Vec<u8>,
}

impl Buffer {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    /// Returns the text, with invalid UTF-8 replaced.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    /// `(change path offset length data)`: replaces `length` bytes from byte
    /// `offset`. Returns false, and changes nothing, if the range is invalid.
    pub fn change(&mut self, offset: i64, length: i64, data: &[u8]) -> bool {
        match (usize::try_from(offset), usize::try_from(length)) {
            (Ok(offset), Ok(length)) => self.replace(offset, length, data),
            _ => false,
        }
    }

    /// `(change-lines path line count data)`: replaces `count` lines from
    /// line `line`, counted from 0. A line includes its line break. Like
    /// texpresso, a negative line counts as line 0, a count of 0 or less
    /// inserts without removing, and the count may run one line past the
    /// end, for an edit at a last line without a line break.
    pub fn change_lines(&mut self, line: i64, count: i64, data: &[u8]) -> bool {
        let Some(start) = self.line_start(0, line.max(0) as usize) else {
            return false;
        };
        let mut end = start;
        let mut remaining = count.max(0);
        while remaining > 0 && end < self.bytes.len() {
            if self.bytes[end] == b'\n' {
                remaining -= 1;
            }
            end += 1;
        }
        if remaining > 1 {
            return false;
        }
        self.replace(start, end - start, data)
    }

    /// `(change-range path start-line start-column end-line end-column
    /// data)`: replaces the text between two positions. Lines count from 0
    /// and columns are UTF-16 code units, as in the Language Server
    /// Protocol.
    pub fn change_range(
        &mut self,
        start_line: i64,
        start_column: i64,
        end_line: i64,
        end_column: i64,
        data: &[u8],
    ) -> bool {
        let (Ok(start_line), Ok(end_line), Ok(start_column), Ok(end_column)) = (
            usize::try_from(start_line),
            usize::try_from(end_line),
            usize::try_from(start_column),
            usize::try_from(end_column),
        ) else {
            return false;
        };
        let Some(lines) = end_line.checked_sub(start_line) else {
            return false;
        };
        let Some(start_of_line) = self.line_start(0, start_line) else {
            return false;
        };
        let Some(start) = self.utf16_offset(start_of_line, start_column) else {
            return false;
        };
        let Some(end_of_line) = self.line_start(start_of_line, lines) else {
            return false;
        };
        let Some(end) = self.utf16_offset(end_of_line, end_column) else {
            return false;
        };
        if end < start {
            return false;
        }
        self.replace(start, end - start, data)
    }

    fn replace(&mut self, offset: usize, length: usize, data: &[u8]) -> bool {
        match offset.checked_add(length) {
            Some(end) if end <= self.bytes.len() => {
                self.bytes.splice(offset..end, data.iter().copied());
                true
            }
            _ => false,
        }
    }

    /// Returns the line, counted from 1, that holds byte `offset`. An offset
    /// past the end counts as the last line.
    pub fn line_at(&self, offset: usize) -> usize {
        let end = offset.min(self.bytes.len());
        self.bytes[..end].iter().filter(|&&b| b == b'\n').count() + 1
    }

    /// Returns the byte where the line `lines` lines after the one starting
    /// at byte `from` starts.
    fn line_start(&self, from: usize, lines: usize) -> Option<usize> {
        let mut offset = from;
        let mut remaining = lines;
        while remaining > 0 && offset < self.bytes.len() {
            if self.bytes[offset] == b'\n' {
                remaining -= 1;
            }
            offset += 1;
        }
        (remaining == 0).then_some(offset)
    }

    /// Returns the byte that lies `units` UTF-16 code units after byte
    /// `from`, within the same line. Like texpresso, a position inside a
    /// character that takes two code units lands after the character.
    fn utf16_offset(&self, from: usize, units: usize) -> Option<usize> {
        let mut offset = from;
        let mut remaining = units as i64;
        while remaining > 0 {
            let lead = *self.bytes.get(offset)?;
            if lead == b'\n' {
                return None;
            }
            let (len, code_units) = match lead {
                0x00..=0x7f => (1, 1),
                0xc0..=0xdf => (2, 1),
                0xe0..=0xef => (3, 1),
                0xf0..=0xf7 => (4, 2),
                // A stray continuation byte is skipped.
                _ => (1, 0),
            };
            offset += len;
            remaining -= code_units;
            if offset > self.bytes.len() {
                return None;
            }
        }
        Some(offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(text: &str) -> Buffer {
        Buffer::new(text.as_bytes().to_vec())
    }

    #[test]
    fn changes_bytes() {
        let mut b = buffer("hello world");
        assert!(b.change(6, 5, b"there"));
        assert_eq!(b.text(), "hello there");
        assert!(!b.change(20, 1, b"x"));
        assert!(!b.change(-1, 1, b"x"));
    }

    #[test]
    fn changes_lines() {
        let mut b = buffer("a\nb\nc\n");
        assert!(b.change_lines(1, 1, b"B1\nB2\n"));
        assert_eq!(b.text(), "a\nB1\nB2\nc\n");
        // A count of 0 or less inserts before the line.
        assert!(b.change_lines(0, -1, b"top\n"));
        assert_eq!(b.text(), "top\na\nB1\nB2\nc\n");
        assert!(!b.change_lines(9, 1, b"x"));
    }

    #[test]
    fn changes_ranges_in_utf16_columns() {
        // "é" is one UTF-16 code unit and "😀" two.
        let mut b = buffer("aé😀b\nsecond\n");
        assert!(b.change_range(0, 4, 1, 2, b"X"));
        assert_eq!(b.text(), "aé😀Xcond\n");
        assert!(!b.change_range(1, 0, 0, 0, b""), "end before start");
    }

    #[test]
    fn columns_stop_at_the_end_of_the_line() {
        let mut b = buffer("a\nb");
        assert!(!b.change_range(0, 2, 0, 3, b"X"));
        // The position just before the line break is valid.
        assert!(b.change_range(0, 1, 0, 1, b"X"));
        assert_eq!(b.text(), "aX\nb");
    }

    #[test]
    fn rejects_negative_and_overflowing_line_ranges() {
        let mut b = buffer("one\ntwo\nthree\n");
        assert!(!b.change_range(-1, 0, 0, 1, b"X"));
        assert!(!b.change_range(-1, 0, i64::MAX, 0, b"X"));
        assert!(!b.change_range(0, 0, -1, 0, b"X"));
        assert_eq!(b.text(), "one\ntwo\nthree\n");
    }
}
