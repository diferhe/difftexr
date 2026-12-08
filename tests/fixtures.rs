//! Snapshot tests: runs difftexr on every pair in `tests/fixtures/*/` and
//! compares the output with the stored snapshot. Each pair runs twice, with
//! whole and with fine math markup.
//!
//! After an intended change in the output, review and accept the new
//! snapshots with `cargo insta review`.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use difftexr::graphics::Graphics;
use difftexr::project::Disk;
use difftexr::{CitationMarkup, Colour, GraphicsMarkup, MathMarkup, Options, Style};

/// This is the glob for the new version of every fixture. A fixture is either
/// `old.tex` and `new.tex`, or an `old/` and a `new/` directory, each with a
/// `main.tex` and the files it uses, such as images.
const FIXTURES: &str = "fixtures/*/{new.tex,new/main.tex}";

/// Returns whether `new_path` is the `new/main.tex` of a fixture with an
/// `old/` and a `new/` directory.
fn is_tree(new_path: &Path) -> bool {
    new_path.ends_with("new/main.tex")
}

/// Returns the directory of the fixture whose new version is `new_path`.
fn fixture_dir(new_path: &Path) -> &Path {
    let parent = new_path.parent().expect("fixture files sit in a directory");
    if is_tree(new_path) {
        parent.parent().expect("new/ sits in the fixture directory")
    } else {
        parent
    }
}

/// Returns the path of the new version of the fixture in `dir`.
fn new_path_in(dir: &Path) -> PathBuf {
    let tree = dir.join("new/main.tex");
    if tree.is_file() {
        tree
    } else {
        dir.join("new.tex")
    }
}

/// Compares a fixture. A fixture with `old/` and `new/` directories is
/// compared with its images too, each version from its own directory.
fn run(new_path: &Path, old: &str, new: &str, options: &Options) -> difftexr::Diff {
    if !is_tree(new_path) {
        return difftexr::diff(old, new, options);
    }
    let dir = fixture_dir(new_path);
    let files = |text: &str, side: &str| {
        difftexr::graphics::resolve_text(text, &Disk::new(dir.join(side)), None).resolutions
    };
    let graphics = Graphics {
        old: files(old, "old"),
        new: files(new, "new"),
        old_images_dir: Some("difftexr-graphics".to_owned()),
    };
    difftexr::diff_with_graphics(old, new, options, &graphics)
}

fn read_pair(new_path: &Path) -> (String, String) {
    let old_path = if is_tree(new_path) {
        fixture_dir(new_path).join("old/main.tex")
    } else {
        fixture_dir(new_path).join("old.tex")
    };
    let old = fs::read_to_string(&old_path).expect("every fixture has an old version");
    let new = fs::read_to_string(new_path).expect("glob only yields existing files");
    (old, new)
}

fn options(math_markup: MathMarkup) -> Options {
    Options {
        math_markup,
        ..Options::default()
    }
}

/// Returns the options for a fixture: `math_markup`, plus any flags in its
/// `options` file, written in the format that the check script passes to
/// difftexr.
fn fixture_options(new_path: &Path, math_markup: MathMarkup) -> Options {
    let mut options = options(math_markup);
    let file = fixture_dir(new_path).join("options");
    let text = fs::read_to_string(file).unwrap_or_default();
    let words: Vec<&str> = text.split_whitespace().collect();
    for pair in words.chunks(2) {
        match pair {
            ["--citation-markup", "keys"] => options.citation_markup = CitationMarkup::Keys,
            ["--citation-markup", "off"] => options.citation_markup = CitationMarkup::Off,
            ["--citation-markup", "whole"] => options.citation_markup = CitationMarkup::Whole,
            ["--graphics-markup", "both"] => options.graphics_markup = GraphicsMarkup::Both,
            ["--graphics-markup", "none"] => options.graphics_markup = GraphicsMarkup::None,
            ["--add-color", colour] => options.add_colour = Colour::parse(colour).unwrap(),
            ["--del-color", colour] => options.del_colour = Colour::parse(colour).unwrap(),
            _ => panic!("unknown fixture option {pair:?} in {new_path:?}"),
        }
    }
    options
}

#[test]
fn fixtures() {
    insta::glob!(FIXTURES, |new_path| {
        let (old, new) = read_pair(new_path);
        let result = run(
            new_path,
            &old,
            &new,
            &fixture_options(new_path, MathMarkup::Whole),
        );
        insta::assert_snapshot!(result.text);
    });
}

#[test]
fn fixtures_fine() {
    insta::glob!(FIXTURES, |new_path| {
        let (old, new) = read_pair(new_path);
        let result = run(
            new_path,
            &old,
            &new,
            &fixture_options(new_path, MathMarkup::Fine),
        );
        insta::assert_snapshot!(result.text);
    });
}

/// Every anchor must point at text that is the same in the output and in
/// the new version, because SyncTeX positions are traced back through them.
#[test]
fn anchors_point_at_identical_text() {
    for math_markup in [MathMarkup::Whole, MathMarkup::Fine] {
        insta::glob!(FIXTURES, |new_path| {
            let dir = fixture_dir(new_path);
            let (old, new) = read_pair(new_path);
            let result = run(
                new_path,
                &old,
                &new,
                &fixture_options(new_path, math_markup),
            );
            let mut previous_end = 0;
            for anchor in &result.anchors {
                assert!(anchor.output >= previous_end, "anchors overlap in {dir:?}");
                previous_end = anchor.output + anchor.len;
                assert_eq!(
                    result.text[anchor.output..previous_end],
                    new[anchor.source..anchor.source + anchor.len],
                    "anchor {anchor:?} in {dir:?} ({math_markup:?})"
                );
            }
        });
    }
}

/// The fixtures for fine math markup must really be marked term by term,
/// and not fall back to whole equations without anyone noticing.
#[test]
fn fine_fixtures_take_the_fine_path() {
    insta::glob!("fixtures/math-fine-*/new.tex", |new_path| {
        let dir = new_path.parent().unwrap();
        if dir.ends_with("math-fine-threshold") {
            return;
        }
        let (old, new) = read_pair(new_path);
        let whole = difftexr::diff(&old, &new, &options(MathMarkup::Whole)).text;
        let fine = difftexr::diff(&old, &new, &options(MathMarkup::Fine)).text;
        let shown_whole = |text: &str| text.matches("\\begin{displaymath}%DIFAUXCMD").count();
        assert!(
            shown_whole(&fine) < shown_whole(&whole).max(1),
            "{dir:?} shows equations whole in fine mode"
        );
        assert!(fine.contains("\\DIFaddFL{"), "{dir:?} has no fine markup");
    });
}

/// An equation that changed a lot is shown whole even in fine mode, and one
/// with a small change is not.
#[test]
fn equations_that_changed_a_lot_are_shown_whole() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/math-fine-threshold");
    let (old, new) = read_pair(&dir.join("new.tex"));
    let fine = difftexr::diff(&old, &new, &options(MathMarkup::Fine)).text;
    assert_eq!(
        fine.matches("\\begin{displaymath}%DIFAUXCMD").count(),
        1,
        "{fine}"
    );
    assert!(fine.contains("\\DIFdelFL{\\zeta}"), "{fine}");
}

/// A change of delimiters, such as `$$` to `\[`, could not be declined in
/// fine markup, so the equation is shown whole.
#[test]
fn changed_math_delimiters_show_the_equation_whole() {
    let old = "\\documentclass{article}\n\\begin{document}\n$$a+b+c+d$$\n\\end{document}\n";
    let new = "\\documentclass{article}\n\\begin{document}\n\\[a+b+c+e\\]\n\\end{document}\n";
    let fine = difftexr::diff(old, new, &options(MathMarkup::Fine)).text;
    assert!(fine.contains("%DIFDELCMD < $$"), "{fine}");
}

/// Fixtures with `--citation-markup keys` must really mark citations key by
/// key, and not fall back to whole citations without anyone noticing.
#[test]
fn key_citation_fixtures_take_the_key_path() {
    insta::glob!("fixtures/citations-keys-*/new.tex", |new_path| {
        let (old, new) = read_pair(new_path);
        let text = difftexr::diff(&old, &new, &fixture_options(new_path, MathMarkup::Whole)).text;
        assert!(text.contains("\\DIFcitekeys{"), "{new_path:?}");
    });
}

/// Decodes one body from `roundtrip-cases.txt` into the document that
/// `scripts/check-fixtures.sh` builds. That script expands the body with
/// `printf %b`, which interprets every backslash escape. The cases only use
/// `\n` and `\\` today, so this helper decodes just those two. Its decoding
/// must stay in step with `printf %b` if a case ever uses another escape.
fn decode_short_case(raw: &str) -> String {
    let mut body = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            body.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => body.push('\n'),
            Some('\\') => body.push('\\'),
            other => panic!("unsupported backslash escape {other:?} in {raw:?}"),
        }
    }
    format!(
        "\\documentclass{{article}}\n\\usepackage{{amsmath}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n"
    )
}

/// Renders the output text and every `(output, source, len)` anchor triple for
/// all directory fixtures and all short cases in `roundtrip-cases.txt`, across
/// both math modes and both styles.
fn render_baseline() -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut dirs: Vec<(String, PathBuf)> = fs::read_dir(&root)
        .expect("tests/fixtures directory exists")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            path.is_dir().then(|| {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                (name, new_path_in(&path))
            })
        })
        .collect();
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    let math_modes = [(MathMarkup::Whole, "whole"), (MathMarkup::Fine, "fine")];
    let styles = [(Style::Underline, "underline"), (Style::Cfont, "cfont")];
    let mut out = String::new();

    let mut append_record = |name: &str, old: &str, new: &str, base: Options| {
        for (math_markup, math_label) in math_modes {
            for (style, style_label) in styles {
                let options = Options {
                    style,
                    math_markup,
                    ..base.clone()
                };
                let result = difftexr::diff(old, new, &options);
                let _ = writeln!(
                    out,
                    "=== fixture={name} math={math_label} style={style_label} bytes={} anchors={} ===",
                    result.text.len(),
                    result.anchors.len()
                );
                out.push_str(&result.text);
                if !result.text.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str("--- anchors ---\n");
                for anchor in &result.anchors {
                    let _ = writeln!(
                        out,
                        "({}, {}, {})",
                        anchor.output, anchor.source, anchor.len
                    );
                }
                out.push_str("=== end ===\n");
            }
        }
    };

    for (name, new_path) in &dirs {
        let (old, new) = read_pair(new_path);
        let base = fixture_options(new_path, MathMarkup::Whole);
        append_record(name, &old, &new, base);
    }

    let cases_text =
        fs::read_to_string(root.join("roundtrip-cases.txt")).expect("roundtrip-cases.txt exists");
    let mut number = 0usize;
    for line in cases_text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        number += 1;
        let (old_raw, new_raw) = line
            .split_once('|')
            .expect("each short case separates old and new with |");
        let old = decode_short_case(old_raw);
        let new = decode_short_case(new_raw);
        append_record(&format!("case-{number}"), &old, &new, Options::default());
    }
    out
}

/// Compares the full fixture and anchor output with the file named in
/// `DIFFTEXR_BASELINE`, or writes that file when `DIFFTEXR_UPDATE_BASELINE=1`.
#[test]
#[ignore]
fn baseline_text_and_anchors() {
    let path = PathBuf::from(
        std::env::var("DIFFTEXR_BASELINE").expect("set DIFFTEXR_BASELINE to a file path"),
    );
    let actual = render_baseline();
    if std::env::var("DIFFTEXR_UPDATE_BASELINE").as_deref() == Ok("1") {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create baseline parent directory");
        }
        fs::write(&path, actual).expect("write baseline file");
        return;
    }
    let expected = fs::read_to_string(&path).expect("read baseline file");
    if actual != expected {
        let line = actual
            .lines()
            .zip(expected.lines())
            .enumerate()
            .find(|(_, (a, e))| a != e)
            .map(|(i, (a, e))| format!("line {}: actual {a:?} != expected {e:?}", i + 1))
            .unwrap_or_else(|| {
                format!(
                    "length differs: actual {} bytes vs expected {} bytes",
                    actual.len(),
                    expected.len()
                )
            });
        panic!("baseline mismatch at {line}");
    }
}
