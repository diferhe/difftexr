//! Snapshot tests: runs difftexr on every pair in `tests/fixtures/*/` and
//! compares the output with the stored snapshot.
//!
//! After an intended change in the output, review and accept the new
//! snapshots with `cargo insta review`.

use std::fs;

#[test]
fn fixtures() {
    insta::glob!("fixtures/*/new.tex", |new_path| {
        let dir = new_path.parent().expect("fixture files sit in a directory");
        let old = fs::read_to_string(dir.join("old.tex")).expect("every fixture has old.tex");
        let new = fs::read_to_string(new_path).expect("glob only yields existing files");
        let result = difftexr::diff(&old, &new, &difftexr::Options::default());
        insta::assert_snapshot!(result.text);
    });
}

/// Every anchor must point at text that is the same in the output and in
/// the new version, because SyncTeX positions are traced back through them.
#[test]
fn anchors_point_at_identical_text() {
    insta::glob!("fixtures/*/new.tex", |new_path| {
        let dir = new_path.parent().expect("fixture files sit in a directory");
        let old = fs::read_to_string(dir.join("old.tex")).unwrap();
        let new = fs::read_to_string(new_path).unwrap();
        let result = difftexr::diff(&old, &new, &difftexr::Options::default());
        let mut previous_end = 0;
        for anchor in &result.anchors {
            assert!(anchor.output >= previous_end, "anchors overlap in {dir:?}");
            previous_end = anchor.output + anchor.len;
            assert_eq!(
                result.text[anchor.output..previous_end],
                new[anchor.source..anchor.source + anchor.len],
                "anchor {anchor:?} in {dir:?}"
            );
        }
    });
}
