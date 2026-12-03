//! Snapshot tests: runs difftexr on every pair in `tests/fixtures/*/` and
//! compares the output with the stored snapshot. Each pair runs twice, with
//! whole and with fine math markup.
//!
//! After an intended change in the output, review and accept the new
//! snapshots with `cargo insta review`.

use std::fs;
use std::path::Path;

use difftexr::{CitationMarkup, MathMarkup, Options};

fn read_pair(new_path: &Path) -> (String, String) {
    let dir = new_path.parent().expect("fixture files sit in a directory");
    let old = fs::read_to_string(dir.join("old.tex")).expect("every fixture has old.tex");
    let new = fs::read_to_string(new_path).expect("glob only yields existing files");
    (old, new)
}

fn options(math_markup: MathMarkup) -> Options {
    Options {
        math_markup,
        ..Options::default()
    }
}

/// The options for a fixture: `math_markup`, plus what its `options` file
/// asks for, in the form the check script passes to difftexr.
fn fixture_options(new_path: &Path, math_markup: MathMarkup) -> Options {
    let mut options = options(math_markup);
    let file = new_path.with_file_name("options");
    let text = fs::read_to_string(file).unwrap_or_default();
    let words: Vec<&str> = text.split_whitespace().collect();
    for pair in words.chunks(2) {
        match pair {
            ["--citation-markup", "keys"] => options.citation_markup = CitationMarkup::Keys,
            ["--citation-markup", "off"] => options.citation_markup = CitationMarkup::Off,
            ["--citation-markup", "whole"] => options.citation_markup = CitationMarkup::Whole,
            _ => panic!("unknown fixture option {pair:?} in {new_path:?}"),
        }
    }
    options
}

#[test]
fn fixtures() {
    insta::glob!("fixtures/*/new.tex", |new_path| {
        let (old, new) = read_pair(new_path);
        let result = difftexr::diff(&old, &new, &fixture_options(new_path, MathMarkup::Whole));
        insta::assert_snapshot!(result.text);
    });
}

#[test]
fn fixtures_fine() {
    insta::glob!("fixtures/*/new.tex", |new_path| {
        let (old, new) = read_pair(new_path);
        let result = difftexr::diff(&old, &new, &fixture_options(new_path, MathMarkup::Fine));
        insta::assert_snapshot!(result.text);
    });
}

/// Every anchor must point at text that is the same in the output and in
/// the new version, because SyncTeX positions are traced back through them.
#[test]
fn anchors_point_at_identical_text() {
    for math_markup in [MathMarkup::Whole, MathMarkup::Fine] {
        insta::glob!("fixtures/*/new.tex", |new_path| {
            let dir = new_path.parent().unwrap();
            let (old, new) = read_pair(new_path);
            let result = difftexr::diff(&old, &new, &fixture_options(new_path, math_markup));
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
