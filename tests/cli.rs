//! Runs the difftex binary on small projects, including git repositories.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

/// A directory that is removed when the test ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("difftex-cli-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(&self.0)
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(status.status.success(), "git {args:?} failed: {status:?}");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn difftex(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_difftex"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "difftex failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).unwrap()
}

const MAIN: &str =
    "\\documentclass{article}\n\\begin{document}\n\\input{ch/intro}\n\\end{document}\n";

#[test]
fn flattens_both_versions() {
    let dir = TempDir::new();
    dir.write("old/main.tex", MAIN);
    dir.write("old/ch/intro.tex", "Old words.\n");
    dir.write("new/main.tex", MAIN);
    dir.write("new/ch/intro.tex", "New words.\n");

    let output = stdout(&difftex(
        &dir.0,
        &["--flatten", "old/main.tex", "new/main.tex"],
    ));
    assert!(output.contains("\\DIFdel{Old }"), "{output}");
    assert!(output.contains("\\DIFadd{New }"), "{output}");

    // Without --flatten, only the main files are compared.
    let output = stdout(&difftex(&dir.0, &["old/main.tex", "new/main.tex"]));
    let body = &output[output.find("\\begin{document}").unwrap()..];
    assert!(!body.contains("\\DIF"), "{output}");
}

#[test]
fn compares_a_git_revision_with_the_working_tree() {
    let dir = TempDir::new();
    dir.write("paper/main.tex", MAIN);
    dir.write("paper/ch/intro.tex", "First words.\n");
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);
    dir.write("paper/ch/intro.tex", "Second words.\n");

    let output = stdout(&difftex(
        &dir.0,
        &["--git", "HEAD", "--flatten", "paper/main.tex"],
    ));
    assert!(output.contains("\\DIFdel{First }"), "{output}");
    assert!(output.contains("\\DIFadd{Second }"), "{output}");

    // Two revisions, run from inside the subdirectory.
    dir.git(&["commit", "-qam", "two"]);
    dir.write("paper/ch/intro.tex", "Third words.\n");
    let output = stdout(&difftex(
        &dir.0.join("paper/ch"),
        &[
            "--git",
            "HEAD~1",
            "--to",
            "HEAD",
            "--flatten",
            "../main.tex",
        ],
    ));
    assert!(output.contains("\\DIFadd{Second }"), "{output}");
    assert!(!output.contains("Third"), "{output}");
}

#[test]
fn reports_bad_arguments() {
    let dir = TempDir::new();
    let output = difftex(&dir.0, &["only-one.tex"]);
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("--git"), "{message}");
}
