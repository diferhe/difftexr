//! The text of a file that the editor has opened, with the edits of
//! texpresso's protocol applied to it exactly as texpresso applies them.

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
    /// `offset`. Returns false, changing nothing, if the range is invalid.
    pub fn change(&mut self, offset: usize, length: usize, data: &str) -> bool {
        self.replace(offset, length, data)
    }

    /// `(change-lines path line count data)`: replaces `count` lines from
    /// line `line`, counted from 0. A line includes its line break.
    pub fn change_lines(&mut self, line: usize, count: usize, data: &str) -> bool {
        let Some(start) = self.line_start(0, line) else {
            return false;
        };
        // Like texpresso, this accepts a count that runs one line past the
        // end, for an edit at the last line without a final line break.
        let mut end = start;
        let mut remaining = count;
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
        start_line: usize,
        start_column: usize,
        end_line: usize,
        end_column: usize,
        data: &str,
    ) -> bool {
        let Some(start_of_line) = self.line_start(0, start_line) else {
            return false;
        };
        let Some(start) = self.utf16_offset(start_of_line, start_column) else {
            return false;
        };
        let Some(lines) = end_line.checked_sub(start_line) else {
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

    fn replace(&mut self, offset: usize, length: usize, data: &str) -> bool {
        match offset.checked_add(length) {
            Some(end) if end <= self.bytes.len() => {
                self.bytes.splice(offset..end, data.bytes());
                true
            }
            _ => false,
        }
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
    /// `from`.
    fn utf16_offset(&self, from: usize, units: usize) -> Option<usize> {
        let rest = std::str::from_utf8(&self.bytes[from..]).unwrap_or_else(|error| {
            std::str::from_utf8(&self.bytes[from..from + error.valid_up_to()]).unwrap_or("")
        });
        let mut counted = 0;
        for (i, c) in rest.char_indices() {
            if counted >= units {
                return (counted == units).then_some(from + i);
            }
            counted += c.len_utf16();
        }
        (counted == units).then_some(from + rest.len())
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
        assert!(b.change(6, 5, "there"));
        assert_eq!(b.text(), "hello there");
        assert!(!b.change(20, 1, "x"));
    }

    #[test]
    fn changes_lines() {
        let mut b = buffer("a\nb\nc\n");
        assert!(b.change_lines(1, 1, "B1\nB2\n"));
        assert_eq!(b.text(), "a\nB1\nB2\nc\n");
        // Inserting before line 0 without removing anything.
        assert!(b.change_lines(0, 0, "top\n"));
        assert_eq!(b.text(), "top\na\nB1\nB2\nc\n");
        assert!(!b.change_lines(9, 1, "x"));
    }

    #[test]
    fn changes_ranges_in_utf16_columns() {
        // "é" is one UTF-16 unit and "😀" two.
        let mut b = buffer("aé😀b\nsecond\n");
        assert!(b.change_range(0, 4, 1, 2, "X"));
        assert_eq!(b.text(), "aé😀Xcond\n");
        assert!(
            !b.change_range(0, 3, 0, 3, "?"),
            "column inside a surrogate pair"
        );
        assert!(!b.change_range(1, 0, 0, 0, ""), "end before start");
    }
}
