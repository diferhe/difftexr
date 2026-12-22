//! Makes SyncTeX point at the files that the user edits instead of at the
//! generated document.
//!
//! SyncTeX links positions in the PDF with lines of the files that TeX read.
//! For a difftexr result those are lines of the generated `diff.tex`. A
//! [`LineMap`] records, for each line of `diff.tex`, the file and line of
//! the new version it came from, and [`rewrite`] uses it to change a
//! `.synctex` file so that a PDF viewer jumps to, and from, the original
//! files.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{self, BufReader, Read};
use std::num::{IntErrorKind, ParseIntError};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::Diff;
use crate::project::{Flattened, path_for_tex, tex_name};

/// For each line of a generated document, the file and line that it came
/// from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineMap {
    /// The generated document, as an absolute path.
    pub output: PathBuf,
    /// The files of the new version, as absolute paths.
    pub files: Vec<PathBuf>,
    /// For line `n` of the generated document (counted from 1), entry
    /// `n - 1` holds the index into `files` and the line there, counted
    /// from 1.
    pub lines: Vec<(usize, usize)>,
}

const HEADER_PREFIX: &str = "difftexr line map ";
const VERSION: &str = "1";

impl LineMap {
    /// Recognizes maps of any version so they can be replaced during regeneration.
    pub fn has_header(reader: impl Read) -> io::Result<bool> {
        let mut bytes = BufReader::new(reader).bytes();
        for expected in HEADER_PREFIX.bytes() {
            if bytes.next().transpose()? != Some(expected) {
                return Ok(false);
            }
        }
        let mut has_digit = false;
        loop {
            match bytes.next().transpose()? {
                Some(b'0'..=b'9') => has_digit = true,
                None | Some(b'\n') => return Ok(has_digit),
                Some(b'\r') => return Ok(has_digit && bytes.next().transpose()? == Some(b'\n')),
                _ => return Ok(false),
            }
        }
    }

    /// Builds the map for `diff`, the result of comparing against
    /// `new`. `files` holds the absolute paths of `new.files`.
    pub fn new(diff: &Diff, new: &Flattened, output: PathBuf, files: Vec<PathBuf>) -> Self {
        let lines = diff
            .line_source_positions()
            .into_iter()
            .map(|pos| new.locate(pos))
            .collect();
        Self {
            output,
            files,
            lines,
        }
    }

    /// Writes the map in a simple text format.
    pub fn to_text(&self) -> String {
        let output = path_for_tex(&self.output);
        let mut text = format!(
            "{HEADER_PREFIX}{VERSION}\noutput {}\n",
            String::from_utf8_lossy(&output)
        );
        for (i, file) in self.files.iter().enumerate() {
            let _ = writeln!(
                text,
                "file {i} {}",
                String::from_utf8_lossy(&path_for_tex(file))
            );
        }
        for (file, line) in &self.lines {
            let _ = writeln!(text, "{file} {line}");
        }
        text
    }

    /// Reads a map written by [`LineMap::to_text`].
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut rows = text.lines();
        if rows.next().and_then(|row| row.strip_prefix(HEADER_PREFIX)) != Some(VERSION) {
            return Err("this is not a difftexr line map".to_owned());
        }
        let output = rows
            .next()
            .and_then(|row| row.strip_prefix("output "))
            .map(PathBuf::from)
            .ok_or("the line map does not name its document")?;
        let mut files = HashMap::new();
        let mut lines = Vec::new();
        for (number, row) in rows.enumerate() {
            let bad = || format!("line {} of the line map is malformed", number + 3);
            let file_index = |index: &str| {
                index.parse::<usize>().map_err(|_| {
                    format!(
                        "invalid or out-of-range file index {index:?} on line {} of the line map",
                        number + 3
                    )
                })
            };
            if let Some(rest) = row.strip_prefix("file ") {
                let (index, path) = rest.split_once(' ').ok_or_else(bad)?;
                let index = file_index(index)?;
                if files.insert(index, PathBuf::from(path)).is_some() {
                    return Err(format!("duplicate file index {index} in the line map"));
                }
            } else {
                let (file, line) = row.split_once(' ').ok_or_else(bad)?;
                let line: usize = line.parse().map_err(|_| bad())?;
                lines.push((file_index(file)?, line));
            }
        }
        let file_count = files.len();
        let files = (0..file_count)
            .map(|index| {
                files.remove(&index).ok_or_else(|| {
                    let mut error = format!("the line map is missing file index {index}");
                    if let Some(bad) = files.keys().filter(|&&key| key >= file_count).min() {
                        let _ = write!(error, ", and file index {bad} is out of range");
                    }
                    error
                })
            })
            .collect::<Result<_, _>>()?;
        if let Some(&(file, _)) = lines.iter().find(|&&(file, _)| file >= file_count) {
            return Err(format!(
                "a line mapping uses out-of-range file index {file}"
            ));
        }
        Ok(Self {
            output,
            files,
            lines,
        })
    }
}

/// Rewrites a SyncTeX file so that its records for the generated document
/// (`map.output`) point at the files in `map`. Relative paths in the SyncTeX
/// file are relative to `base`, the directory of the SyncTeX file.
///
/// Records of other files, such as packages, are left as they are. The byte
/// counts on the `!` lines are recomputed, because the rewritten records
/// have different lengths.
///
/// The rewrite stops with an error if the rewritten text would be longer
/// than [`MAX_REWRITTEN`]. Rewritten records can be several times as long
/// as the old ones, so without a limit the copy could need many times the
/// memory of the file.
pub fn rewrite(synctex: &str, map: &LineMap, base: &Path) -> Result<String, String> {
    rewrite_with_limit(synctex, map, base, MAX_REWRITTEN)
}

/// The most text, in bytes, that [`rewrite`] writes. This is twice the most
/// that difftexr unpacks from a compressed SyncTeX file.
pub const MAX_REWRITTEN: usize = 1 << 30;

/// Like [`rewrite`], with `max` in place of [`MAX_REWRITTEN`]. Tests use a
/// small limit.
fn rewrite_with_limit(
    synctex: &str,
    map: &LineMap,
    base: &Path,
    max: usize,
) -> Result<String, String> {
    let generated = canonical(&map.output);
    let files: Vec<PathBuf> = map.files.iter().map(|f| canonical(f)).collect();
    let mut inputs: HashMap<i32, bool> = HashMap::new();
    // Tags that an earlier run already declared for the files in the map.
    // Reusing them makes a second run change nothing.
    let mut existing: HashMap<usize, i32> = HashMap::new();
    let mut highest_tag = 0_i32;
    for line in synctex.lines() {
        if let Some((tag, path)) = input_line(line)? {
            highest_tag = highest_tag.max(tag);
            let path = canonical(&base.join(path));
            let is_generated = !path.as_os_str().is_empty() && path == generated;
            inputs.insert(tag, is_generated);
            if let Some(file) = files.iter().position(|f| *f == path) {
                existing.entry(file).or_insert(tag);
            }
        }
    }
    if !inputs.values().any(|&is_generated| is_generated) {
        return Err(format!(
            "the SyncTeX file does not mention {}",
            String::from_utf8_lossy(&path_for_tex(&generated))
        ));
    }
    let tags = (0..map.files.len())
        .map(|file| {
            if let Some(&tag) = existing.get(&file) {
                return Ok(tag);
            }
            highest_tag = highest_tag.checked_add(1).ok_or_else(|| {
                format!(
                    "cannot allocate a SyncTeX input tag because it would exceed {}",
                    i32::MAX
                )
            })?;
            Ok(highest_tag)
        })
        .collect::<Result<Vec<_>, String>>()?;
    // The names for the new `Input:` lines. A viewer reads them, so a name
    // that TeX tools cannot read stops the rewrite.
    let mut names = Vec::with_capacity(map.files.len());
    for (i, file) in map.files.iter().enumerate() {
        names.push(if existing.contains_key(&i) {
            String::new()
        } else {
            String::from_utf8_lossy(&tex_name(file, base)?).into_owned()
        });
    }

    // The rewritten records are about as long as the old ones. Some room on
    // top keeps a slightly longer text from doubling the buffer.
    let room = synctex.len() + synctex.len() / 8 + 4096;
    let mut out = Bounded {
        text: String::with_capacity(room.min(max)),
        max,
    };
    let mut piece = String::new();
    let mut last_count_line = 0;
    let mut added_inputs = false;
    for line in synctex.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let ending = &line[body.len()..];
        // The new inputs go just before the first line after the existing
        // ones, so that they are declared before any record uses them.
        if !added_inputs && body.starts_with("Output:") {
            let input_ending = if ending.is_empty() { "\n" } else { ending };
            for (i, (name, tag)) in names.iter().zip(&tags).enumerate() {
                if !existing.contains_key(&i) {
                    piece.clear();
                    let _ = write!(piece, "Input:{tag}:{name}{input_ending}");
                    out.push(&piece)?;
                }
            }
            added_inputs = true;
        }
        // `!<n>` gives the number of bytes from the previous such line, or
        // from the start of the file, to this line.
        if body.starts_with('!') && body[1..].bytes().all(|b| b.is_ascii_digit()) {
            let count = out.text.len() - last_count_line;
            last_count_line = out.text.len();
            piece.clear();
            let _ = write!(piece, "!{count}{ending}");
            out.push(&piece)?;
            continue;
        }
        match record(body)? {
            Some((kind, tag, number, rest)) if inputs.get(&tag) == Some(&true) => {
                let mapped = number
                    .checked_sub(1)
                    .and_then(|index| usize::try_from(index).ok())
                    .and_then(|index| map.lines.get(index));
                match mapped {
                    Some(&(file, original)) => {
                        let tag = tags.get(file).ok_or_else(|| {
                            format!("a line mapping uses out-of-range file index {file}")
                        })?;
                        piece.clear();
                        let _ = write!(piece, "{kind}{tag},{original}{rest}{ending}");
                        out.push(&piece)?;
                    }
                    None => out.push(line)?,
                }
            }
            _ => out.push(line)?,
        }
    }
    Ok(out.text)
}

/// Text that may not grow past `max` bytes. Its buffer grows by a quarter
/// at a time and never past `max`, instead of doubling as a `String` does.
struct Bounded {
    text: String,
    max: usize,
}

impl Bounded {
    fn push(&mut self, piece: &str) -> Result<(), String> {
        let left = self.max - self.text.len();
        if piece.len() > left {
            return Err(format!(
                "the rewritten SyncTeX text would be longer than {}, which is more than \
                 difftexr writes",
                size_text(self.max)
            ));
        }
        if self.text.capacity() - self.text.len() < piece.len() {
            let more = (self.text.len() / 4).max(piece.len()).min(left);
            self.text.reserve_exact(more);
        }
        self.text.push_str(piece);
        Ok(())
    }
}

/// Writes a number of bytes in whole GiB or MiB where it can.
fn size_text(bytes: usize) -> String {
    if bytes.is_multiple_of(1 << 30) {
        format!("{} GiB", bytes >> 30)
    } else if bytes.is_multiple_of(1 << 20) {
        format!("{} MiB", bytes >> 20)
    } else {
        format!("{bytes} bytes")
    }
}

/// Splits an `Input:<tag>:<path>` line. SyncTeX readers store tags as signed
/// 32-bit integers.
fn input_line(line: &str) -> Result<Option<(i32, &str)>, String> {
    let Some((tag, path)) = line.strip_prefix("Input:").and_then(|s| s.split_once(':')) else {
        return Ok(None);
    };
    Ok(parse_number(tag, "input tag")?.map(|tag| (tag, path)))
}

/// Splits a content record such as `(1,35:...)` into its kind, the input
/// tag, the line number and the rest. Records of these kinds are boxes,
/// glue, kerns, rules, mathematics and forms. Other lines, such as `)` or
/// `{1`, have no input tag.
fn record(line: &str) -> Result<Option<(char, i32, u64, &str)>, String> {
    let Some(kind) = line.chars().next().filter(|c| "[(vhxkg$rf".contains(*c)) else {
        return Ok(None);
    };
    let rest = &line[kind.len_utf8()..];
    let Some((tag, after)) = rest.split_once(',') else {
        return Ok(None);
    };
    let Some(tag) = parse_number(tag, "input tag")? else {
        return Ok(None);
    };
    let digits = after.bytes().take_while(u8::is_ascii_digit).count();
    Ok(parse_number(&after[..digits], "line number")?
        .map(|number| (kind, tag, number, &after[digits..])))
}

/// Parses a nonnegative field. Positive overflow is an error. Other invalid
/// fields return `Ok(None)` so the caller can leave the row unchanged.
fn parse_number<T: FromStr<Err = ParseIntError>>(
    value: &str,
    field: &str,
) -> Result<Option<T>, String> {
    if value.starts_with('-') {
        return Ok(None);
    }
    match value.parse() {
        Ok(number) => Ok(Some(number)),
        Err(error) if *error.kind() == IntErrorKind::PosOverflow => {
            Err(format!("the SyncTeX {field} {value:?} is out of range"))
        }
        Err(_) => Ok(None),
    }
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map() -> LineMap {
        LineMap {
            output: PathBuf::from("/work/diff.tex"),
            files: vec![
                PathBuf::from("/work/main.tex"),
                PathBuf::from("/work/ch/a.tex"),
            ],
            lines: vec![(0, 1), (0, 2), (1, 7)],
        }
    }

    #[test]
    fn reads_back_what_it_writes() {
        let map = map();
        assert_eq!(LineMap::parse(&map.to_text()), Ok(map));
    }

    #[test]
    fn recognizes_complete_headers_of_any_version() {
        let long_version = "9".repeat(10_000);
        for version in [VERSION, "10", &long_version] {
            for ending in ["", "\n", "\r\n"] {
                let header = format!("{HEADER_PREFIX}{version}{ending}");
                assert!(LineMap::has_header(header.as_bytes()).unwrap());
            }
        }
        for suffix in ["", "\n", "10\r", "10 another format\n", "-1\n", "１\n"] {
            let header = format!("{HEADER_PREFIX}{suffix}");
            assert!(
                !LineMap::has_header(header.as_bytes()).unwrap(),
                "{header:?}"
            );
        }
        assert!(LineMap::has_header(&b"difftexr line map 10\n\xffOther data\n"[..]).unwrap());
        assert!(LineMap::parse("difftexr line map 10\noutput diff.tex\n").is_err());
    }

    #[test]
    fn rewrites_records_of_the_generated_document() {
        let synctex = "SyncTeX Version:1\n\
            Input:1:/work/diff.tex\n\
            Input:2:/tex/article.cls\n\
            Output:pdf\n\
            Content:\n\
            !60\n\
            {1\n\
            (1,3:10,20:30,0,0\n\
            x1,2:11,20\n\
            g2,5:12,20\n\
            )\n\
            }1\n\
            !39\n";
        let rewritten = rewrite(synctex, &map(), Path::new("/")).unwrap();
        let lines: Vec<&str> = rewritten.lines().collect();
        assert_eq!(lines[3], "Input:3:/work/main.tex");
        assert_eq!(lines[4], "Input:4:/work/ch/a.tex");
        // Line 3 of diff.tex is line 7 of ch/a.tex, and line 2 is line 2 of
        // main.tex. Records of other files stay as they are.
        assert!(lines.contains(&"(4,7:10,20:30,0,0"));
        assert!(lines.contains(&"x3,2:11,20"));
        assert!(lines.contains(&"g2,5:12,20"));
        // Each count is the number of bytes since the previous count line.
        let first = rewritten.find("!").unwrap();
        assert!(rewritten[first..].starts_with(&format!("!{first}\n")));
        let second = rewritten[first + 1..].find("!").unwrap() + first + 1;
        assert!(rewritten[second..].starts_with(&format!("!{}", second - first)));
    }

    #[test]
    fn a_second_run_changes_nothing() {
        let synctex = "SyncTeX Version:1\n\
            Input:1:/work/diff.tex\n\
            Output:pdf\n\
            Content:\n\
            !40\n\
            (1,3:10,20:30,0,0\n\
            !19\n";
        let once = rewrite(synctex, &map(), Path::new("/")).unwrap();
        let twice = rewrite(&once, &map(), Path::new("/")).unwrap();
        assert_eq!(once, twice);
    }

    #[test]
    fn stops_when_the_rewritten_text_is_too_long() {
        let synctex = "SyncTeX Version:1\n\
            Input:1:/work/diff.tex\n\
            Output:pdf\n\
            Content:\n\
            !40\n\
            (1,3:10,20:30,0,0\n\
            !19\n";
        let once = rewrite(synctex, &map(), Path::new("/")).unwrap();
        let exact = rewrite_with_limit(synctex, &map(), Path::new("/"), once.len()).unwrap();
        assert_eq!(exact, once);
        assert!(exact.capacity() <= once.len());
        let error =
            rewrite_with_limit(synctex, &map(), Path::new("/"), once.len() - 1).unwrap_err();
        assert!(error.contains("longer than"), "{error}");
    }

    #[test]
    fn refuses_a_synctex_file_for_another_document() {
        let synctex = "SyncTeX Version:1\nInput:1:/elsewhere/x.tex\nOutput:pdf\n";
        assert!(rewrite(synctex, &map(), Path::new("/")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn names_files_without_a_drive_letter_relative_to_the_synctex_file() {
        let volume = r"\\?\Volume{00000000-0000-0000-0000-000000000000}";
        let other = r"\\?\Volume{11111111-1111-1111-1111-111111111111}";
        let map = LineMap {
            output: PathBuf::from(format!(r"{volume}\work\diff.tex")),
            files: vec![
                PathBuf::from(format!(r"{volume}\work\main.tex")),
                PathBuf::from(format!(r"{volume}\work\ch\a.tex")),
            ],
            lines: vec![(0, 1), (1, 7)],
        };
        let synctex = format!(
            "SyncTeX Version:1\nInput:1:{volume}\\work\\diff.tex\nOutput:pdf\nContent:\n\
             !40\n(1,2:10,20:30,0,0\n!19\n"
        );
        let base = PathBuf::from(format!(r"{volume}\work"));
        let rewritten = rewrite(&synctex, &map, &base).unwrap();
        let lines: Vec<&str> = rewritten.lines().collect();
        assert!(lines.contains(&"Input:2:./main.tex"), "{rewritten}");
        assert!(lines.contains(&"Input:3:./ch/a.tex"), "{rewritten}");
        assert!(lines.contains(&"(3,7:10,20:30,0,0"), "{rewritten}");
        // Next to another volume no name works, and nothing is written.
        let error = rewrite(&synctex, &map, &PathBuf::from(format!(r"{other}\work"))).unwrap_err();
        assert!(error.contains("TeX cannot read"), "{error}");
    }

    #[test]
    fn checks_the_limit_for_each_new_input_tag() {
        let tag = i32::MAX - 1;
        let synctex =
            format!("Input:{tag}:/work/diff.tex\nOutput:pdf\nx{tag},1:11,20\nx{tag},3:11,20\n");
        let error = rewrite(&synctex, &map(), Path::new("/")).unwrap_err();
        assert!(
            error.contains("cannot allocate a SyncTeX input tag"),
            "{error}"
        );

        let synctex = format!("Input:1:/work/main.tex\n{synctex}");
        let rewritten = rewrite(&synctex, &map(), Path::new("/")).unwrap();
        assert!(rewritten.contains(&format!("Input:{}:/work/ch/a.tex\n", i32::MAX)));
        assert!(rewritten.contains("x1,1:11,20\n"));
        assert!(rewritten.contains(&format!("x{},7:11,20\n", i32::MAX)));
        assert_eq!(rewrite(&rewritten, &map(), Path::new("/")), Ok(rewritten));
    }

    #[test]
    fn allocates_missing_tags_in_file_order_around_an_existing_tag() {
        let mut map = map();
        map.files.push(PathBuf::from("/work/ch/b.tex"));
        map.lines.push((2, 8));
        let synctex = "Input:1:/work/diff.tex\n\
            Input:7:/work/ch/a.tex\n\
            Output:pdf\n\
            x1,1:11,20\n\
            x1,3:11,20\n\
            x1,4:11,20\n";
        let expected = "Input:1:/work/diff.tex\n\
            Input:7:/work/ch/a.tex\n\
            Input:8:/work/main.tex\n\
            Input:9:/work/ch/b.tex\n\
            Output:pdf\n\
            x8,1:11,20\n\
            x7,7:11,20\n\
            x9,8:11,20\n";
        assert_eq!(rewrite(synctex, &map, Path::new("/")).unwrap(), expected);
        assert_eq!(rewrite(expected, &map, Path::new("/")).unwrap(), expected);
    }

    #[test]
    fn rejects_tags_above_i32_max_and_line_numbers_above_u64_max() {
        let tag_overflow = i64::from(i32::MAX) + 1;
        let line_overflow = u128::from(u64::MAX) + 1;
        let input = format!("Input:{tag_overflow}:/tex/article.cls");
        let tag = format!("x{tag_overflow},1:11,20");
        let number = format!("x1,{line_overflow}:11,20");
        for (row, field) in [
            (&input, "input tag"),
            (&tag, "input tag"),
            (&number, "line number"),
        ] {
            let synctex = format!("Input:1:/work/diff.tex\nOutput:pdf\n{row}\n");
            let error = rewrite(&synctex, &map(), Path::new("/")).unwrap_err();
            assert!(
                error.contains(field) && error.contains("out of range"),
                "{error}"
            );
        }
    }
}
