//! Runs the difftexr binary on small projects, including git repositories.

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
        let path = std::env::temp_dir().join(format!("difftexr-cli-{}-{n}", std::process::id()));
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

fn difftexr(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "difftexr failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn canonical_tex_path(path: PathBuf) -> String {
    let path = fs::canonicalize(path).unwrap().display().to_string();
    #[cfg(windows)]
    let path = if let Some(share) = path.strip_prefix(r"\\?\UNC\") {
        format!("//{}", share.replace('\\', "/"))
    } else {
        path.strip_prefix(r"\\?\")
            .unwrap_or(&path)
            .replace('\\', "/")
    };
    path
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

    let output = stdout(&difftexr(
        &dir.0,
        &["--flatten", "old/main.tex", "new/main.tex"],
    ));
    assert!(output.contains("\\DIFdel{Old }"), "{output}");
    assert!(output.contains("\\DIFadd{New }"), "{output}");

    // Without --flatten, only the main files are compared.
    let output = stdout(&difftexr(&dir.0, &["old/main.tex", "new/main.tex"]));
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

    let output = stdout(&difftexr(
        &dir.0,
        &["--git", "HEAD", "--flatten", "paper/main.tex"],
    ));
    assert!(output.contains("\\DIFdel{First }"), "{output}");
    assert!(output.contains("\\DIFadd{Second }"), "{output}");

    // Two revisions, run from inside the subdirectory.
    dir.git(&["commit", "-qam", "two"]);
    dir.write("paper/ch/intro.tex", "Third words.\n");
    let output = stdout(&difftexr(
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
fn compares_a_crlf_checkout_and_rewrites_synctex() {
    let dir = TempDir::new();
    dir.write("paper/main.tex", MAIN);
    dir.write("paper/ch/intro.tex", "First line.\n\nLast line.\n");
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);
    dir.write("paper/main.tex", &MAIN.replace('\n', "\r\n"));
    dir.write(
        "paper/ch/intro.tex",
        "First line.\r\n\r\nAn added paragraph.\r\n\r\nLast line.\r\n",
    );

    stdout(&difftexr(
        &dir.0,
        &[
            "--git",
            "HEAD",
            "--flatten",
            "paper/main.tex",
            "-o",
            "paper/diff.tex",
        ],
    ));
    let output = fs::read_to_string(dir.0.join("paper/diff.tex")).unwrap();
    assert!(!output.contains('\r'), "{output}");
    let (_, body) = output.split_once("\\begin{document}").unwrap();
    assert!(!body.contains("\\DIFdel{"), "{body}");
    let line = output
        .lines()
        .position(|line| line.contains("\\DIFadd{An added paragraph."))
        .unwrap()
        + 1;
    let intro = canonical_tex_path(dir.0.join("paper/ch/intro.tex"));
    let map = fs::read_to_string(dir.0.join("paper/diff.difftexr-map")).unwrap();
    let file_record = format!("file 1 {intro}");
    assert!(map.lines().any(|line| line == file_record), "{map}");
    let mut rows: Vec<_> = map.lines().collect();
    rows.swap(2, 3);
    dir.write("paper/diff.difftexr-map", &rows.join("\n"));

    dir.write(
        "paper/diff.synctex",
        &format!("SyncTeX Version:1\r\nInput:1:./diff.tex\r\nOutput:pdf\r\nContent:\r\nx1,{line}:11,20\r\n"),
    );
    stdout(&difftexr(&dir.0, &["synctex", "paper/diff.synctex"]));
    let synctex = fs::read_to_string(dir.0.join("paper/diff.synctex")).unwrap();
    assert!(
        synctex.contains(&format!("Input:3:{intro}\r\n")),
        "{synctex}"
    );
    assert!(synctex.contains("x3,3:11,20\r\n"), "{synctex}");
}

#[test]
fn synctex_and_log_refuse_stale_maps_and_generated_documents() {
    use std::io::Write as _;
    use std::time::{Duration, SystemTime};

    let dir = TempDir::new();
    dir.write("old.tex", "Old text.\n");
    dir.write("new.tex", "New text.\n");
    stdout(&difftexr(&dir.0, &["old.tex", "new.tex", "-o", "diff.tex"]));
    let raw = "SyncTeX Version:1\nInput:1:./diff.tex\nOutput:pdf\nContent:\nx1,1:11,20\n";
    let log = "(./diff.tex\n! Undefined control sequence.\nl.1 \\bad\n)\n";
    dir.write("diff.synctex", raw);
    dir.write("diff.log", log);
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(raw.as_bytes()).unwrap();
    let compressed = encoder.finish().unwrap();
    fs::write(dir.0.join("diff.synctex.gz"), &compressed).unwrap();

    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    for (newer, filename, bytes, reason) in [
        (
            "diff.difftexr-map",
            "diff.synctex",
            raw.as_bytes(),
            "the line map diff.difftexr-map is newer than",
        ),
        (
            "diff.tex",
            "diff.synctex.gz",
            compressed.as_slice(),
            "diff.tex is newer than",
        ),
    ] {
        for name in ["diff.difftexr-map", "diff.tex", filename, "diff.log"] {
            let mtime = if name == newer {
                old + Duration::from_secs(10)
            } else {
                old
            };
            fs::OpenOptions::new()
                .write(true)
                .open(dir.0.join(name))
                .unwrap()
                .set_modified(mtime)
                .unwrap();
        }

        let synctex_result = difftexr(&dir.0, &["synctex", filename]);
        let log_result = difftexr(&dir.0, &["log", "diff.log"]);
        for result in [&synctex_result, &log_result] {
            assert_eq!(result.status.code(), Some(1), "{result:?}");
            let message = String::from_utf8_lossy(&result.stderr);
            assert!(message.contains(reason), "{message}");
            assert!(message.contains("again first"), "{message}");
        }
        assert_eq!(
            String::from_utf8_lossy(&synctex_result.stderr).replace(filename, "diff.log"),
            String::from_utf8_lossy(&log_result.stderr)
        );
        assert_eq!(fs::read(dir.0.join(filename)).unwrap(), bytes);
        assert_eq!(fs::read_to_string(dir.0.join("diff.log")).unwrap(), log);
    }
}

#[test]
fn synctex_rejects_invalid_line_map_indexes() {
    let dir = TempDir::new();
    let raw = "SyncTeX Version:1\nInput:1:./diff.tex\nOutput:pdf\n";
    dir.write("diff.synctex", raw);
    for (rows, expected) in [
        (
            "file 0 a.tex\nfile 0 b.tex\n0 1\n",
            "duplicate file index 0",
        ),
        ("file 0 a.tex\nfile 2 b.tex\n0 1\n", "missing file index 1"),
        ("file 2 a.tex\n", "file index 2 is out of range"),
        ("file 0 a.tex\n1 1\n", "out-of-range file index 1"),
        (
            "file 0 a.tex\n340282366920938463463374607431768211455 1\n",
            "out-of-range file index",
        ),
    ] {
        dir.write(
            "diff.difftexr-map",
            &format!("difftexr line map 1\noutput diff.tex\n{rows}"),
        );
        let result = difftexr(&dir.0, &["synctex", "diff.synctex"]);
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        let message = String::from_utf8_lossy(&result.stderr);
        assert!(message.contains(expected), "{message}");
        assert_eq!(fs::read_to_string(dir.0.join("diff.synctex")).unwrap(), raw);
    }
}

#[test]
fn log_rejects_an_out_of_range_line_map_index() {
    let dir = TempDir::new();
    let raw = "This is pdfTeX\n(./diff.tex\n./diff.tex:1: Undefined control sequence.\n)\n";
    dir.write("diff.log", raw);
    dir.write(
        "diff.difftexr-map",
        "difftexr line map 1\noutput diff.tex\nfile 0 a.tex\n1 1\n",
    );

    let result = difftexr(&dir.0, &["log", "diff.log"]);
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let message = String::from_utf8_lossy(&result.stderr);
    assert!(message.contains("out-of-range file index 1"), "{message}");
    assert_eq!(fs::read_to_string(dir.0.join("diff.log")).unwrap(), raw);
}

#[test]
fn synctex_reports_exhausted_input_tags_without_rewriting_the_file() {
    let dir = TempDir::new();
    dir.write("old.tex", "Old text.\n");
    dir.write("new.tex", "New text.\n");
    stdout(&difftexr(&dir.0, &["old.tex", "new.tex", "-o", "diff.tex"]));
    let raw = format!(
        "SyncTeX Version:1\nInput:{}:./diff.tex\nOutput:pdf\n",
        i32::MAX
    );
    dir.write("diff.synctex", &raw);

    let result = difftexr(&dir.0, &["synctex", "diff.synctex"]);
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let message = String::from_utf8_lossy(&result.stderr);
    assert!(
        message.contains("cannot allocate a SyncTeX input tag"),
        "{message}"
    );
    assert_eq!(fs::read_to_string(dir.0.join("diff.synctex")).unwrap(), raw);
}

#[test]
fn reports_bad_arguments() {
    let dir = TempDir::new();
    let output = difftexr(&dir.0, &["only-one.tex"]);
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("--git"), "{message}");
}

fn assert_input_conflict(output: &Output, destination: &str) {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_conflict_message(&String::from_utf8_lossy(&output.stderr), destination);
}

fn assert_conflict_message(message: &str, destination: &str) {
    let prefix = format!("difftexr: {destination} would be read as an input (difftexr looks for ");
    assert!(
        message.lines().any(|line| line.starts_with(&prefix)),
        "{message}"
    );
}

#[cfg(windows)]
#[test]
fn executable_with_mixed_case_and_exe_suffix_dispatches_to_texpresso() {
    let dir = TempDir::new();
    let alias = dir.0.join("DIFFTEXR-Texpresso.EXE");
    fs::copy(env!("CARGO_BIN_EXE_difftexr"), &alias).unwrap();
    let output = Command::new(alias)
        .current_dir(&dir.0)
        .env("DIFFTEXR_TEXPRESSO", dir.0.join("missing-texpresso.exe"))
        .arg("-capabilities")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("cannot start") && message.contains("missing-texpresso.exe"),
        "{message}"
    );
}

#[test]
fn output_cannot_replace_either_main_file() {
    let dir = TempDir::new();
    dir.write("old.tex", "Old words.\n");
    dir.write("ch/new.tex", "New words.\n");
    for path in ["ch/../old.tex", "ch/./new.tex"] {
        let output = difftexr(&dir.0, &["old.tex", "ch/new.tex", "-o", path]);
        assert_input_conflict(&output, &format!("output {path}"));
    }
    assert_eq!(
        fs::read_to_string(dir.0.join("old.tex")).unwrap(),
        "Old words.\n"
    );
    assert_eq!(
        fs::read_to_string(dir.0.join("ch/new.tex")).unwrap(),
        "New words.\n"
    );
}

#[test]
fn graphics_output_refuses_a_missing_directory_before_writing_anything() {
    let dir = TempDir::new();
    let document = "\\documentclass{article}\n\\begin{document}\n\\includegraphics{fig.png}\n\\end{document}\n";
    dir.write("old.tex", document);
    dir.write("fig.png", "Old image");
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "initial"]);
    dir.write("fig.png", "New image");

    for path in ["missing/diff.tex", "missing/../old.tex"] {
        let output = difftexr(
            &dir.0,
            &[
                "--git",
                "HEAD",
                "old.tex",
                "--graphics-markup",
                "both",
                "-o",
                path,
            ],
        );
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let message = String::from_utf8_lossy(&output.stderr);
        // Windows can resolve the parent component before looking up the directory.
        if cfg!(windows)
            && path == "missing/../old.tex"
            && !message.starts_with("difftexr: output directory ")
        {
            assert_input_conflict(&output, "output missing/../old.tex");
        } else {
            assert!(
                message.starts_with("difftexr: output directory "),
                "{message}"
            );
            assert!(
                message.contains("must be an existing directory"),
                "{message}"
            );
        }
        assert!(!dir.0.join("missing").exists());
        assert!(!dir.0.join("difftexr-graphics").exists());
        assert!(!dir.0.join("old.difftexr-map").exists());
        assert_eq!(fs::read_to_string(dir.0.join("old.tex")).unwrap(), document);
    }
}

#[test]
fn output_and_map_cannot_replace_flattened_inputs() {
    let dir = TempDir::new();
    dir.write("old/main.tex", MAIN);
    dir.write("old/ch/intro.tex", "Old chapter.\n");
    dir.write(
        "new/main.tex",
        "\\includegraphics{figure.png}\n\\input{report.difftexr-map}\n",
    );
    dir.write("new/figure.png", "Image bytes");
    dir.write("new/report.difftexr-map", "New chapter.\n");

    for path in ["old/ch/intro.tex", "new/figure.png", "new/report.tex"] {
        let output = difftexr(
            &dir.0,
            &["--flatten", "old/main.tex", "new/main.tex", "-o", path],
        );
        let destination = if path == "new/report.tex" {
            let map = Path::new("new").join("report.difftexr-map");
            format!("line map {} (derived from -o {path})", map.display())
        } else {
            format!("output {path}")
        };
        assert_input_conflict(&output, &destination);
    }
    for (path, text) in [
        ("old/ch/intro.tex", "Old chapter.\n"),
        ("new/figure.png", "Image bytes"),
        ("new/report.difftexr-map", "New chapter.\n"),
    ] {
        assert_eq!(fs::read_to_string(dir.0.join(path)).unwrap(), text);
    }
    assert!(!dir.0.join("new/report.tex").exists());
}

#[test]
fn output_cannot_replace_skipped_includes() {
    let dir = TempDir::new();
    dir.write("old.tex", "Old text.\n");
    dir.write(
        "new/main.tex",
        "\\includeonly{first}\n\\include{second}\n\\import{parts/}{third}\n",
    );
    dir.write("new/second.tex", "Excluded chapter.\n");
    dir.write("new/parts/third.tex", "Imported chapter.\n");
    for flatten in [false, true] {
        for (path, text) in [
            ("new/second.tex", "Excluded chapter.\n"),
            ("new/parts/third.tex", "Imported chapter.\n"),
        ] {
            let mut args = vec!["old.tex", "new/main.tex", "-o", path];
            if flatten {
                args.insert(0, "--flatten");
            }
            assert_input_conflict(&difftexr(&dir.0, &args), &format!("output {path}"));
            assert_eq!(fs::read_to_string(dir.0.join(path)).unwrap(), text);
        }
    }
}

#[test]
fn output_cannot_replace_includes_nested_in_skipped_files() {
    let dir = TempDir::new();
    dir.write("old.tex", "Old text.\n");
    for (flatten, main, chapter, included) in [
        (false, "\\include{ch1}", "ch1.tex", "sec1.tex"),
        (
            true,
            "\\includeonly{ch1}\n\\include{ch2}",
            "ch2.tex",
            "sec2.tex",
        ),
        (false, "\\subfile{sub/s}", "sub/s.tex", "sub/t.tex"),
        (
            true,
            "\\import{parts/}{sub/p}",
            "parts/sub/p.tex",
            "parts/t.tex",
        ),
    ] {
        dir.write("main.tex", main);
        let name = Path::new(included).file_stem().unwrap().to_str().unwrap();
        dir.write(chapter, &format!("\\input{{{name}}}\n"));
        dir.write(included, "Nested text.\n");
        let mut args = vec!["old.tex", "main.tex", "-o", included];
        if flatten {
            args.insert(0, "--flatten");
        }
        assert_input_conflict(&difftexr(&dir.0, &args), &format!("output {included}"));
        assert_eq!(
            fs::read_to_string(dir.0.join(included)).unwrap(),
            "Nested text.\n"
        );
    }
}

#[test]
fn output_protects_subimports_relative_to_the_file_that_names_them() {
    let dir = TempDir::new();
    dir.write("old.tex", "Old text.\n");
    dir.write("main.tex", "\\input{ch/x}\n");
    dir.write("ch/parts/p.tex", "Imported text.\n");
    for command in ["subimport", "subinputfrom", "subincludefrom"] {
        dir.write("ch/x.tex", &format!("\\{command}{{parts/}}{{p}}\n"));
        let output = difftexr(
            &dir.0,
            &["--flatten", "old.tex", "main.tex", "-o", "ch/parts/p.tex"],
        );
        assert_input_conflict(&output, "output ch/parts/p.tex");
        assert_eq!(
            fs::read_to_string(dir.0.join("ch/parts/p.tex")).unwrap(),
            "Imported text.\n"
        );
    }
}

#[test]
fn reads_skipped_includes_from_the_git_revision() {
    let dir = TempDir::new();
    dir.write("paper/main.tex", "\\include{chapter}\n");
    dir.write("paper/chapter.tex", "\\input{section}\n");
    dir.write("paper/section.tex", "Committed section.\n");
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "initial"]);
    dir.write("paper/main.tex", "New text.\n");
    dir.write("paper/chapter.tex", "Uncommitted chapter.\n");
    dir.write("paper/section.tex", "Uncommitted section.\n");

    let output = difftexr(
        &dir.0.join("paper"),
        &["--git", "HEAD", "main.tex", "-o", "section.tex"],
    );
    assert_input_conflict(&output, "output section.tex");
    assert_eq!(
        fs::read_to_string(dir.0.join("paper/section.tex")).unwrap(),
        "Uncommitted section.\n"
    );
}

#[test]
fn git_to_protects_working_tree_main_files_and_old_includes() {
    let dir = TempDir::new();
    dir.write("paper/main.tex", "\\input{ch/old}\n\\input{ch/missing}\n");
    dir.write("paper/ch/old.tex", "Old chapter.\n");
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "initial"]);
    dir.write("paper/main.tex", "New text.\n");
    dir.git(&["commit", "-qam", "second"]);
    dir.write("paper/main.tex", "Uncommitted text.\n");
    dir.write("paper/ch/old.tex", "Uncommitted chapter.\n");

    let paper = dir.0.join("paper");
    for path in ["main.tex", "ch/old.tex", "ch/missing.tex"] {
        let output = difftexr(
            &paper,
            &[
                "--git",
                "HEAD~1",
                "--to",
                "HEAD",
                "--flatten",
                "main.tex",
                "-o",
                path,
            ],
        );
        assert_input_conflict(&output, &format!("output {path}"));
    }
    assert_eq!(
        fs::read_to_string(paper.join("main.tex")).unwrap(),
        "Uncommitted text.\n"
    );
    assert_eq!(
        fs::read_to_string(paper.join("ch/old.tex")).unwrap(),
        "Uncommitted chapter.\n"
    );
    assert!(!paper.join("ch/missing.tex").exists());
}

#[cfg(unix)]
#[test]
fn git_comparison_protects_the_working_tree_input_through_a_symlink() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new();
    dir.write("main.tex", "Old text.\n");
    dir.git(&["init", "-q"]);
    dir.git(&["add", "main.tex"]);
    dir.git(&["commit", "-qm", "initial"]);
    dir.write("main.tex", "New text.\n");
    symlink("main.tex", dir.0.join("symlink.tex")).unwrap();

    let output = difftexr(&dir.0, &["--git", "HEAD", "main.tex", "-o", "symlink.tex"]);
    assert_input_conflict(&output, "output symlink.tex");
    assert_eq!(
        fs::read_link(dir.0.join("symlink.tex")).unwrap(),
        Path::new("main.tex")
    );
    assert_eq!(
        fs::read_to_string(dir.0.join("main.tex")).unwrap(),
        "New text.\n"
    );
}

#[test]
fn writing_over_a_hard_link_preserves_the_input() {
    let dir = TempDir::new();
    dir.write("old.tex", "Old text.\n");
    dir.write("main.tex", "New text.\n");
    fs::hard_link(dir.0.join("main.tex"), dir.0.join("diff.tex")).unwrap();

    stdout(&difftexr(
        &dir.0,
        &["old.tex", "main.tex", "-o", "diff.tex"],
    ));
    assert_eq!(
        fs::read_to_string(dir.0.join("main.tex")).unwrap(),
        "New text.\n"
    );
    assert!(
        fs::read_to_string(dir.0.join("diff.tex"))
            .unwrap()
            .contains("\\DIFadd{New")
    );
}

/// Waits up to ten seconds for `check` to return true.
fn wait_for(mut check: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

#[test]
fn watch_updates_the_output_when_an_included_file_changes() {
    let dir = TempDir::new();
    dir.write("old/main.tex", MAIN);
    dir.write("old/ch/intro.tex", "Old words.\n");
    dir.write("new/main.tex", MAIN);
    dir.write("new/ch/intro.tex", "New words.\n");
    let output = dir.0.join("diff.tex");

    let mut child = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args([
            "--watch",
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "diff.tex",
        ])
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let read = || fs::read_to_string(&output).unwrap_or_default();
    let first = wait_for(|| read().contains("\\DIFadd{New }"));

    dir.write("new/ch/intro.tex", "Newer words.\n");
    let second = wait_for(|| read().contains("\\DIFadd{Newer }"));
    child.kill().unwrap();
    child.wait().unwrap();

    assert!(first, "the first result was not written");
    assert!(second, "the result was not updated: {}", read());
}

#[test]
fn watch_updates_the_output_when_a_missing_include_appears() {
    let dir = TempDir::new();
    dir.write("old/main.tex", MAIN);
    dir.write("old/ch/intro.tex", "Old chapter.\n");
    dir.write("new/main.tex", MAIN);
    let output = dir.0.join("diff.tex");
    let mut child = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args([
            "--watch",
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "diff.tex",
        ])
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();

    if !wait_for(|| output.exists()) {
        let _ = child.kill();
        child.wait().unwrap();
        panic!("watch did not write the initial output");
    }
    dir.write("new/ch/intro.tex", "Recovered chapter.\n");
    let updated =
        wait_for(|| fs::read_to_string(&output).is_ok_and(|text| text.contains("Recovered")));
    child.kill().unwrap();
    child.wait().unwrap();

    assert!(updated, "watch did not read the new include");
}

#[test]
fn watch_refuses_an_output_that_would_create_a_missing_main_file() {
    let dir = TempDir::new();
    dir.write("ch/old.tex", "Old text.\n");
    let mut child = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args(["--watch", "ch/old.tex", "new.tex", "-o", "ch/../new.tex"])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let stopped = wait_for(|| child.try_wait().unwrap().is_some());
    if !stopped {
        child.kill().unwrap();
    }
    let status = child.wait_with_output().unwrap();

    assert!(stopped, "watch kept running with a conflicting output path");
    assert_input_conflict(&status, "output ch/../new.tex");
    assert!(!dir.0.join("new.tex").exists());
}

#[test]
fn watch_skips_a_conflicting_write_and_recovers() {
    let dir = TempDir::new();
    dir.write("old/main.tex", MAIN);
    dir.write("old/ch/intro.tex", "Old chapter.\n");
    dir.write("new/main.tex", MAIN);
    dir.write("new/ch/intro.tex", "New chapter.\n");
    let output = dir.0.join("diff.tex");
    let map_file = dir.0.join("diff.difftexr-map");
    let stderr = dir.0.join("stderr.txt");
    let mut child = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args([
            "--watch",
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "diff.tex",
        ])
        .stderr(fs::File::create(&stderr).unwrap())
        .spawn()
        .unwrap();

    if !wait_for(|| map_file.exists()) {
        let _ = child.kill();
        child.wait().unwrap();
        panic!("watch did not write the initial output and map");
    }
    let initial_output = fs::read(&output).unwrap();
    let initial_map = fs::read(&map_file).unwrap();
    let replace = |path: &str, text: &str| {
        dir.write("new/main.tmp", text);
        fs::rename(dir.0.join("new/main.tmp"), dir.0.join(path)).unwrap();
    };
    dir.write("new/extra/chapter.tex", "\\input{../diff.difftexr-map}\n");
    replace("new/main.tex", &MAIN.replace("ch/intro", "extra/chapter"));
    let messages = || fs::read_to_string(&stderr).unwrap_or_default();
    let reported = wait_for(|| {
        messages().contains(" would be read as an input") || child.try_wait().unwrap().is_some()
    });
    let conflict_message = messages();
    let untouched =
        fs::read(&output).unwrap() == initial_output && fs::read(&map_file).unwrap() == initial_map;

    replace(
        "new/extra/chapter.tex",
        "\\input{../diff.difftexr-map}\n\\input{missing.tex}\n",
    );
    let retried = wait_for(|| {
        messages().contains("cannot read missing.tex") || child.try_wait().unwrap().is_some()
    });
    replace("new/extra/chapter.tex", "Recovered text.\n");
    let has_recovered_text =
        || fs::read_to_string(&output).is_ok_and(|text| text.contains("Recovered"));
    wait_for(|| has_recovered_text() || child.try_wait().unwrap().is_some());
    let recovered = has_recovered_text();
    let _ = child.kill();
    child.wait().unwrap();

    assert!(
        reported,
        "watch did not report the conflict: {conflict_message}"
    );
    assert_conflict_message(
        &conflict_message,
        "line map diff.difftexr-map (derived from -o diff.tex)",
    );
    assert!(retried && messages().contains("cannot read missing.tex"));
    assert_eq!(messages().matches(" would be read as an input").count(), 1);
    assert!(
        untouched,
        "watch changed the output or map despite the conflict"
    );
    assert!(
        recovered,
        "watch did not write a new result after the conflict was removed"
    );
}

#[test]
fn watch_recovers_when_a_missing_source_directory_appears() {
    let dir = TempDir::new();
    dir.write(
        "old/main.tex",
        "\\documentclass{article}\n\\begin{document}\nOld.\n\\end{document}\n",
    );
    let output = dir.0.join("diff.tex");

    let mut child = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args(["--watch", "old/main.tex", "new/main.tex", "-o", "diff.tex"])
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();

    // Give --watch a moment to start while `new/` does not exist yet.
    std::thread::sleep(std::time::Duration::from_millis(250));
    dir.write(
        "new/main.tex",
        "\\documentclass{article}\n\\begin{document}\nFirst.\n\\end{document}\n",
    );
    let read = || fs::read_to_string(&output).unwrap_or_default();
    let first = wait_for(|| read().contains("\\DIFadd{First"));

    dir.write(
        "new/main.tex",
        "\\documentclass{article}\n\\begin{document}\nSecond.\n\\end{document}\n",
    );
    let second = wait_for(|| read().contains("\\DIFadd{Second"));
    child.kill().unwrap();
    child.wait().unwrap();

    assert!(first, "watch did not recover when new/ appeared");
    assert!(
        second,
        "watch did not register new/ after recovery: {}",
        read()
    );
}

#[test]
fn watch_reports_a_write_failure_and_recovers_on_a_source_change() {
    let dir = TempDir::new();
    dir.write("old.tex", "Old words.\n");
    dir.write("new.tex", "First words.\n");
    let output = dir.0.join("diff.tex");
    fs::create_dir(&output).unwrap();
    let log = dir.0.join("watch.stderr");
    let mut child = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args(["--watch", "old.tex", "new.tex", "-o", "diff.tex"])
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let read_log = || fs::read_to_string(&log).unwrap_or_default();
    let reported = wait_for(|| read_log().contains("cannot write diff.tex"));

    fs::remove_dir(&output).unwrap();
    dir.write("new.tex", "Second words.\n");
    let recovered = wait_for(|| {
        fs::read_to_string(&output).is_ok_and(|text| text.contains("\\DIFadd{Second "))
    });
    let _ = child.kill();
    child.wait().unwrap();

    assert!(reported, "watch did not report the error: {}", read_log());
    assert!(recovered, "watch did not recover: {}", read_log());
}

#[test]
fn watch_needs_an_output_file() {
    let dir = TempDir::new();
    let output = difftexr(&dir.0, &["--watch", "a.tex", "b.tex"]);
    assert!(!output.status.success());
}

#[test]
fn reads_git_revisions_of_a_directory_that_is_gone() {
    let dir = TempDir::new();
    dir.write("paper/main.tex", MAIN);
    dir.write("paper/ch/intro.tex", "Gone words.\n");
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "first commit"]);
    dir.write("paper/ch/intro.tex", "Later words.\n");
    dir.git(&["commit", "-qam", "second commit"]);
    fs::remove_dir_all(dir.0.join("paper")).unwrap();

    // `:/first` names the newest commit whose message contains "first".
    let output = stdout(&difftexr(
        &dir.0,
        &[
            "--git",
            ":/first",
            "--to",
            "HEAD",
            "--flatten",
            "paper/main.tex",
        ],
    ));
    assert!(output.contains("\\DIFdel{Gone }"), "{output}");
    assert!(output.contains("\\DIFadd{Later }"), "{output}");
}

#[test]
fn explains_that_submodules_cannot_be_read_from_git() {
    let inner = TempDir::new();
    inner.write("chapter.tex", "Inside.\n");
    inner.git(&["init", "-q"]);
    inner.git(&["add", "-A"]);
    inner.git(&["commit", "-qm", "inner"]);

    let dir = TempDir::new();
    dir.write(
        "main.tex",
        "\\documentclass{article}\n\\begin{document}\n\\input{vendor/chapter}\n\\end{document}\n",
    );
    dir.git(&["init", "-q"]);
    dir.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        inner.0.to_str().unwrap(),
        "vendor",
    ]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "outer"]);

    let output = difftexr(&dir.0, &["--git", "HEAD", "--flatten", "main.tex"]);
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("submodule"), "{message}");
}

// The line map names the output by its canonical path. The first run, before
// the output exists, must name it as later runs do, or every run would write
// the output again.
#[cfg(unix)]
#[test]
fn a_second_run_through_a_linked_directory_leaves_the_output_alone() {
    let dir = TempDir::new();
    dir.write("real/old.tex", "Old words.\n");
    dir.write("real/new.tex", "New words.\n");
    std::os::unix::fs::symlink("real", dir.0.join("link")).unwrap();
    let run = || {
        stdout(&difftexr(
            &dir.0,
            &["link/old.tex", "link/new.tex", "-o", "link/diff.tex"],
        ))
    };
    run();
    let older = std::time::SystemTime::now() - std::time::Duration::from_secs(10);
    for name in ["real/diff.tex", "real/diff.difftexr-map"] {
        fs::OpenOptions::new()
            .write(true)
            .open(dir.0.join(name))
            .unwrap()
            .set_modified(older)
            .unwrap();
    }
    run();
    for name in ["real/diff.tex", "real/diff.difftexr-map"] {
        let modified = fs::metadata(dir.0.join(name)).unwrap().modified().unwrap();
        assert_eq!(modified, older, "{name} was written again");
    }
}

#[cfg(unix)]
#[test]
fn output_refuses_existing_and_dangling_symbolic_links() {
    let dir = TempDir::new();
    dir.write("old.tex", "Old text.\n");
    dir.write("new.tex", "New text.\n");
    dir.write("other/target.tex", "Target text.\n");
    let args = ["old.tex", "new.tex", "-o", "diff.tex"];
    let output = dir.0.join("diff.tex");
    let existing = Path::new("other/target.tex");
    let missing = Path::new("other/missing.tex");
    let assert_refused = |result: Output| {
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        let message = String::from_utf8_lossy(&result.stderr);
        assert!(
            message.contains("output diff.tex is a symbolic link"),
            "{message}"
        );
        assert!(!dir.0.join("diff.difftexr-map").exists());
    };

    std::os::unix::fs::symlink(existing, &output).unwrap();
    assert_refused(difftexr(&dir.0, &args));
    assert_eq!(fs::read_link(&output).unwrap(), existing);
    assert_eq!(
        fs::read_to_string(dir.0.join(existing)).unwrap(),
        "Target text.\n"
    );

    fs::remove_file(&output).unwrap();
    std::os::unix::fs::symlink(missing, &output).unwrap();
    assert_refused(difftexr(&dir.0, &args));
    let mut child = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .arg("--watch")
        .args(args)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stopped = wait_for(|| child.try_wait().unwrap().is_some());
    if !stopped {
        child.kill().unwrap();
    }
    let result = child.wait_with_output().unwrap();
    assert!(stopped, "watch kept running with a symbolic link as output");
    assert_refused(result);
    assert_eq!(fs::read_link(&output).unwrap(), missing);
    assert!(!dir.0.join(missing).exists());
}

#[test]
fn writes_a_line_map_next_to_the_output() {
    let dir = TempDir::new();
    dir.write("old/main.tex", MAIN);
    dir.write("old/ch/intro.tex", "Old words.\n");
    dir.write("new/main.tex", MAIN);
    dir.write("new/ch/intro.tex", "Same start.\n\nAn added paragraph.\n");
    stdout(&difftexr(
        &dir.0,
        &[
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "diff.tex",
        ],
    ));

    let output = fs::read_to_string(dir.0.join("diff.tex")).unwrap();
    let map = difftexr::synctex::LineMap::parse(
        &fs::read_to_string(dir.0.join("diff.difftexr-map")).unwrap(),
    )
    .unwrap();
    assert_eq!(map.lines.len(), output.lines().count());
    let line_of = |needle: &str| {
        let index = output.lines().position(|l| l.contains(needle)).unwrap();
        let (file, line) = map.lines[index];
        (map.files[file].file_name().unwrap().to_owned(), line)
    };
    assert_eq!(line_of("added paragraph"), ("intro.tex".into(), 3));
    assert_eq!(line_of("\\end{document}"), ("main.tex".into(), 4));
}

#[test]
fn deleted_text_maps_to_where_it_was_removed() {
    let dir = TempDir::new();
    let main =
        "\\documentclass{article}\n\\begin{document}\nBefore.\n\n\\input{b}\n\\end{document}\n";
    dir.write("old/main.tex", main);
    dir.write("old/b.tex", "Completely old paragraph.\n");
    dir.write("new/main.tex", main);
    dir.write("new/b.tex", "Entirely different words.\n");
    stdout(&difftexr(
        &dir.0,
        &[
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "paper.v2.tex",
        ],
    ));

    // Dots in the name are kept, and only `.tex` is replaced.
    let map_file = dir.0.join("paper.v2.difftexr-map");
    let map = difftexr::synctex::LineMap::parse(&fs::read_to_string(&map_file).unwrap()).unwrap();
    let output = fs::read_to_string(dir.0.join("paper.v2.tex")).unwrap();
    let index = output
        .lines()
        .position(|l| l.contains("\\DIFdel{Completely"))
        .unwrap();
    let (file, line) = map.lines[index];
    assert_eq!(map.files[file].file_name().unwrap(), "b.tex");
    assert_eq!(line, 1);

    // A run without a map removes the old one.
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);
    stdout(&difftexr(
        &dir.0,
        &[
            "--git",
            "HEAD",
            "--to",
            "HEAD",
            "new/main.tex",
            "-o",
            "paper.v2.tex",
        ],
    ));
    assert!(!map_file.exists());
}

#[test]
fn map_cleanup_and_replacement_recognize_other_versions() {
    let dir = TempDir::new();
    dir.write("main.tex", "A paragraph.\n");
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);

    let name = "diff.difftexr-map";
    let map_path = dir.0.join(name);
    let future_map = "difftexr line map 10\n";
    dir.write(name, future_map);
    stdout(&difftexr(
        &dir.0,
        &["--git", "HEAD", "main.tex", "-o", "diff.tex"],
    ));
    assert!(difftexr::synctex::LineMap::parse(&fs::read_to_string(&map_path).unwrap()).is_ok());

    dir.write(name, future_map);
    stdout(&difftexr(
        &dir.0,
        &[
            "--git", "HEAD", "--to", "HEAD", "main.tex", "-o", "diff.tex",
        ],
    ));
    assert!(!map_path.exists());
}

#[test]
fn map_cleanup_and_replacement_protect_unrelated_paths() {
    let dir = TempDir::new();
    dir.write("main.tex", "Version one.\n");
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);
    dir.write("main.tex", "Version two.\n");
    dir.git(&["commit", "-qam", "two"]);

    let map_path = dir.0.join("diff.difftexr-map");
    let output_path = dir.0.join("diff.tex");
    for (name, reason) in [
        ("diff.difftexr-map", "header could not be verified"),
        ("diff.difftexr-map/keep", "it is not a regular file"),
    ] {
        let unrelated = b"difftexr line map 10x\n\xffOther data\n";
        dir.write(name, "");
        fs::write(dir.0.join(name), unrelated).unwrap();
        let result = difftexr(
            &dir.0,
            &[
                "--git", "HEAD~1", "--to", "HEAD", "main.tex", "-o", "diff.tex",
            ],
        );
        stdout(&result);
        let message = String::from_utf8_lossy(&result.stderr);
        assert!(
            message.contains("warning: leaving diff.difftexr-map in place"),
            "{message}"
        );
        assert!(message.contains(reason), "{message}");

        let output = fs::read_to_string(&output_path).unwrap();
        assert!(output.contains("\\DIFadd{two"), "{output}");
        let result = difftexr(&dir.0, &["--git", "HEAD", "main.tex", "-o", "diff.tex"]);
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        let message = String::from_utf8_lossy(&result.stderr);
        assert!(
            message.contains("cannot replace diff.difftexr-map"),
            "{message}"
        );
        assert!(message.contains(reason), "{message}");
        assert!(message.contains("Remove or rename it"), "{message}");
        assert_eq!(fs::read_to_string(&output_path).unwrap(), output);
        assert_eq!(fs::read(dir.0.join(name)).unwrap(), unrelated);
        fs::remove_file(dir.0.join(name)).unwrap();
    }
    assert!(map_path.is_dir());
}

#[cfg(unix)]
#[test]
fn map_cleanup_warns_and_writes_tex_when_the_map_is_unreadable() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new();
    dir.write("main.tex", "A paragraph.\n");
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);
    let name = "diff.difftexr-map";
    let contents = "difftexr line map 1\n";
    dir.write(name, contents);
    let map = dir.0.join(name);
    fs::set_permissions(&map, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&map).is_ok() {
        // A privileged test runner can still read this file.
        return;
    }

    let result = difftexr(
        &dir.0,
        &[
            "--git", "HEAD", "--to", "HEAD", "main.tex", "-o", "diff.tex",
        ],
    );
    stdout(&result);
    let message = String::from_utf8_lossy(&result.stderr);
    assert!(
        message.contains("warning: leaving diff.difftexr-map in place"),
        "{message}"
    );
    assert!(message.contains("header could not be read"), "{message}");
    assert!(
        fs::read_to_string(dir.0.join("diff.tex"))
            .unwrap()
            .contains("A paragraph.")
    );
    fs::set_permissions(&map, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read_to_string(&map).unwrap(), contents);
}

#[cfg(unix)]
#[test]
fn map_cleanup_and_replacement_unlink_symbolic_links() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new();
    dir.write("main.tex", "A paragraph.\n");
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);
    let map_path = dir.0.join("diff.difftexr-map");
    let saved_map = dir.0.join("saved.difftexr-map");
    let write_map = ["--git", "HEAD", "main.tex", "-o", "diff.tex"];
    stdout(&difftexr(&dir.0, &write_map));
    fs::rename(&map_path, &saved_map).unwrap();
    let map = fs::read(&saved_map).unwrap();
    symlink(&saved_map, &map_path).unwrap();
    stdout(&difftexr(
        &dir.0,
        &[
            "--git", "HEAD", "--to", "HEAD", "main.tex", "-o", "diff.tex",
        ],
    ));
    assert_eq!(
        fs::symlink_metadata(&map_path).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(fs::read(&saved_map).unwrap(), map);

    symlink(&saved_map, &map_path).unwrap();
    stdout(&difftexr(&dir.0, &write_map));
    assert!(fs::symlink_metadata(&map_path).unwrap().is_file());
    assert_eq!(fs::read(&map_path).unwrap(), map);
    assert_eq!(fs::read(&saved_map).unwrap(), map);
}

#[test]
fn watch_reports_a_blocked_map_once_and_recovers() {
    let dir = TempDir::new();
    dir.write("old/main.tex", MAIN);
    dir.write("old/ch/intro.tex", "Old chapter.\n");
    dir.write("new/main.tex", MAIN);
    dir.write("new/ch/intro.tex", "New chapter.\n");
    dir.write("diff.difftexr-map", "Unrelated data.\n");
    let stderr = dir.0.join("stderr.txt");
    let mut child = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args([
            "--watch",
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "diff.tex",
        ])
        .stderr(fs::File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let messages = || fs::read_to_string(&stderr).unwrap_or_default();
    let blocked = "cannot replace diff.difftexr-map";
    let reported = wait_for(|| messages().contains(blocked));
    let replace_main = |text| {
        dir.write("new/main.tmp", text);
        fs::rename(dir.0.join("new/main.tmp"), dir.0.join("new/main.tex")).unwrap();
    };
    replace_main("Revised chapter.\n");
    let compared = wait_for(|| messages().contains("new/main.tex has no \\begin{document}"));
    // Watch finishes the blocked write attempt before it reports the next comparison error.
    replace_main("\\input{missing.tex}\n");
    let finished = wait_for(|| messages().contains("cannot read missing.tex"));
    let map = dir.0.join("diff.difftexr-map");
    let protected = fs::read_to_string(&map).unwrap() == "Unrelated data.\n";
    fs::remove_file(&map).unwrap();
    replace_main(&MAIN.replace("\\input{ch/intro}", "Recovered chapter."));
    let recovered = wait_for(|| {
        fs::read_to_string(dir.0.join("diff.tex")).is_ok_and(|text| text.contains("Recovered"))
            && map.is_file()
    });
    let _ = child.kill();
    child.wait().unwrap();

    assert!(
        reported && compared && finished && recovered,
        "{}",
        messages()
    );
    assert!(protected);
    assert_eq!(messages().matches(blocked).count(), 1, "{}", messages());
}

#[cfg(unix)]
/// A stand-in for texpresso: it logs every message it gets and answers a
/// forward search with a click and an error message at the same line of the
/// marked-up text.
#[cfg(unix)]
const FAKE_TEXPRESSO: &str = r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$FAKE_LOG"
  case "$line" in
    "(synctex-forward "*)
      printf '%s\n' "$line" | sed 's/^(synctex-forward \(.*\) \([0-9]*\))$/(synctex \1 \2 1)/'
      printf '%s\n' "$line" | sed 's/^(synctex-forward .* \([0-9]*\))$/(append out ".\/main.tex:\1: Undefined control sequence.\\nl.\1 \\\\bad\\n")/' ;;
  esac
done
"#;

#[cfg(unix)]
#[test]
fn texpresso_proxy_marks_up_files_and_translates_synctex() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new();
    let main = "\\documentclass{article}\n\\begin{document}\nFirst.\n\\end{document}\n";
    dir.write("main.tex", main);
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);
    dir.write(
        "main.tex",
        &main.replace("First.\n", "First.\n\nAn added paragraph.\n"),
    );
    dir.write("fake-texpresso", FAKE_TEXPRESSO);
    let fake = dir.0.join("fake-texpresso");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let log = dir.0.join("log");

    let mut proxy = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args([
            "texpresso",
            "--texpresso",
            fake.to_str().unwrap(),
            "--",
            "main.tex",
        ])
        .env("FAKE_LOG", &log)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let main_path = fs::canonicalize(dir.0.join("main.tex")).unwrap();
    let main_path = main_path.to_str().unwrap();
    let mut input = proxy.stdin.take().unwrap();
    writeln!(input, "(synctex-forward \"{main_path}\" 5)").unwrap();
    input.flush().unwrap();

    let mut reader = BufReader::new(proxy.stdout.take().unwrap());
    let mut reply = String::new();
    reader.read_line(&mut reply).unwrap();
    let mut error_reply = String::new();
    reader.read_line(&mut error_reply).unwrap();
    drop(input);
    proxy.wait().unwrap();

    // Line 5 went to texpresso as a line of the marked-up text and came
    // back as line 5 of main.tex in both SyncTeX and TeX's output stream.
    assert_eq!(reply.trim_end(), format!("(synctex \"{main_path}\" 5 -1)"));
    assert_eq!(
        error_reply.trim_end(),
        r#"(append out "./main.tex:5: Undefined control sequence.\nl.5 \\bad\n")"#
    );
    let sent = fs::read_to_string(&log).unwrap();
    assert!(sent.starts_with("(open "), "{sent}");
    assert!(sent.contains("\\\\DIFadd{An added paragraph."), "{sent}");
    let forward = sent
        .lines()
        .find(|l| l.starts_with("(synctex-forward"))
        .unwrap();
    assert_ne!(forward, format!("(synctex-forward \"{main_path}\" 5)"));
}

#[cfg(unix)]
#[test]
fn texpresso_proxy_preserves_literal_non_utf8_bytes_and_untracked_names() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;

    const RAW_FAKE_TEXPRESSO: &str = r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$FAKE_LOG"
  case "$line" in
    "(synctex-forward "*)
      printf '(append out "caf\351X\\n")\n(truncate out 5)\n' ;;
  esac
done
"#;

    let dir = TempDir::new();
    let main = "\\documentclass{article}\n\\begin{document}\nOld.\n\\end{document}\n";
    dir.write("main.tex", main);
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);
    dir.write("raw-texpresso", RAW_FAKE_TEXPRESSO);
    let fake = dir.0.join("raw-texpresso");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let log = dir.0.join("log");

    let mut proxy = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args([
            "texpresso",
            "--texpresso",
            fake.to_str().unwrap(),
            "--",
            "main.tex",
        ])
        .env("FAKE_LOG", &log)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let main_path = fs::canonicalize(dir.0.join("main.tex")).unwrap();
    let main_path = main_path.to_str().unwrap();
    let mut input = proxy.stdin.take().unwrap();

    // Non-UTF-8 file names pass through distinct and untracked.
    input
        .write_all(b"(open \"caf\xe9.tex\" \"hello\")\n")
        .unwrap();
    input
        .write_all(b"(open \"caf\xff.tex\" \"world\")\n")
        .unwrap();

    // Literal non-UTF-8 bytes in edits keep exact byte offsets.
    writeln!(
        input,
        "(open \"{main_path}\" \"\\\\documentclass{{article}}\\n\\\\begin{{document}}\\nOld.\\n\\\\end{{document}}\\n\")"
    )
    .unwrap();
    let body_offset = "\\documentclass{article}\n\\begin{document}\n".len();
    input
        .write_all(format!("(change \"{main_path}\" {body_offset} 0 \"caf").as_bytes())
        .unwrap();
    input.write_all(b"\xe9 \")\n").unwrap();
    writeln!(
        input,
        "(change \"{main_path}\" {} 4 \"New.\")",
        body_offset + 5
    )
    .unwrap();
    writeln!(input, "(synctex-forward \"{main_path}\" 3)").unwrap();
    input.flush().unwrap();

    let mut reader = BufReader::new(proxy.stdout.take().unwrap());
    let mut append_reply = String::new();
    reader.read_line(&mut append_reply).unwrap();
    let mut trunc_reply = String::new();
    reader.read_line(&mut trunc_reply).unwrap();
    drop(input);
    proxy.wait().unwrap();

    assert_eq!(append_reply.trim_end(), r#"(append out "caf\351X\n")"#);
    assert_eq!(trunc_reply.trim_end(), "(truncate out 5)");

    let sent = fs::read_to_string(&log).unwrap();
    assert!(sent.contains(r#"(open "caf\351.tex" "hello")"#), "{sent}");
    assert!(sent.contains(r#"(open "caf\377.tex" "world")"#), "{sent}");
    assert!(!sent.contains("caf\u{fffd}.tex"), "{sent}");
    assert!(sent.contains("\\\\DIFadd{caf\u{fffd} New}"), "{sent}");
}

#[cfg(unix)]
/// A stand-in for texpresso that logs every message and, like texpresso
/// with its window open, keeps running after its input closes.
#[cfg(unix)]
const STUBBORN_TEXPRESSO: &str = r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$FAKE_LOG"
done
exec sleep 600
"#;

#[cfg(unix)]
#[test]
fn texpresso_proxy_delivers_last_edits_and_ends_texpresso_when_the_editor_leaves() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new();
    let main = "\\documentclass{article}\n\\begin{document}\nFirst.\n\\end{document}\n";
    dir.write("main.tex", main);
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);
    dir.write("stubborn-texpresso", STUBBORN_TEXPRESSO);
    let fake = dir.0.join("stubborn-texpresso");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let log = dir.0.join("log");

    let mut proxy = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args([
            "texpresso",
            "--texpresso",
            fake.to_str().unwrap(),
            "--",
            "main.tex",
        ])
        .env("FAKE_LOG", &log)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let main_path = fs::canonicalize(dir.0.join("main.tex")).unwrap();
    let edited = main.replace("First.", "First, typed at the last moment.");
    let open = format!(
        "(open \"{}\" \"{}\")",
        main_path.display(),
        edited.replace('\\', "\\\\").replace('\n', "\\n")
    );
    let mut input = proxy.stdin.take().unwrap();
    writeln!(input, "{open}").unwrap();
    drop(input);

    let ended = wait_for(|| proxy.try_wait().unwrap().is_some());
    if !ended {
        proxy.kill().unwrap();
    }
    assert!(ended, "the proxy did not end texpresso and stop");
    let sent = fs::read_to_string(&log).unwrap();
    assert!(sent.contains("typed at the last moment"), "{sent}");
}

/// Waits up to `limit` for `check` to return true.
#[cfg(unix)]
fn wait_up_to(limit: std::time::Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + limit;
    while std::time::Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

/// A process that a fake texpresso started, known by the process ID that it
/// wrote to `pid_file`. When the guard is dropped, also after a failed
/// assertion, it kills the process if it may still run. It never signals a
/// process that it saw end, nor one that is not a fake of this test.
///
/// A small race remains: the process can end, and its ID can be given to
/// another process, between the check and the `kill` command. The guard
/// also skips a fake that has not yet written its ID. Both are accepted in
/// these tests.
#[cfg(unix)]
struct FakeProcess {
    pid_file: PathBuf,
    /// The value of `FAKE_PID` that the proxy got. The fake and every
    /// process that it starts have it in their environment.
    marker: PathBuf,
    gone: std::cell::Cell<bool>,
}

#[cfg(unix)]
impl FakeProcess {
    fn new(pid_file: PathBuf, marker: PathBuf) -> Self {
        Self {
            pid_file,
            marker,
            gone: std::cell::Cell::new(false),
        }
    }

    /// Returns the process ID once the fake has written all of it.
    fn pid(&self) -> Option<String> {
        let text = fs::read_to_string(&self.pid_file).ok()?;
        text.ends_with('\n').then(|| text.trim().to_owned())
    }

    fn started(&self) -> bool {
        self.pid().is_some()
    }

    /// Returns whether the process still runs. Once it has been seen to
    /// end, its ID may belong to another process, so it counts as ended
    /// from then on.
    fn is_running(&self) -> bool {
        if self.gone.get() {
            return false;
        }
        let Some(pid) = self.pid() else {
            return false;
        };
        let alive = Command::new("kill")
            .args(["-0", &pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if alive && self.is_ours(&pid) {
            return true;
        }
        self.gone.set(true);
        false
    }

    /// Returns whether the process with ID `pid` is a fake of this test,
    /// where the system shows a process's environment in /proc. Elsewhere
    /// the ID is trusted.
    fn is_ours(&self, pid: &str) -> bool {
        if !Path::new("/proc/self/environ").exists() {
            return true;
        }
        let mut marker = b"FAKE_PID=".to_vec();
        marker.extend_from_slice(self.marker.to_str().unwrap().as_bytes());
        fs::read(format!("/proc/{pid}/environ"))
            .is_ok_and(|environ| environ.split(|&b| b == 0).any(|var| var == marker))
    }
}

#[cfg(unix)]
impl Drop for FakeProcess {
    fn drop(&mut self) {
        if self.is_running()
            && let Some(pid) = self.pid()
        {
            let _ = Command::new("kill")
                .args(["-9", &pid])
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

/// The proxy, which is killed and reaped when the guard is dropped, also
/// after a failed assertion.
#[cfg(unix)]
struct Proxy(std::process::Child);

#[cfg(unix)]
impl Proxy {
    /// Waits up to five seconds for the proxy to end, and returns its exit
    /// status if it did.
    fn ends(&mut self) -> Option<std::process::ExitStatus> {
        self.ends_within(std::time::Duration::from_secs(5))
    }

    /// Waits up to `limit` for the proxy to end, and returns its exit status
    /// if it did.
    fn ends_within(&mut self, limit: std::time::Duration) -> Option<std::process::ExitStatus> {
        let mut status = None;
        wait_up_to(limit, || {
            status = self.0.try_wait().unwrap();
            status.is_some()
        });
        status
    }
}

#[cfg(unix)]
impl Drop for Proxy {
    fn drop(&mut self) {
        // After a successful wait, Rust knows that the proxy has ended and
        // does not signal its ID again. The wait is bounded, so that a
        // failed kill cannot make the test hang.
        let _ = self.0.kill();
        wait_up_to(std::time::Duration::from_secs(5), || {
            !matches!(self.0.try_wait(), Ok(None))
        });
    }
}

/// How long the proxy in these tests lets texpresso's output stand still
/// before it gives up on it, in milliseconds. The proxy's own default is
/// five seconds, which would make the tests slow.
#[cfg(unix)]
const STALL_MS: u64 = 1000;

/// Starts the proxy in `dir` with `fake` as texpresso and `main.tex` as the
/// root document. Its standard input and output are pipes. The fake gets
/// the file `pid` in `dir` for its process ID, and the returned guard ends
/// the fake.
#[cfg(unix)]
fn start_proxy(dir: &TempDir, fake: &str) -> (FakeProcess, Proxy) {
    start_proxy_with(dir, fake, STALL_MS, std::process::Stdio::null())
}

/// Like `start_proxy`, but the proxy gives up on output that stands still
/// for `stall_ms` milliseconds, and its standard error is `stderr`.
#[cfg(unix)]
fn start_proxy_with(
    dir: &TempDir,
    fake: &str,
    stall_ms: u64,
    stderr: std::process::Stdio,
) -> (FakeProcess, Proxy) {
    use std::os::unix::fs::PermissionsExt;

    dir.write("fake-texpresso", fake);
    let fake = dir.0.join("fake-texpresso");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let pid_file = dir.0.join("pid");
    let guard = FakeProcess::new(pid_file.clone(), pid_file.clone());
    let proxy = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args([
            "texpresso",
            "--texpresso",
            fake.to_str().unwrap(),
            "--",
            "main.tex",
        ])
        .env("FAKE_PID", &pid_file)
        .env("DIFFTEXR_TEST_STALL_MS", stall_ms.to_string())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(stderr)
        .spawn()
        .unwrap();
    (guard, Proxy(proxy))
}

/// Writes a small document to `dir` and commits it.
#[cfg(unix)]
fn commit_small_document(dir: &TempDir) {
    dir.write(
        "main.tex",
        "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n",
    );
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);
}

/// A stand-in for texpresso that hangs: it never reads its input and keeps
/// running. It writes its process ID to `$FAKE_PID` first.
#[cfg(unix)]
const DEAF_TEXPRESSO: &str = r#"#!/bin/sh
echo $$ > "$FAKE_PID"
exec sleep 600
"#;

#[cfg(unix)]
#[test]
fn texpresso_proxy_stops_in_time_when_texpresso_stops_reading() {
    let dir = TempDir::new();
    // The marked-up document is larger than a pipe holds, so the proxy
    // cannot hand all of it to a texpresso that does not read.
    let mut main = String::from("\\documentclass{article}\n\\begin{document}\n");
    for n in 0..5000 {
        main.push_str(&format!(
            "Line {n} of a long document that fills the pipe.\n"
        ));
    }
    main.push_str("\\end{document}\n");
    dir.write("main.tex", &main);
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);

    let (fake, mut proxy) = start_proxy(&dir, DEAF_TEXPRESSO);
    let _output = proxy.0.stdout.take().unwrap();
    assert!(wait_for(|| fake.started()), "texpresso did not start");
    // The editor leaves.
    drop(proxy.0.stdin.take());

    assert!(
        proxy.ends().is_some(),
        "the proxy hung on a texpresso that does not read"
    );
    assert!(
        wait_for(|| !fake.is_running()),
        "the proxy left texpresso running"
    );
}

/// A stand-in for texpresso that answers the first message and then hangs.
/// It writes its process ID to `$FAKE_PID` first.
#[cfg(unix)]
const ANSWERING_TEXPRESSO: &str = r#"#!/bin/sh
echo $$ > "$FAKE_PID"
IFS= read -r line
printf '(flush)\n'
exec sleep 600
"#;

#[cfg(unix)]
#[test]
fn texpresso_proxy_ends_texpresso_when_writing_to_the_editor_fails() {
    let dir = TempDir::new();
    commit_small_document(&dir);

    let (fake, mut proxy) = start_proxy(&dir, ANSWERING_TEXPRESSO);
    // The editor stops reading, so passing on texpresso's answer fails. It
    // keeps its side open, so the proxy stops because of the failed write.
    drop(proxy.0.stdout.take());
    let _input = proxy.0.stdin.take().unwrap();

    let status = proxy.ends();
    assert!(
        status.is_some(),
        "the proxy did not stop after a failed write"
    );
    assert!(!status.unwrap().success());
    assert!(
        wait_for(|| fake.started() && !fake.is_running()),
        "the proxy left texpresso running after an error"
    );
}

/// A stand-in for texpresso that writes more output than a pipe holds and
/// then hangs. The proxy passes every line on unchanged, because none of
/// them is a message. It writes its process ID to `$FAKE_PID` first, and
/// creates `$FAKE_PID.written` once the proxy has taken all of its output.
#[cfg(unix)]
const LOUD_TEXPRESSO: &str = r#"#!/bin/sh
echo $$ > "$FAKE_PID"
i=0
while [ $i -lt 4000 ]; do
  printf ')not a message, line %s, padded to fill the pipe .............................\n' $i
  i=$((i + 1))
done
: > "$FAKE_PID.written"
exec sleep 600
"#;

#[cfg(unix)]
#[test]
fn texpresso_proxy_stops_when_the_editor_leaves_without_reading_its_output() {
    let dir = TempDir::new();
    commit_small_document(&dir);

    let (fake, mut proxy) = start_proxy(&dir, LOUD_TEXPRESSO);
    // The editor keeps its output pipe open but never reads it, so the
    // proxy cannot pass on all of texpresso's output.
    let _output = proxy.0.stdout.take().unwrap();
    let written = dir.0.join("pid.written");
    assert!(
        wait_for(|| written.exists()),
        "texpresso did not write its output"
    );
    std::thread::sleep(std::time::Duration::from_millis(200));
    // The editor closes its input to the proxy.
    drop(proxy.0.stdin.take());

    let status = proxy.ends();
    assert!(
        status.is_some(),
        "the proxy hung on an editor that does not read"
    );
    // Output for the editor was dropped, so the proxy reports a failure.
    assert!(!status.unwrap().success());
    assert!(
        wait_for(|| !fake.is_running()),
        "the proxy left texpresso running"
    );
}

/// A stand-in for texpresso that sends one large image of the headless
/// preview and then ends with exit code 0. It writes its process ID to
/// `$FAKE_PID` and the image data to `$FAKE_PID.image` first.
#[cfg(unix)]
const LAST_WORD_TEXPRESSO: &str = r#"#!/bin/sh
echo $$ > "$FAKE_PID"
head -c 262144 /dev/urandom > "$FAKE_PID.image"
printf '["preview-image",{"requestId":1,"byteLength":262144}]\n'
cat "$FAKE_PID.image"
exit 0
"#;

#[cfg(unix)]
#[test]
fn texpresso_proxy_passes_on_all_of_texpresso_last_output_to_a_slow_editor() {
    use std::io::Read;

    let dir = TempDir::new();
    commit_small_document(&dir);

    let (_fake, mut proxy) =
        start_proxy_with(&dir, LAST_WORD_TEXPRESSO, 3000, std::process::Stdio::null());
    // The editor stays, but it starts to read only after texpresso has
    // ended, and then reads in small pieces. It waits for longer than
    // `STALL_MS`, so this proxy may let the output stand still for longer.
    let _input = proxy.0.stdin.take().unwrap();
    let mut output = proxy.0.stdout.take().unwrap();
    let image = dir.0.join("pid.image");
    let reader = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let mut received = Vec::new();
        let mut piece = [0; 4096];
        loop {
            match output.read(&mut piece) {
                Ok(0) | Err(_) => break,
                Ok(n) => received.extend_from_slice(&piece[..n]),
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        received
    });

    let status = proxy.ends();
    assert!(status.is_some(), "the proxy did not stop");
    assert_eq!(status.unwrap().code(), Some(0));
    let received = reader.join().unwrap();
    let sent = fs::read(&image).unwrap();
    let header = received.iter().position(|&b| b == b'\n').unwrap() + 1;
    assert!(received.starts_with(b"[\"preview-image\""));
    assert_eq!(received.len() - header, sent.len());
    assert!(received[header..] == sent[..], "the image data changed");
}

#[cfg(unix)]
#[test]
fn texpresso_proxy_passes_on_all_output_to_an_editor_that_reads_slowly_but_steadily() {
    use std::io::Read;

    let dir = TempDir::new();
    commit_small_document(&dir);

    let (_fake, mut proxy) = start_proxy(&dir, LAST_WORD_TEXPRESSO);
    // The editor reads at most 4 KiB every 50 ms. Taking the whole image
    // thus lasts more than three seconds, much longer than `STALL_MS`, but
    // the output never stands still for that long.
    let _input = proxy.0.stdin.take().unwrap();
    let mut output = proxy.0.stdout.take().unwrap();
    let image = dir.0.join("pid.image");
    let reader = std::thread::spawn(move || {
        let mut received = Vec::new();
        let mut piece = [0; 4096];
        loop {
            match output.read(&mut piece) {
                Ok(0) | Err(_) => break,
                Ok(n) => received.extend_from_slice(&piece[..n]),
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        received
    });

    let status = proxy.ends_within(std::time::Duration::from_secs(20));
    assert!(status.is_some(), "the proxy did not stop");
    assert_eq!(status.unwrap().code(), Some(0));
    let received = reader.join().unwrap();
    let sent = fs::read(&image).unwrap();
    let header = received.iter().position(|&b| b == b'\n').unwrap() + 1;
    assert!(received.starts_with(b"[\"preview-image\""));
    assert_eq!(received.len() - header, sent.len());
    assert!(received[header..] == sent[..], "the image data changed");
}

/// A stand-in for texpresso that sends 30,000 messages of about 200 bytes
/// and an image of the headless preview at once, and then ends with exit
/// code 0. The proxy needs much longer to handle the messages than
/// texpresso needs to write them. It writes its process ID to `$FAKE_PID`
/// and the image data to `$FAKE_PID.image` first.
#[cfg(unix)]
const BURST_TEXPRESSO: &str = r#"#!/bin/sh
echo $$ > "$FAKE_PID"
head -c 65536 /dev/urandom > "$FAKE_PID.image"
pad=$(printf "%0200d" 0 | tr 0 x)
seq 1 30000 | sed "s/.*/(burst & \"$pad\")/"
printf '["preview-image",{"requestId":1,"byteLength":65536}]\n'
cat "$FAKE_PID.image"
exit 0
"#;

#[cfg(unix)]
#[test]
fn texpresso_proxy_passes_on_a_burst_of_output_that_comes_just_before_texpresso_ends() {
    use std::io::Read;

    let dir = TempDir::new();
    commit_small_document(&dir);

    let (_fake, mut proxy) = start_proxy(&dir, BURST_TEXPRESSO);
    // The editor stays and reads all the time.
    let _input = proxy.0.stdin.take().unwrap();
    let mut output = proxy.0.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut received = Vec::new();
        let _ = output.read_to_end(&mut received);
        received
    });

    let status = proxy.ends_within(std::time::Duration::from_secs(20));
    assert!(status.is_some(), "the proxy did not stop");
    assert_eq!(status.unwrap().code(), Some(0));
    let received = reader.join().unwrap();
    let start = received
        .windows(16)
        .position(|w| w == b"[\"preview-image\"")
        .expect("the image did not arrive");
    let messages = std::str::from_utf8(&received[..start]).unwrap();
    let pad = "x".repeat(200);
    let expected: String = (1..=30000)
        .map(|n| format!("(burst {n} \"{pad}\")\n"))
        .collect();
    assert!(
        messages == expected,
        "the messages did not all arrive in order"
    );
    let header = start + received[start..].iter().position(|&b| b == b'\n').unwrap() + 1;
    let sent = fs::read(dir.0.join("pid.image")).unwrap();
    assert_eq!(received.len() - header, sent.len());
    assert!(received[header..] == sent[..], "the image data changed");
}

#[cfg(unix)]
#[test]
fn texpresso_proxy_gives_up_on_an_editor_that_stays_but_never_reads() {
    use std::io::Read;

    let dir = TempDir::new();
    commit_small_document(&dir);

    let started = std::time::Instant::now();
    let (_fake, mut proxy) = start_proxy_with(
        &dir,
        LAST_WORD_TEXPRESSO,
        STALL_MS,
        std::process::Stdio::piped(),
    );
    // The editor keeps both pipes open but never reads, so the image does
    // not fit into the pipe to the editor.
    let _input = proxy.0.stdin.take().unwrap();
    let _output = proxy.0.stdout.take().unwrap();
    let mut stderr = proxy.0.stderr.take().unwrap();

    let limit = std::time::Duration::from_millis(STALL_MS + 2000);
    let status = proxy.ends_within(limit);
    assert!(
        status.is_some(),
        "the proxy hung on an editor that does not read"
    );
    assert!(!status.unwrap().success());
    assert!(started.elapsed() >= std::time::Duration::from_millis(STALL_MS));
    let mut message = String::new();
    stderr.read_to_string(&mut message).unwrap();
    assert!(
        message.contains("the editor did not read texpresso's last output"),
        "{message}"
    );
}

/// A stand-in for texpresso that sends one whole image, and then one with
/// fewer bytes than its header gives, and ends with exit code 0.
#[cfg(unix)]
const CUT_IMAGE_TEXPRESSO: &str = r#"#!/bin/sh
echo $$ > "$FAKE_PID"
head -c 262144 /dev/urandom > "$FAKE_PID.image"
printf '["preview-image",{"requestId":1,"byteLength":262144}]\n'
cat "$FAKE_PID.image"
printf '["preview-image",{"requestId":1,"byteLength":262144}]\n'
printf 'abc'
exit 0
"#;

#[cfg(unix)]
#[test]
fn texpresso_proxy_reports_an_image_that_does_not_arrive_whole() {
    use std::io::Read;

    let dir = TempDir::new();
    commit_small_document(&dir);

    let (_fake, mut proxy) = start_proxy_with(
        &dir,
        CUT_IMAGE_TEXPRESSO,
        STALL_MS,
        std::process::Stdio::piped(),
    );
    let _input = proxy.0.stdin.take().unwrap();
    let mut output = proxy.0.stdout.take().unwrap();
    let mut stderr = proxy.0.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut received = Vec::new();
        // The editor starts to read only after texpresso has ended.
        std::thread::sleep(std::time::Duration::from_millis(250));
        let _ = output.read_to_end(&mut received);
        received
    });

    let status = proxy.ends_within(std::time::Duration::from_millis(STALL_MS + 2000));
    assert!(status.is_some(), "the proxy did not stop");
    assert!(!status.unwrap().success());
    let mut message = String::new();
    stderr.read_to_string(&mut message).unwrap();
    assert!(
        message.contains("stopped in the middle of a message"),
        "{message}"
    );
    // The whole image arrives unchanged, and the cut one does not arrive.
    let received = reader.join().unwrap();
    let header = received.iter().position(|&b| b == b'\n').unwrap() + 1;
    let sent = fs::read(dir.0.join("pid.image")).unwrap();
    assert!(
        received[header..] == sent[..],
        "the whole image did not arrive"
    );
}

/// A stand-in for texpresso that starts a process that keeps texpresso's
/// output open, and then ends with exit code 7. It writes its process ID to
/// `$FAKE_PID` and that of the process to `$FAKE_PID.child`.
#[cfg(unix)]
const PARENT_TEXPRESSO: &str = r#"#!/bin/sh
echo $$ > "$FAKE_PID"
sleep 600 &
echo $! > "$FAKE_PID.child"
exit 7
"#;

#[cfg(unix)]
#[test]
fn texpresso_proxy_notices_that_texpresso_ended_while_its_output_stays_open() {
    let dir = TempDir::new();
    commit_small_document(&dir);

    let pid_file = dir.0.join("pid");
    let child = FakeProcess::new(dir.0.join("pid.child"), pid_file);
    let (_fake, mut proxy) = start_proxy(&dir, PARENT_TEXPRESSO);
    // The editor stays, so only texpresso's end can stop the proxy.
    let _input = proxy.0.stdin.take().unwrap();
    let _output = proxy.0.stdout.take().unwrap();

    let status = proxy.ends();
    assert!(
        status.is_some(),
        "the proxy did not notice that texpresso ended"
    );
    assert_eq!(status.unwrap().code(), Some(7));
    assert!(
        wait_for(|| child.started()),
        "texpresso's child did not start"
    );
}

#[cfg(unix)]
#[test]
fn texpresso_proxy_can_compare_the_root_with_a_file() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new();
    let main = "\\documentclass{article}\n\\begin{document}\nNew words.\n\\end{document}\n";
    dir.write("main.tex", main);
    dir.write("old.tex", &main.replace("New", "Old"));
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);
    dir.write("fake-texpresso", FAKE_TEXPRESSO);
    let fake = dir.0.join("fake-texpresso");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let log = dir.0.join("log");

    let mut proxy = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args(["texpresso", "--texpresso", fake.to_str().unwrap()])
        .args(["--old", "old.tex", "--", "main.tex"])
        .env("FAKE_LOG", &log)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut input = proxy.stdin.take().unwrap();
    input.flush().unwrap();
    drop(input);
    proxy.wait().unwrap();

    let sent = fs::read_to_string(&log).unwrap();
    assert!(sent.contains("\\\\DIFdel{Old }"), "{sent}");
    assert!(sent.contains("\\\\DIFadd{New }"), "{sent}");
}

#[cfg(unix)]
#[test]
fn texpresso_proxy_runs_texpresso_unchanged_without_a_document() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new();
    dir.write(
        "echo-texpresso",
        "#!/bin/sh\necho \"capabilities for $*\"\nexit 3\n",
    );
    let fake = dir.0.join("echo-texpresso");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let output = difftexr(
        &dir.0,
        &[
            "texpresso",
            "--texpresso",
            fake.to_str().unwrap(),
            "--",
            "-capabilities",
        ],
    );
    assert_eq!(output.stdout, b"capabilities for -capabilities\n");
    assert_eq!(output.status.code(), Some(3));
}

#[test]
fn texpresso_proxy_reports_a_bad_old_version() {
    let dir = TempDir::new();
    dir.write(
        "main.tex",
        "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n",
    );
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);
    // `true` stands in for texpresso, which must not be reached.
    let run = |extra: &[&str]| {
        let mut args = vec!["texpresso", "--texpresso", "true"];
        args.extend_from_slice(extra);
        args.extend_from_slice(&["--", "main.tex"]);
        difftexr(&dir.0, &args)
    };

    let missing = run(&["--old", "missing.tex"]);
    assert!(!missing.status.success());
    let message = String::from_utf8_lossy(&missing.stderr);
    assert!(message.contains("missing.tex"), "{message}");

    dir.write("old.tex", "x\n");
    let bad_revision = run(&["--old", "old.tex", "--git", "HEAD~5"]);
    assert!(!bad_revision.status.success());
    let message = String::from_utf8_lossy(&bad_revision.stderr);
    assert!(message.contains("HEAD~5"), "{message}");
}

#[test]
fn text_commands_can_be_named_on_the_command_line() {
    let dir = TempDir::new();
    dir.write("old.tex", "A old b.\n");
    dir.write("new.tex", "A \\hl{new} \\note{more} b.\n");
    let output = difftexr(&dir.0, &["--text-command", "hl,note", "old.tex", "new.tex"]);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("\\hl{\\DIFadd{new}}"), "{text}");
    assert!(text.contains("\\note{\\DIFadd{more}}"), "{text}");
}

#[test]
fn main_command_reads_and_validates_difftexr_style_from_env() {
    let dir = TempDir::new();
    dir.write(
        "old.tex",
        "\\documentclass{article}\n\\begin{document}\nOld.\n\\end{document}\n",
    );
    dir.write(
        "new.tex",
        "\\documentclass{article}\n\\begin{document}\nNew.\n\\end{document}\n",
    );

    let output = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .env("DIFFTEXR_STYLE", "cfont")
        .args(["old.tex", "new.tex"])
        .output()
        .unwrap();
    let text = stdout(&output);
    assert!(text.contains("%DIF CFONT PREAMBLE (difftexr)"), "{text}");

    let overridden = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .env("DIFFTEXR_STYLE", "cfont")
        .args(["--style", "underline", "old.tex", "new.tex"])
        .output()
        .unwrap();
    let text = stdout(&overridden);
    assert!(
        text.contains("%DIF UNDERLINE PREAMBLE (difftexr)"),
        "{text}"
    );

    let invalid = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .env("DIFFTEXR_STYLE", "invalid")
        .args(["old.tex", "new.tex"])
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    let message = String::from_utf8_lossy(&invalid.stderr);
    assert!(message.contains("invalid"), "{message}");
}

#[test]
fn reads_and_validates_markup_colours() {
    let dir = TempDir::new();
    dir.write(
        "old.tex",
        "\\documentclass{article}\n\\begin{document}\nOld.\n\\end{document}\n",
    );
    dir.write(
        "new.tex",
        "\\documentclass{article}\n\\begin{document}\nNew.\n\\end{document}\n",
    );

    let text = stdout(&difftexr(&dir.0, &["old.tex", "new.tex"]));
    assert!(text.contains("\\colorlet{DIF@addcolor}{blue}\n"), "{text}");
    assert!(text.contains("\\colorlet{DIF@delcolor}{red}\n"), "{text}");
    assert!(
        text.contains("{{\\DIFlinkcolor{DIF@addcolor}\\color{DIF@addcolor}\\relax \\uwave{#1}}}"),
        "{text}"
    );
    assert!(
        text.contains("{{\\DIFlinkcolor{DIF@delcolor}\\color{DIF@delcolor}\\relax \\sout{#1}}}"),
        "{text}"
    );

    let from_flags = difftexr(
        &dir.0,
        &[
            "--add-color",
            "HTML:1f77b4",
            "--del-color",
            "red!70!black",
            "old.tex",
            "new.tex",
        ],
    );
    let text = stdout(&from_flags);
    assert!(
        text.contains("\\definecolor{DIF@addcolor}{HTML}{1f77b4}\n"),
        "{text}"
    );
    assert!(
        text.contains("\\colorlet{DIF@delcolor}{red!70!black}\n"),
        "{text}"
    );
    assert!(!text.contains("{DIF@addcolor}{blue}"), "{text}");

    // The environment is read when no flag is given, and a flag overrides it.
    let from_env = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .env("DIFFTEXR_ADD_COLOR", "green!50!black")
        .env("DIFFTEXR_DEL_COLOR", "orange")
        .args(["--del-color", "magenta", "old.tex", "new.tex"])
        .output()
        .unwrap();
    let text = stdout(&from_env);
    assert!(
        text.contains("\\colorlet{DIF@addcolor}{green!50!black}\n"),
        "{text}"
    );
    assert!(
        text.contains("\\colorlet{DIF@delcolor}{magenta}\n"),
        "{text}"
    );

    for bad in [
        "",
        "red}",
        "red,blue",
        "a b",
        "\\red",
        "HTML:12345",
        "HTML:12345g",
    ] {
        let failed = difftexr(&dir.0, &["--add-color", bad, "old.tex", "new.tex"]);
        assert!(
            !failed.status.success(),
            "--add-color {bad:?} unexpectedly succeeded"
        );
        let failed = Command::new(env!("CARGO_BIN_EXE_difftexr"))
            .current_dir(&dir.0)
            .env("DIFFTEXR_DEL_COLOR", bad)
            .args(["old.tex", "new.tex"])
            .output()
            .unwrap();
        assert!(
            !failed.status.success(),
            "DIFFTEXR_DEL_COLOR={bad:?} unexpectedly succeeded"
        );
    }

    let texpresso_help = stdout(&difftexr(&dir.0, &["texpresso", "--help"]));
    assert!(
        texpresso_help.contains("--add-color <COLOR>"),
        "{texpresso_help}"
    );
    assert!(
        texpresso_help.contains("--del-color <COLOR>"),
        "{texpresso_help}"
    );
}

#[cfg(unix)]
#[test]
fn accepts_and_validates_time_limit_from_flags_and_env() {
    let dir = TempDir::new();
    dir.write(
        "old.tex",
        "\\documentclass{article}\n\\begin{document}\nOld.\n\\end{document}\n",
    );
    dir.write(
        "new.tex",
        "\\documentclass{article}\n\\begin{document}\nNew.\n\\end{document}\n",
    );

    let main_help = stdout(&difftexr(&dir.0, &["--help"]));
    assert!(main_help.contains("--time-limit <SECONDS>"), "{main_help}");
    assert!(
        main_help.contains("Default: DIFFTEXR_TIME_LIMIT if set, otherwise 10"),
        "{main_help}"
    );

    let short_help = stdout(&difftexr(&dir.0, &["-h"]));
    assert!(
        short_help
            .contains("Maximum seconds to spend searching for minimal changes, or 0 for no limit"),
        "{short_help}"
    );

    let texpresso_help = stdout(&difftexr(&dir.0, &["texpresso", "--help"]));
    assert!(
        texpresso_help.contains("--time-limit <SECONDS>"),
        "{texpresso_help}"
    );
    assert!(
        texpresso_help.contains("Default: DIFFTEXR_TIME_LIMIT if set, otherwise 2"),
        "{texpresso_help}"
    );

    for args in [
        &["--time-limit", "0", "old.tex", "new.tex"][..],
        &["--time-limit", "0.5", "old.tex", "new.tex"][..],
    ] {
        let text = stdout(&difftexr(&dir.0, args));
        assert!(text.contains("\\DIFadd{New}"), "{text}");
    }

    let from_env = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .env("DIFFTEXR_TIME_LIMIT", "0.5")
        .args(["old.tex", "new.tex"])
        .output()
        .unwrap();
    assert!(stdout(&from_env).contains("\\DIFadd{New}"));

    // An explicit flag on the command line overrides DIFFTEXR_TIME_LIMIT.
    let overridden = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .env("DIFFTEXR_TIME_LIMIT", "bad")
        .args(["--time-limit", "2", "old.tex", "new.tex"])
        .output()
        .unwrap();
    assert!(stdout(&overridden).contains("\\DIFadd{New}"));

    for bad_arg in ["--time-limit=-1", "--time-limit="] {
        let failed = difftexr(&dir.0, &[bad_arg, "old.tex", "new.tex"]);
        assert!(!failed.status.success(), "{bad_arg} unexpectedly succeeded");
    }
    for bad_env in ["", "-0", "1e-999", "nan", "9999999999"] {
        let failed = Command::new(env!("CARGO_BIN_EXE_difftexr"))
            .current_dir(&dir.0)
            .env("DIFFTEXR_TIME_LIMIT", bad_env)
            .args(["old.tex", "new.tex"])
            .output()
            .unwrap();
        assert!(
            !failed.status.success(),
            "DIFFTEXR_TIME_LIMIT={bad_env:?} unexpectedly succeeded"
        );
    }

    let invalid = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .env("DIFFTEXR_TIME_LIMIT", "bad")
        .args(["old.tex", "new.tex"])
        .output()
        .unwrap();
    let message = String::from_utf8_lossy(&invalid.stderr);
    assert!(message.contains("invalid DIFFTEXR_TIME_LIMIT"), "{message}");
}

#[cfg(unix)]
#[test]
fn texpresso_accepts_and_validates_time_limit() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = TempDir::new();
    // Both `difftexr texpresso` and the `difftexr-texpresso` alias accept the
    // time limit from flags and from DIFFTEXR_TIME_LIMIT.
    dir.write(
        "main.tex",
        "\\documentclass{article}\n\\begin{document}\nFirst.\n\\end{document}\n",
    );
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "one"]);
    dir.write(
        "main.tex",
        "\\documentclass{article}\n\\begin{document}\nSecond.\n\\end{document}\n",
    );
    dir.write("fake-texpresso", FAKE_TEXPRESSO);
    let fake = dir.0.join("fake-texpresso");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();

    let log_sub = dir.0.join("log-sub");
    let sub_out = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .env("FAKE_LOG", &log_sub)
        .args([
            "texpresso",
            "--time-limit",
            "0.5",
            "--texpresso",
            fake.to_str().unwrap(),
            "--",
            "main.tex",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(sub_out.status.success(), "{sub_out:?}");
    assert!(
        fs::read_to_string(&log_sub)
            .unwrap()
            .contains("\\\\DIFadd{Second}")
    );

    let alias = dir.0.join("difftexr-texpresso");
    symlink(env!("CARGO_BIN_EXE_difftexr"), &alias).unwrap();
    let log_alias = dir.0.join("log-alias");
    let alias_out = Command::new(&alias)
        .current_dir(&dir.0)
        .env("FAKE_LOG", &log_alias)
        .env("DIFFTEXR_TEXPRESSO", &fake)
        .env("DIFFTEXR_TIME_LIMIT", "0.5")
        .arg("main.tex")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(alias_out.status.success(), "{alias_out:?}");
    assert!(
        fs::read_to_string(&log_alias)
            .unwrap()
            .contains("\\\\DIFadd{Second}")
    );

    // A flag on the subcommand also wins over an invalid DIFFTEXR_TIME_LIMIT,
    // and commands that compare nothing ignore the variable.
    let sub_override = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .env("FAKE_LOG", dir.0.join("log-override"))
        .env("DIFFTEXR_TIME_LIMIT", "bad")
        .args([
            "texpresso",
            "--time-limit",
            "2",
            "--texpresso",
            fake.to_str().unwrap(),
            "--",
            "main.tex",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(sub_override.status.success(), "{sub_override:?}");
    let capabilities = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .env("DIFFTEXR_TIME_LIMIT", "bad")
        .args(["texpresso", "--texpresso", "true", "--", "-capabilities"])
        .output()
        .unwrap();
    assert!(capabilities.status.success(), "{capabilities:?}");
    let alias_bad = Command::new(&alias)
        .current_dir(&dir.0)
        .env("DIFFTEXR_TEXPRESSO", &fake)
        .env("DIFFTEXR_TIME_LIMIT", "1e-999")
        .arg("main.tex")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!alias_bad.status.success());
}

#[test]
fn watch_stops_at_once_on_an_invalid_time_limit() {
    let dir = TempDir::new();
    dir.write("old.tex", "Old.\n");
    dir.write("new.tex", "New.\n");
    let mut watch = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .env("DIFFTEXR_TIME_LIMIT", "bad")
        .args(["--watch", "-o", "out.tex", "old.tex", "new.tex"])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stopped = wait_for(|| watch.try_wait().unwrap().is_some());
    if !stopped {
        watch.kill().unwrap();
    }
    assert!(
        stopped,
        "--watch kept running with an invalid DIFFTEXR_TIME_LIMIT"
    );
    let output = watch.wait_with_output().unwrap();
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("invalid DIFFTEXR_TIME_LIMIT"), "{message}");
}

#[test]
fn frames_images_whose_files_changed_since_a_git_revision() {
    let dir = TempDir::new();
    let body = |names: [&str; 3]| {
        format!(
            "\\documentclass{{article}}\n\\usepackage{{graphicx}}\n\\begin{{document}}\n\
             A \\includegraphics{{{}}}\n\nB \\includegraphics{{{}}}\n\nC \\includegraphics{{{}}}\n\
             \\end{{document}}\n",
            names[0], names[1], names[2]
        )
    };
    dir.write("main.tex", &body(["edited", "renamed", "both"]));
    dir.write("edited.png", "one");
    dir.write("renamed.png", "two");
    dir.write("both.png", "three");
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "init"]);
    dir.write("edited.png", "one, edited");
    dir.git(&["mv", "renamed.png", "new-name.png"]);
    dir.git(&["mv", "both.png", "both-new.png"]);
    dir.write("both-new.png", "three, edited");
    dir.write("main.tex", &body(["edited", "new-name", "both-new"]));

    let text = stdout(&difftexr(&dir.0, &["--git", "HEAD", "main.tex"]));
    let framed = |name: &str| {
        text.contains(&format!(
            "\\DIFgraphicsnext%DIFAUXCMD\n\\DIFaddbegin \\DIFaddFL{{\\includegraphics{{{name}}}}}"
        )) || text.contains(&format!(
            "\\DIFgraphicsnext%DIFAUXCMD\n\\DIFaddFL{{\\includegraphics{{{name}}}}}"
        ))
    };
    assert!(framed("edited"), "{text}");
    assert!(!framed("new-name"), "{text}");
    assert!(framed("both-new"), "{text}");

    let text = stdout(&difftexr(
        &dir.0,
        &["--git", "HEAD", "--graphics-markup", "none", "main.tex"],
    ));
    assert!(!text.contains("DIFgraphics"), "{text}");
    // Without an output file, there is no place for copies of old images.
    let both = difftexr(
        &dir.0,
        &["--git", "HEAD", "--graphics-markup", "both", "main.tex"],
    );
    assert!(String::from_utf8_lossy(&both.stderr).contains("needs --output"));
    let text = stdout(&both);
    let body = &text[text.find("\\begin{document}").unwrap()..];
    assert!(!body.contains("\\DIFgraphicsboth"), "{body}");

    // With one, the old versions of the edited image and of the image that
    // was renamed and edited are copied next to it. The image that was only
    // renamed has none.
    fs::create_dir(dir.0.join("out")).unwrap();
    stdout(&difftexr(
        &dir.0,
        &[
            "--git",
            "HEAD",
            "--graphics-markup",
            "both",
            "main.tex",
            "-o",
            "out/diff.tex",
        ],
    ));
    let text = fs::read_to_string(dir.0.join("out/diff.tex")).unwrap();
    let mut copies: Vec<_> = fs::read_dir(dir.0.join("out/difftexr-graphics"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    copies.sort_by_key(|path| fs::read_to_string(path).unwrap());
    let contents: Vec<_> = copies
        .iter()
        .map(|path| fs::read_to_string(path).unwrap())
        .collect();
    assert_eq!(contents, ["one", "three"], "{copies:?}");
    for (copy, new) in copies.iter().zip(["edited", "both-new"]) {
        let name = copy.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            text.contains(&format!(
                "\\DIFgraphicsboth{{\\DIFgraphicsold{{difftexr-graphics/{name}}}}}%DIFAUXCMD\n\
                 \\DIFaddFL{{\\includegraphics{{{new}}}}}"
            )),
            "{text}"
        );
    }

    // A copy with the wrong contents is written again.
    fs::write(&copies[0], "wrong").unwrap();
    stdout(&difftexr(
        &dir.0,
        &[
            "--git",
            "HEAD",
            "--graphics-markup",
            "both",
            "main.tex",
            "-o",
            "out/diff.tex",
        ],
    ));
    assert_eq!(fs::read_to_string(&copies[0]).unwrap(), "one");

    // A directory for copies that is a symbolic link is not written into.
    #[cfg(unix)]
    {
        fs::remove_dir_all(dir.0.join("out/difftexr-graphics")).unwrap();
        fs::create_dir(dir.0.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink("../elsewhere", dir.0.join("out/difftexr-graphics")).unwrap();
        let refused = difftexr(
            &dir.0,
            &[
                "--git",
                "HEAD",
                "--graphics-markup",
                "both",
                "main.tex",
                "-o",
                "out/diff.tex",
            ],
        );
        assert!(!refused.status.success());
        assert_eq!(fs::read_dir(dir.0.join("elsewhere")).unwrap().count(), 0);
    }
}

#[test]
fn watch_updates_the_output_when_only_an_image_changes() {
    let dir = TempDir::new();
    let main = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\
                A \\includegraphics{fig} b.\n\nC \\includegraphics{img/later} d.\n\\end{document}\n";
    dir.write("main.tex", main);
    dir.write("fig.png", "one");
    dir.git(&["init", "-q"]);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "init"]);
    let output = dir.0.join("diff.tex");

    let mut child = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args(["--watch", "--git", "HEAD", "main.tex", "-o", "diff.tex"])
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let read = || fs::read_to_string(&output).unwrap_or_default();
    let framed = |name: &str| {
        let text = read();
        text.contains(&format!("\\DIFaddFL{{\\includegraphics{{{name}}}}}"))
    };
    let first = wait_for(|| read().contains("\\begin{document}"));
    let unframed = !framed("fig");

    // Only the image changes, not the text.
    dir.write("fig.png", "two");
    let after_edit = wait_for(|| framed("fig"));
    // An image appears in a directory that did not exist.
    dir.write("img/later.png", "new");
    let after_new_directory = wait_for(|| framed("img/later"));
    child.kill().unwrap();
    child.wait().unwrap();

    assert!(first && unframed, "the first result is wrong: {}", read());
    assert!(
        after_edit,
        "an image change did not update the output: {}",
        read()
    );
    assert!(
        after_new_directory,
        "a new image directory was not noticed: {}",
        read()
    );
}

#[cfg(unix)]
#[test]
fn watch_notices_a_symbolic_link_that_is_pointed_elsewhere() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new();
    let main = "\\documentclass{article}\n\\usepackage{graphicx}\n\\begin{document}\n\
                A \\includegraphics{fig} b \\includegraphics{img/plot} c \\includegraphics{chain} d \\includegraphics{late}.\n\\end{document}\n";
    dir.write("main.tex", main);
    dir.write("runs/1/fig.png", "one");
    dir.write("runs/2/fig.png", "two");
    dir.write("runs/1/plot.png", "one");
    dir.write("runs/2/plot.png", "two");
    dir.write("runs/1/chain.png", "one");
    dir.write("runs/2/chain.png", "two");
    fs::create_dir(dir.0.join("links")).unwrap();
    symlink("runs/1/fig.png", dir.0.join("fig.png")).unwrap();
    symlink("runs/1", dir.0.join("img")).unwrap();
    // A link that leads to another link.
    symlink("../runs/1/chain.png", dir.0.join("links/current.png")).unwrap();
    symlink("links/current.png", dir.0.join("chain.png")).unwrap();
    // A link whose file and directory do not exist yet.
    symlink("runs/3/late.png", dir.0.join("late.png")).unwrap();
    let output = dir.0.join("diff.tex");

    // The old version is a copy of the new one, with the files of run 1.
    dir.write("old/main.tex", main);
    dir.write("old/fig.png", "one");
    dir.write("old/img/plot.png", "one");
    dir.write("old/chain.png", "one");
    dir.write("old/late.png", "one");
    let mut child = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args(["--watch", "old/main.tex", "main.tex", "-o", "diff.tex"])
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let read = || fs::read_to_string(&output).unwrap_or_default();
    let framed = |name: &str| {
        let text = read();
        text.contains(&format!("\\DIFaddFL{{\\includegraphics{{{name}}}}}"))
    };
    let first = wait_for(|| read().contains("\\begin{document}"));
    let unframed = !framed("fig") && !framed("img/plot") && !framed("chain");

    // The link to a file points to another file.
    fs::remove_file(dir.0.join("fig.png")).unwrap();
    symlink("runs/2/fig.png", dir.0.join("fig.png")).unwrap();
    let after_file_link = wait_for(|| framed("fig"));
    // The link to a directory points to another directory.
    fs::remove_file(dir.0.join("img")).unwrap();
    symlink("runs/2", dir.0.join("img")).unwrap();
    let after_directory_link = wait_for(|| framed("img/plot"));
    // The second link of a chain points to another file.
    fs::remove_file(dir.0.join("links/current.png")).unwrap();
    symlink("../runs/2/chain.png", dir.0.join("links/current.png")).unwrap();
    let after_chain_link = wait_for(|| framed("chain"));
    // The file that a dangling link points to appears.
    dir.write("runs/3/late.png", "two");
    let after_dangling_link = wait_for(|| framed("late"));
    child.kill().unwrap();
    child.wait().unwrap();

    assert!(first && unframed, "the first result is wrong: {}", read());
    assert!(
        after_file_link,
        "a changed file link was not noticed: {}",
        read()
    );
    assert!(
        after_directory_link,
        "a changed directory link was not noticed: {}",
        read()
    );
    assert!(
        after_chain_link,
        "a changed link in a chain was not noticed: {}",
        read()
    );
    assert!(
        after_dangling_link,
        "the file of a dangling link was not noticed: {}",
        read()
    );
}

#[test]
fn log_subcommand_rewrites_in_place_supports_map_flag_and_preserves_non_utf8() {
    let dir = TempDir::new();
    let help = stdout(&difftexr(&dir.0, &["log", "--help"]));
    assert!(help.contains("--map <MAP>"), "{help}");
    assert!(help.contains(".difftexr-map"), "{help}");

    dir.write("old/main.tex", MAIN);
    dir.write("old/ch/intro.tex", "Old one.\n\nOld two.\n");
    dir.write("new/main.tex", MAIN);
    dir.write(
        "new/ch/intro.tex",
        "New one.\n\nNew two.\n\nTarget chapter line.\n",
    );
    stdout(&difftexr(
        &dir.0,
        &[
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "paper.v2.tex",
        ],
    ));

    let diff_text = fs::read_to_string(dir.0.join("paper.v2.tex")).unwrap();
    let marked_target = diff_text
        .lines()
        .position(|l| l.contains("Target chapter line."))
        .unwrap()
        + 1;
    assert!(marked_target > 5);

    let mut raw_log = Vec::new();
    raw_log.extend_from_slice(b"This is pdfTeX\n(./paper.v2.tex\n");
    raw_log.extend_from_slice(b"\\T1/cmr/m/n/10 caf\xe9 \xff\n");
    raw_log.extend_from_slice(
        format!("./paper.v2.tex:{marked_target}: Undefined control sequence.\nl.{marked_target} \\bad\n)\n")
            .as_bytes(),
    );
    let log_path = dir.0.join("paper.v2.log");
    fs::write(&log_path, &raw_log).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&log_path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    // `difftexr log` finds `paper.v2.difftexr-map` from `paper.v2.log` and
    // ignores an invalid DIFFTEXR_TIME_LIMIT in the environment.
    let run = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .env("DIFFTEXR_TIME_LIMIT", "bad")
        .args(["log", "paper.v2.log"])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&log_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "rewriting changed 0600 permissions to {mode:o}"
        );
    }

    let once = fs::read(&log_path).unwrap();
    let intro_canon = canonical_tex_path(dir.0.join("new/ch/intro.tex"));
    let expected_err = format!("{intro_canon}:5: Undefined control sequence.\nl.5 \\bad\n");
    assert!(
        once.windows(b"caf\xe9 \xff\n".len())
            .any(|w| w == b"caf\xe9 \xff\n"),
        "non-UTF-8 bytes were altered"
    );
    assert!(
        once.windows(expected_err.len())
            .any(|w| w == expected_err.as_bytes()),
        "{}",
        String::from_utf8_lossy(&once)
    );

    // Running `difftexr log` a second time does not write the file at all.
    #[cfg(unix)]
    let inode_before = {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let ino = fs::metadata(&log_path).unwrap().ino();
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o500)).unwrap();
        ino
    };
    let second = difftexr(&dir.0, &["log", "paper.v2.log"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(fs::metadata(&log_path).unwrap().ino(), inode_before);
    }
    stdout(&second);
    let twice = fs::read(&log_path).unwrap();
    assert_eq!(once, twice);

    // `--map` works when `pdflatex -output-directory=build` wrote the log in another folder.
    let build_log = dir.0.join("build/paper.v2.log");
    fs::create_dir_all(build_log.parent().unwrap()).unwrap();
    fs::write(&build_log, &raw_log).unwrap();
    stdout(&difftexr(
        &dir.0,
        &[
            "log",
            "build/paper.v2.log",
            "--map",
            "paper.v2.difftexr-map",
        ],
    ));
    let build_rewritten = fs::read(&build_log).unwrap();
    assert!(
        build_rewritten
            .windows(expected_err.len())
            .any(|w| w == expected_err.as_bytes()),
        "{}",
        String::from_utf8_lossy(&build_rewritten)
    );

    // `--map` also works when TeX ran `pdflatex -output-directory=build sub/paper.v2.tex`
    // from the project root and `difftexr log` runs from a separate directory.
    fs::create_dir_all(dir.0.join("sub")).unwrap();
    stdout(&difftexr(
        &dir.0,
        &[
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "sub/paper.v2.tex",
        ],
    ));
    let sub_log = dir.0.join("build/sub.v2.log");
    fs::write(
        &sub_log,
        format!(
            "This is pdfTeX\n(sub/paper.v2.tex\nsub/paper.v2.tex:{marked_target}: Undefined control sequence.\nl.{marked_target} \\bad\n)\n"
        ),
    )
    .unwrap();
    let elsewhere = dir.0.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    stdout(&difftexr(
        &elsewhere,
        &[
            "log",
            "../build/sub.v2.log",
            "--map",
            "../sub/paper.v2.difftexr-map",
        ],
    ));
    let sub_rewritten = fs::read_to_string(&sub_log).unwrap();
    assert!(sub_rewritten.contains(&expected_err), "{sub_rewritten}");

    // If an unrelated `sub/paper.v2.tex` exists in the current directory (for
    // example after `\input{sub/paper.v2.tex}` from `other/`), the suffix
    // fallback does not translate that other file's errors with our map.
    let other_dir = dir.0.join("other");
    dir.write("other/sub/paper.v2.tex", "Unrelated included file.\n");
    let sub_generated_canon = fs::canonicalize(dir.0.join("sub/paper.v2.tex")).unwrap();
    let mixed_log = dir.0.join("build/mixed.v2.log");
    fs::write(
        &mixed_log,
        format!(
            "This is pdfTeX\n({}\n(sub/paper.v2.tex\nsub/paper.v2.tex:{marked_target}: Undefined control sequence.\nl.{marked_target} \\otherbad\n)\n{}:{marked_target}: Undefined control sequence.\nl.{marked_target} \\bad\n)\n",
            sub_generated_canon.display(),
            sub_generated_canon.display(),
        ),
    )
    .unwrap();
    stdout(&difftexr(
        &other_dir,
        &[
            "log",
            "../build/mixed.v2.log",
            "--map",
            "../sub/paper.v2.difftexr-map",
        ],
    ));
    let mixed_rewritten = fs::read_to_string(&mixed_log).unwrap();
    assert!(
        mixed_rewritten.contains(&format!(
            "(sub/paper.v2.tex\nsub/paper.v2.tex:{marked_target}: Undefined control sequence.\nl.{marked_target} \\otherbad\n)"
        )),
        "unrelated sub/paper.v2.tex in current directory was wrongly translated:\n{mixed_rewritten}"
    );
    assert!(mixed_rewritten.contains(&expected_err), "{mixed_rewritten}");

    // Rerunning the same `difftexr -o` command when nothing changed leaves
    // `paper.v2.tex` and `paper.v2.difftexr-map` untouched, so a build tool
    // that skips recompiling keeps a valid log that `difftexr log` accepts.
    let older = std::time::SystemTime::now() - std::time::Duration::from_secs(10);
    let set_mtime = |path: &Path, time: std::time::SystemTime| {
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    };
    let tex_path = dir.0.join("paper.v2.tex");
    let map_path = dir.0.join("paper.v2.difftexr-map");
    let rerun_log = dir.0.join("rerun.log");
    fs::write(&rerun_log, &raw_log).unwrap();
    set_mtime(&tex_path, older);
    set_mtime(&map_path, older);
    set_mtime(&rerun_log, older);
    stdout(&difftexr(
        &dir.0,
        &[
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "paper.v2.tex",
        ],
    ));
    assert_eq!(fs::metadata(&tex_path).unwrap().modified().unwrap(), older);
    assert_eq!(fs::metadata(&map_path).unwrap().modified().unwrap(), older);
    stdout(&difftexr(
        &dir.0,
        &["log", "rerun.log", "--map", "paper.v2.difftexr-map"],
    ));

    // When `paper.v2.tex` and its map actually change and become newer than
    // the log by more than two seconds, `difftexr log` refuses the stale log
    // (both fresh and already rewritten).
    dir.write(
        "new/ch/intro.tex",
        "New one.\n\nNew two.\n\nTarget chapter line.\n\nExtra line.\n",
    );
    stdout(&difftexr(
        &dir.0,
        &[
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "paper.v2.tex",
        ],
    ));
    let stale_fresh = dir.0.join("stale.log");
    fs::write(&stale_fresh, &raw_log).unwrap();
    set_mtime(&stale_fresh, older);
    let refused_stale = difftexr(
        &dir.0,
        &["log", "stale.log", "--map", "paper.v2.difftexr-map"],
    );
    assert!(!refused_stale.status.success());
    let stale_msg = String::from_utf8_lossy(&refused_stale.stderr);
    assert!(stale_msg.contains("newer than"), "{stale_msg}");
    assert_eq!(fs::read(&stale_fresh).unwrap(), raw_log);

    set_mtime(&log_path, older);
    let refused_rewritten_stale = difftexr(&dir.0, &["log", "paper.v2.log"]);
    assert!(!refused_rewritten_stale.status.success());
    let rewritten_stale_msg = String::from_utf8_lossy(&refused_rewritten_stale.stderr);
    assert!(
        rewritten_stale_msg.contains("newer than"),
        "{rewritten_stale_msg}"
    );

    // `difftexr log` refuses a log file that belongs to another document.
    dir.write("other.log", "(./other.tex\n! Bad.\nl.1 \\bad\n)\n");
    let refused = difftexr(
        &dir.0,
        &["log", "other.log", "--map", "paper.v2.difftexr-map"],
    );
    assert!(!refused.status.success());
    let err_msg = String::from_utf8_lossy(&refused.stderr);
    assert!(err_msg.contains("paper.v2.tex"), "{err_msg}");
}

fn run_pdflatex(dir: &Path, args: &[&str]) -> bool {
    match Command::new("pdflatex")
        .current_dir(dir)
        .args(args)
        .output()
    {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => panic!("failed to start pdflatex: {error}"),
    }
}

#[test]
fn log_subcommand_translates_real_pdflatex_errors_with_and_without_flatten() {
    let dir = TempDir::new();
    // Skip cleanly in environments without TeX Live, such as the Rust-only Nix package check.
    if !run_pdflatex(&dir.0, &["--version"]) {
        return;
    }

    // First test without `--flatten`, using a single-file diff with deleted
    // paragraphs and an untouched `\input` file.
    let single = TempDir::new();
    single.write(
        "extra.tex",
        "First extra line.\nExtra \\ref{missing-extra}.\n",
    );
    single.write(
        "old.tex",
        "\\documentclass{article}\n\
         \\begin{document}\n\
         Removed one.\n\n\
         Removed two.\n\n\
         Removed three.\n\n\
         Kept text.\n\n\
         \\input{extra}\n\
         \\end{document}\n",
    );
    single.write(
        "new.tex",
        "\\documentclass{article}\n\
         \\begin{document}\n\
         Kept text with \\ref{missing-single}.\n\n\
         \\input{extra}\n\n\
         Error here \\badrootcmd.\n\
         \\end{document}\n",
    );
    stdout(&difftexr(
        &single.0,
        &["--style", "cfont", "old.tex", "new.tex", "-o", "diff.tex"],
    ));
    let single_diff = fs::read_to_string(single.0.join("diff.tex")).unwrap();
    let marked_single_err = single_diff
        .lines()
        .position(|l| l.contains("\\badrootcmd"))
        .unwrap()
        + 1;
    assert_ne!(marked_single_err, 7);
    let new_canon = canonical_tex_path(single.0.join("new.tex"));

    assert!(run_pdflatex(
        &single.0,
        &["-interaction=nonstopmode", "diff.tex"]
    ));
    let raw_single_log = fs::read_to_string(single.0.join("diff.log")).unwrap();
    assert!(
        raw_single_log.contains(&format!("l.{marked_single_err} ")),
        "{raw_single_log}"
    );
    stdout(&difftexr(&single.0, &["log", "diff.log"]));
    let rewritten_single = fs::read_to_string(single.0.join("diff.log")).unwrap();
    assert!(
        rewritten_single.contains(&format!("({}", new_canon)),
        "{rewritten_single}"
    );
    assert!(
        rewritten_single
            .contains("Reference `missing-single' on page 1 undefined on input line 3."),
        "{rewritten_single}"
    );
    // `extra.tex` was not flattened into `diff.tex`, so its marker and line number stay unchanged.
    assert!(
        rewritten_single.contains("(./extra.tex"),
        "{rewritten_single}"
    );
    assert!(
        rewritten_single.contains("Reference `missing-extra' on page 1 undefined on input line 2."),
        "{rewritten_single}"
    );
    assert!(rewritten_single.contains("\nl.7 "), "{rewritten_single}");
    let single_bytes = fs::read(single.0.join("diff.log")).unwrap();
    stdout(&difftexr(&single.0, &["log", "diff.log"]));
    assert_eq!(single_bytes, fs::read(single.0.join("diff.log")).unwrap());

    assert!(run_pdflatex(
        &single.0,
        &["-file-line-error", "-interaction=nonstopmode", "diff.tex"]
    ));
    stdout(&difftexr(&single.0, &["log", "diff.log"]));
    let rewritten_single_fle = fs::read_to_string(single.0.join("diff.log")).unwrap();
    assert!(
        rewritten_single_fle.contains(&format!("{}:7: Undefined control sequence.", new_canon)),
        "{rewritten_single_fle}"
    );
    assert!(
        rewritten_single_fle.contains("\nl.7 "),
        "{rewritten_single_fle}"
    );

    // Next test with `--flatten`, putting an error and a warning in an
    // included chapter followed by a warning in main.tex.
    let flat = TempDir::new();
    let flat_main_old = "\\documentclass{article}\n\
                         \\begin{document}\n\
                         Old lead.\n\n\
                         \\input{ch/intro}\n\n\
                         Closing words.\n\
                         \\end{document}\n";
    let flat_main_new = "\\documentclass{article}\n\
                         \\begin{document}\n\
                         New lead.\n\n\
                         \\input{ch/intro}\n\n\
                         Closing \\ref{missing-main}.\n\
                         \\end{document}\n";
    flat.write("old/main.tex", flat_main_old);
    flat.write(
        "old/ch/intro.tex",
        "Removed chapter one.\n\nRemoved chapter two.\n\nChapter stayed.\n",
    );
    flat.write("new/main.tex", flat_main_new);
    flat.write(
        "new/ch/intro.tex",
        "Chapter stayed.\n\nChapter ref \\ref{missing-ch}.\n\nChapter error \\badchaptercmd.\n",
    );
    stdout(&difftexr(
        &flat.0,
        &[
            "--style",
            "cfont",
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "diff.tex",
        ],
    ));

    let main_canon = canonical_tex_path(flat.0.join("new/main.tex"));
    let intro_canon = canonical_tex_path(flat.0.join("new/ch/intro.tex"));

    // Without `-file-line-error`, log readers find the file from `(file ...)`.
    assert!(run_pdflatex(
        &flat.0,
        &["-interaction=nonstopmode", "diff.tex"]
    ));
    stdout(&difftexr(&flat.0, &["log", "diff.log"]));
    let flat_log = fs::read_to_string(flat.0.join("diff.log"))
        .unwrap()
        .replace("\r\n", "\n");
    let open_main = flat_log
        .find(&format!("({}", main_canon))
        .expect("opens main.tex");
    let open_intro = flat_log
        .find(&format!("\n({}\n", intro_canon))
        .expect("opens ch/intro.tex");
    let ch_warn = flat_log
        .find("Reference `missing-ch' on page 1 undefined on input line 3.")
        .expect("translates chapter warning to line 3");
    let ch_err = flat_log
        .find("\nl.5 ")
        .expect("translates chapter error to l.5");
    let main_warn = flat_log
        .find("Reference `missing-main' on page 1 undefined on input line 7.")
        .expect("translates main warning to line 7");
    assert!(
        open_main < open_intro && open_intro < ch_warn && ch_warn < ch_err && ch_err < main_warn
    );
    assert!(
        flat_log[ch_err..main_warn].contains("\n)\n"),
        "virtual chapter file must close before main.tex warning:\n{flat_log}"
    );
    assert_eq!(
        flat_log.bytes().filter(|&b| b == b'(').count(),
        flat_log.bytes().filter(|&b| b == b')').count(),
        "parentheses became unbalanced in:\n{flat_log}"
    );

    // With `-file-line-error`, the error header names `new/ch/intro.tex:5:` directly.
    assert!(run_pdflatex(
        &flat.0,
        &["-file-line-error", "-interaction=nonstopmode", "diff.tex"]
    ));
    stdout(&difftexr(&flat.0, &["log", "diff.log"]));
    let flat_fle = fs::read_to_string(flat.0.join("diff.log")).unwrap();
    assert!(
        flat_fle.contains(&format!("{}:5: Undefined control sequence.", intro_canon)),
        "{flat_fle}"
    );
    assert!(flat_fle.contains("\nl.5 "), "{flat_fle}");
    assert!(
        flat_fle.contains("Reference `missing-main' on page 1 undefined on input line 7."),
        "{flat_fle}"
    );
    assert_eq!(
        flat_fle.bytes().filter(|&b| b == b'(').count(),
        flat_fle.bytes().filter(|&b| b == b')').count(),
        "parentheses became unbalanced in:\n{flat_fle}"
    );

    // Real `pdflatex -output-directory=build sub/diff.tex` from the project
    // root followed by `difftexr log` from another directory also translates
    // the subpath in the log.
    fs::create_dir_all(flat.0.join("sub")).unwrap();
    fs::create_dir_all(flat.0.join("build")).unwrap();
    let elsewhere = flat.0.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    stdout(&difftexr(
        &flat.0,
        &[
            "--style",
            "cfont",
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "sub/diff.tex",
        ],
    ));
    assert!(run_pdflatex(
        &flat.0,
        &[
            "-file-line-error",
            "-interaction=nonstopmode",
            "-output-directory=build",
            "sub/diff.tex",
        ]
    ));
    stdout(&difftexr(
        &elsewhere,
        &[
            "log",
            "../build/diff.log",
            "--map",
            "../sub/diff.difftexr-map",
        ],
    ));
    let sub_fle = fs::read_to_string(flat.0.join("build/diff.log")).unwrap();
    assert!(
        sub_fle.contains(&format!("{}:5: Undefined control sequence.", intro_canon)),
        "{sub_fle}"
    );
}

#[test]
fn watch_and_output_update_both_files_when_an_included_file_is_renamed() {
    let dir = TempDir::new();
    dir.write("old/main.tex", MAIN);
    dir.write("old/ch/intro.tex", "Old words.\n");
    dir.write("new/main.tex", MAIN);
    dir.write("new/ch/intro.tex", "New words.\n");

    let output = dir.0.join("diff.tex");
    let map_file = dir.0.join("diff.difftexr-map");
    let older = std::time::SystemTime::now() - std::time::Duration::from_secs(10);
    let set_mtime = |path: &Path, time: std::time::SystemTime| {
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    };

    let mut child = Command::new(env!("CARGO_BIN_EXE_difftexr"))
        .current_dir(&dir.0)
        .args([
            "--watch",
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "diff.tex",
        ])
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();

    let read_tex = || fs::read_to_string(&output).unwrap_or_default();
    let read_map = || fs::read_to_string(&map_file).unwrap_or_default();
    let first =
        wait_for(|| read_tex().contains("\\DIFadd{New }") && read_map().contains("intro.tex"));
    assert!(first, "watch did not write the initial output and map");

    let initial_bytes = fs::read(&output).unwrap();
    set_mtime(&output, older);
    set_mtime(&map_file, older);
    #[cfg(unix)]
    let ino_before = {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(&output).unwrap().ino()
    };

    // Rename the included chapter and update `\input` without changing its
    // contents, so the flattened `diff.tex` bytes stay identical while the
    // line map points at the new file name.
    fs::rename(
        dir.0.join("new/ch/intro.tex"),
        dir.0.join("new/ch/renamed.tex"),
    )
    .unwrap();
    dir.write(
        "new/main.tex",
        &MAIN.replace("\\input{ch/intro}", "\\input{ch/renamed}"),
    );

    let updated = wait_for(|| read_map().contains("renamed.tex"));
    child.kill().unwrap();
    child.wait().unwrap();

    assert!(updated, "watch did not update the map: {}", read_map());
    assert_eq!(fs::read(&output).unwrap(), initial_bytes);
    assert!(
        fs::metadata(&output).unwrap().modified().unwrap() > older,
        "diff.tex did not get a new modification time when the map changed"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_ne!(
            fs::metadata(&output).unwrap().ino(),
            ino_before,
            "diff.tex was not rewritten when the map changed"
        );
    }

    // One-shot `difftexr -o` behaves the same way when only the map changes.
    set_mtime(&output, older);
    set_mtime(&map_file, older);
    fs::rename(
        dir.0.join("new/ch/renamed.tex"),
        dir.0.join("new/ch/third.tex"),
    )
    .unwrap();
    dir.write(
        "new/main.tex",
        &MAIN.replace("\\input{ch/intro}", "\\input{ch/third}"),
    );
    stdout(&difftexr(
        &dir.0,
        &[
            "--flatten",
            "old/main.tex",
            "new/main.tex",
            "-o",
            "diff.tex",
        ],
    ));
    assert_eq!(fs::read(&output).unwrap(), initial_bytes);
    assert!(read_map().contains("third.tex"));
    assert!(fs::metadata(&output).unwrap().modified().unwrap() > older);
    assert!(fs::metadata(&map_file).unwrap().modified().unwrap() > older);
}
