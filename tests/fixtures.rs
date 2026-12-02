//! Snapshot tests: runs difftex on every pair in `tests/fixtures/*/` and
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
        let result = difftex::diff(&old, &new, &difftex::Options::default());
        insta::assert_snapshot!(result.text);
    });
}
