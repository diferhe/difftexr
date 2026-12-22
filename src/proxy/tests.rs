use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::project::{FileError, MemoryFiles};

/// A directory with the new version, removed when the test ends.
struct Project {
    dir: PathBuf,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("difftexr-proxy-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (name, text) in files {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        Self {
            dir: canonical_for_wire(dir),
        }
    }

    fn path(&self, name: &str) -> String {
        String::from_utf8_lossy(&path_for_tex(&self.dir.join(name))).into_owned()
    }

    fn session(&self, old: &[(&str, &str)]) -> Session {
        self.session_at("main.tex", old)
    }

    /// A session whose root document is `root`, relative to the project.
    fn session_at(&self, root: &str, old: &[(&str, &str)]) -> Session {
        Session::new(
            &self.dir.join(root),
            Box::new(MemoryFiles::from_slice(old)),
            Options::default(),
            Format::Sexp,
        )
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn sexp(line: &str) -> Value {
    wire::parse(line, Format::Sexp).unwrap()
}

/// Returns the text of the `open` message for `name` among `messages`.
fn opened<'m>(messages: &'m [Message], name: &str) -> Option<&'m str> {
    messages.iter().find_map(|message| match message {
        Message::ToTexpresso(value) if value.verb() == Some("open") => {
            let args = value.args();
            (args[0].as_str()? == name).then(|| args[1].as_str())?
        }
        _ => None,
    })
}

const MAIN: &str =
    "\\documentclass{article}\n\\begin{document}\nOld words.\n\\input{ch}\n\\end{document}\n";

#[test]
fn starts_by_sending_marked_up_files() {
    let project = Project::new(&[
        ("main.tex", &MAIN.replace("Old", "New")),
        ("ch.tex", "Chapter text.\n"),
    ]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "Chapter.\n")]);
    let messages = session.start();

    let main = opened(&messages, &project.path("main.tex")).unwrap();
    assert!(main.contains("\\DIFdel{Old }"), "{main}");
    assert!(main.contains("\\DIFadd{New }"), "{main}");
    // The included file is marked up as a fragment, without a preamble.
    let chapter = opened(&messages, &project.path("ch.tex")).unwrap();
    assert!(chapter.contains("\\DIFadd{ text}"), "{chapter}");
    assert!(!chapter.contains("PREAMBLE"), "{chapter}");
}

/// An old version that fails to read `broken`, as git does when the
/// repository is damaged, and reads everything else from `files`.
struct FailingFiles {
    files: MemoryFiles,
    broken: PathBuf,
}

impl Files for FailingFiles {
    fn read(&self, path: &Path) -> io::Result<String> {
        if path == self.broken {
            Err(io::Error::other("git failed"))
        } else {
            self.files.read(path)
        }
    }

    fn open_binary(&self, path: &Path) -> Result<Box<dyn std::io::Read + '_>, FileError> {
        self.files.open_binary(path)
    }
}

#[test]
fn reports_an_old_version_that_cannot_be_read_instead_of_taking_it_as_absent() {
    let project = Project::new(&[
        ("main.tex", &MAIN.replace("Old", "New")),
        ("ch.tex", "Chapter text.\n"),
        ("new.tex", "Brand new.\n"),
    ]);
    let old = FailingFiles {
        files: MemoryFiles::from_slice(&[("main.tex", MAIN)]),
        broken: PathBuf::from("ch.tex"),
    };
    let mut session = Session::new(
        &project.dir.join("main.tex"),
        Box::new(old),
        Options::default(),
        Format::Sexp,
    );
    let messages = session.start();

    // The file whose old version cannot be read is shown without changes,
    // not as added, and the user is told why.
    let chapter = opened(&messages, &project.path("ch.tex")).unwrap();
    assert!(!chapter.contains("\\DIFadd"), "{chapter}");
    assert!(chapter.contains("Chapter text."), "{chapter}");
    let warnings = session.take_warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("ch.tex"), "{warnings:?}");
    assert!(warnings[0].contains("git failed"), "{warnings:?}");
    // The other files are still compared.
    let main = opened(&messages, &project.path("main.tex")).unwrap();
    assert!(main.contains("\\DIFadd{New }"), "{main}");

    // A file that the old version lacks still shows as added, without a
    // warning.
    let texpresso_read = sexp(&format!("(input-file 0 \"{}\")", project.path("new.tex")));
    session.handle_texpresso(texpresso_read);
    let messages = session.flush();
    let added = opened(&messages, &project.path("new.tex")).unwrap();
    assert!(added.contains("\\DIFadd"), "{added}");
    assert!(session.take_warnings().is_empty());

    // The same problem is reported once, not after every comparison. A
    // rescan compares the files on the disk again.
    let messages = session.handle_editor(sexp("(rescan)"));
    assert!(opened(&messages, &project.path("ch.tex")).is_some());
    assert!(session.take_warnings().is_empty());
}

#[test]
fn marks_up_what_the_editor_types() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();

    let name = project.path("main.tex");
    let open = Value::message(
        "open",
        vec![Value::Str(name.clone()), Value::Str(MAIN.to_owned())],
        Format::Sexp,
    );
    assert!(session.handle_editor(open).is_empty());
    // Line 2, column 4 is after "Old ": insert "fresh ".
    let edit = format!("(change-range \"{name}\" 2 4 2 4 \"fresh \")");
    assert!(session.handle_editor(sexp(&edit)).is_empty());
    let messages = session.flush();
    let text = opened(&messages, &name).unwrap();
    assert!(text.contains("\\DIFadd{fresh }"), "{text}");
}

#[test]
fn translates_synctex_lines_in_both_directions() {
    let new_main = MAIN.replace("Old words.\n", "Old words.\n\nAn added paragraph.\n");
    let project = Project::new(&[("main.tex", &new_main), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let messages = session.start();
    let name = project.path("main.tex");
    let marked = opened(&messages, &name).unwrap();
    let marked_line = marked
        .lines()
        .position(|l| l.contains("added paragraph"))
        .unwrap()
        + 1;

    // A click in the PDF on the added paragraph leads to line 5 of main.tex.
    let click = Value::message(
        "synctex",
        vec![
            Value::Str(name.clone()),
            Value::Int(marked_line as i64),
            Value::Int(3),
        ],
        Format::Sexp,
    );
    let to_editor = session.handle_texpresso(click);
    assert_eq!(
        to_editor,
        vec![Message::ToEditor(sexp(&format!(
            "(synctex \"{name}\" 5 -1)"
        )))]
    );

    // Forward search from line 5 leads to the marked-up line.
    let forward = sexp(&format!("(synctex-forward \"{name}\" 5)"));
    assert_eq!(
        session.handle_editor(forward),
        vec![Message::ToTexpresso(sexp(&format!(
            "(synctex-forward \"{name}\" {marked_line})"
        )))]
    );
}

#[test]
fn closing_a_file_goes_back_to_the_disk_version() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();
    let name = project.path("ch.tex");
    session.handle_editor(sexp(&format!("(open \"{name}\" \"typed\\n\")")));
    let typed = session.flush();
    assert!(opened(&typed, &name).unwrap().contains("\\DIFadd{typed"));

    assert!(
        session
            .handle_editor(sexp(&format!("(close \"{name}\")")))
            .is_empty()
    );
    let closed = session.flush();
    assert_eq!(opened(&closed, &name), Some("x\n"));
}

#[test]
fn passes_other_messages_through() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN)]);
    session.start();
    let theme = sexp("(theme (1.0 1.0 1.0) (0.0 0.0 0.0))");
    assert_eq!(
        session.handle_editor(theme.clone()),
        vec![Message::ToTexpresso(theme)]
    );
    let log = sexp("(append log \"This is XeTeX\")");
    assert_eq!(
        session.handle_texpresso(log.clone()),
        vec![Message::ToEditor(log)]
    );
    // A file outside the document directory that the document does not use
    // is not marked up.
    let other = sexp("(open \"/elsewhere/x.tex\" \"text\")");
    assert_eq!(
        session.handle_editor(other.clone()),
        vec![Message::ToTexpresso(other)]
    );
}

#[test]
fn starts_tracking_files_that_texpresso_reads() {
    let project = Project::new(&[
        ("main.tex", MAIN),
        ("ch.tex", "x\n"),
        ("late.tex", "late text\n"),
    ]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();
    session.handle_texpresso(sexp("(input-file 3 \"late.tex\")"));
    let messages = session.flush();
    let late = opened(&messages, &project.path("late.tex")).unwrap();
    assert!(late.contains("\\DIFadd{late text"), "{late}");
}

#[test]
fn sends_everything_again_after_reset_sync() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();
    session.handle_texpresso(sexp("(reset-sync)"));
    let messages = session.flush();
    assert!(opened(&messages, &project.path("main.tex")).is_some());
    assert!(opened(&messages, &project.path("ch.tex")).is_some());
}

#[test]
fn reads_disk_files_again_on_rescan_and_closes_deleted_ones() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();
    std::fs::write(project.dir.join("ch.tex"), "x changed\n").unwrap();
    // The new marked-up text goes to texpresso before the rescan itself.
    let messages = session.handle_editor(sexp("(rescan)"));
    assert_eq!(
        messages.last(),
        Some(&Message::ToTexpresso(sexp("(rescan)")))
    );
    let chapter = opened(&messages, &project.path("ch.tex")).unwrap();
    assert!(chapter.contains("\\DIFadd{changed"), "{chapter}");

    std::fs::remove_file(project.dir.join("ch.tex")).unwrap();
    let messages = session.handle_editor(sexp("(rescan)"));
    let close = sexp(&format!("(close \"{}\")", project.path("ch.tex")));
    assert!(
        messages.contains(&Message::ToTexpresso(close)),
        "{messages:?}"
    );
}

#[test]
fn sends_absolute_names_for_relative_editor_names() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();
    session.handle_editor(sexp("(open \"ch.tex\" \"y\\n\")"));
    let messages = session.flush();
    assert!(
        opened(&messages, &project.path("ch.tex")).is_some(),
        "{messages:?}"
    );
    assert!(opened(&messages, "ch.tex").is_none());
}

#[test]
fn updates_every_name_that_texpresso_uses_for_a_file() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();
    session.handle_texpresso(sexp("(input-file 2 \"chapters/../ch.tex\")"));
    session.handle_editor(sexp(&format!(
        "(open \"{}\" \"y\\n\")",
        project.path("ch.tex")
    )));
    let messages = session.flush();
    assert!(opened(&messages, &project.path("ch.tex")).is_some());
    assert!(opened(&messages, &project.path("chapters/../ch.tex")).is_some());
}

#[test]
fn tracks_included_files_above_the_document_directory() {
    let main = MAIN.replace("\\input{ch}", "\\input{../shared}");
    let project = Project::new(&[("sub/main.tex", &main), ("shared.tex", "shared new\n")]);
    let mut session = project.session_at("sub/main.tex", &[("main.tex", &main)]);
    let messages = session.start();
    let wire_name = project.path("sub/../shared.tex");
    assert!(opened(&messages, &wire_name).is_some(), "{messages:?}");

    // The editor names the file by its real path.
    session.handle_editor(sexp(&format!(
        "(open \"{}\" \"shared typed\\n\")",
        project.path("shared.tex")
    )));
    let messages = session.flush();
    let shared = opened(&messages, &wire_name).unwrap();
    assert!(shared.contains("\\DIFadd{shared typed"), "{shared}");
}

#[test]
fn finds_files_through_include_directories() {
    let project = Project::new(&[("main.tex", MAIN), ("sources/late.tex", "late\n")]);
    let mut session = project.session(&[("main.tex", MAIN)]);
    session.set_include_dirs(vec![project.dir.join("sources")]);
    session.start();
    session.handle_texpresso(sexp("(input-file 3 \"late.tex\")"));
    let messages = session.flush();
    // texpresso's name for the file gets the marked-up text of the file in
    // the include directory.
    let late = opened(&messages, &project.path("late.tex")).unwrap();
    assert!(late.contains("\\DIFadd{late"), "{late}");
}

#[test]
fn drops_edits_of_files_that_the_editor_has_not_opened() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();
    let edit = sexp(&format!(
        "(change \"{}\" 0 1 \"z\")",
        project.path("ch.tex")
    ));
    assert!(session.handle_editor(edit).is_empty());
    assert!(session.flush().is_empty());
}

#[test]
fn sends_pending_text_before_a_forward_search() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();
    let name = project.path("main.tex");
    session.handle_editor(Value::message(
        "open",
        vec![
            Value::Str(name.clone()),
            Value::Str(MAIN.replace("Old", "New")),
        ],
        Format::Sexp,
    ));
    let messages = session.handle_editor(sexp(&format!("(synctex-forward \"{name}\" 3)")));
    let verbs: Vec<_> = messages
        .iter()
        .map(|m| match m {
            Message::ToTexpresso(v) | Message::ToEditor(v) => v.verb().unwrap().to_owned(),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(verbs, ["open", "synctex-forward"]);
}

#[test]
fn checks_the_number_of_arguments_like_texpresso() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();
    let short = sexp(&format!("(open \"{}\")", project.path("ch.tex")));
    assert_eq!(
        session.handle_editor(short.clone()),
        vec![Message::ToTexpresso(short)]
    );
    assert!(session.flush().is_empty());
}

fn json(line: &str) -> Value {
    wire::parse(line, Format::Json).unwrap()
}

#[test]
fn translates_the_searches_of_the_headless_preview() {
    let new_main = MAIN.replace("Old words.\n", "Old words.\n\nAn added paragraph.\n");
    let project = Project::new(&[("main.tex", &new_main), ("ch.tex", "x\n")]);
    let old = MemoryFiles::from_slice(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = Session::new(
        &project.dir.join("main.tex"),
        Box::new(old),
        Options::default(),
        Format::Json,
    );
    let messages = session.start();
    let name = project.path("main.tex");
    let marked = opened(&messages, &name).unwrap();
    let marked_line = marked
        .lines()
        .position(|l| l.contains("added paragraph"))
        .unwrap()
        + 1;

    let search = json(&format!(
        r#"["preview-search-precise", 7, "{name}", 5, 3, 9, "added"]"#
    ));
    let sent = session.handle_editor(search);
    assert_eq!(
        sent,
        vec![Message::ToTexpresso(json(&format!(
            r#"["preview-search-precise", 7, "{name}", {marked_line}, 3, 0, "added"]"#
        )))]
    );

    let result = json(&format!(
        r#"["preview-inverse-result", 7, 2, 3, 0, {{"file": "{name}", "line": {marked_line}, "column": 4, "word": "added"}}]"#
    ));
    let to_editor = session.handle_texpresso(result);
    assert_eq!(
        to_editor,
        vec![Message::ToEditor(json(&format!(
            r#"["preview-inverse-result", 7, 2, 3, 0, {{"file": "{name}", "line": 5, "column": -1, "word": "added"}}]"#
        )))]
    );
}

#[test]
fn sends_pending_text_before_other_editor_messages() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();
    let name = project.path("ch.tex");
    session.handle_editor(sexp(&format!("(open \"{name}\" \"y\\n\")")));
    let messages = session.handle_editor(sexp("(preview-barrier 4)"));
    assert!(opened(&messages, &name).is_some());
    assert_eq!(
        messages.last(),
        Some(&Message::ToTexpresso(sexp("(preview-barrier 4)")))
    );
}

#[test]
fn prepares_edits_at_the_start_of_the_marked_up_line() {
    let new_main = MAIN.replace("Old words.\n", "Old words.\n\nAn added paragraph.\n");
    let project = Project::new(&[("main.tex", &new_main), ("ch.tex", "x\n")]);
    let mut session = Session::new(
        &project.dir.join("main.tex"),
        Box::new(MemoryFiles::from_slice(&[
            ("main.tex", MAIN),
            ("ch.tex", "x\n"),
        ])),
        Options::default(),
        Format::Json,
    );
    session.start();
    let name = project.path("main.tex");
    let open = Value::List(vec![
        Value::Str("open".into()),
        Value::Str(name.clone()),
        Value::Str(new_main.clone()),
    ]);
    session.handle_editor(open);
    let messages = session.flush();
    let marked = opened(&messages, &name).unwrap();

    // An edit inside the added paragraph prepares from the start of a
    // marked-up line after the unchanged text and before the paragraph.
    let offset = new_main.find("added paragraph").unwrap();
    let sent = session.handle_editor(json(&format!(
        r#"["preview-prepare", 3, "{name}", {offset}, 1, 2]"#
    )));
    let [Message::ToTexpresso(message)] = sent.as_slice() else {
        panic!("unexpected messages: {sent:?}");
    };
    let args = message.args();
    assert_eq!(args[1].as_str(), Some(name.as_str()));
    let start = args[2].as_int().unwrap() as usize;
    assert!(start == 0 || marked.as_bytes()[start - 1] == b'\n');
    assert!(start > marked.find("Old words").unwrap());
    assert!(start <= marked.find("added paragraph").unwrap());
}

#[test]
fn maps_the_figures_in_image_headers_to_the_editor_text() {
    let new_main = MAIN.replace("Old words.\n", "Old words.\n\nAn added paragraph.\n");
    let project = Project::new(&[("main.tex", &new_main), ("ch.tex", "x\n")]);
    let mut session = Session::new(
        &project.dir.join("main.tex"),
        Box::new(MemoryFiles::from_slice(&[
            ("main.tex", MAIN),
            ("ch.tex", "x\n"),
        ])),
        Options::default(),
        Format::Json,
    );
    let messages = session.start();
    let name = project.path("main.tex");
    let marked = opened(&messages, &name).unwrap();
    let marked_line = marked
        .lines()
        .position(|l| l.contains("added paragraph"))
        .unwrap()
        + 1;

    let header = json(&format!(
        r#"["preview-image", {{"byteLength": 3, "annotations": {{"links": [], "figures": [
            {{"bounds": [1.5, 2, 3, 4], "file": "{name}", "line": {marked_line}, "endLine": {end}}},
            {{"bounds": [0, 0, 1, 1], "file": "/elsewhere/pic.tex", "line": 7, "endLine": 9}}
        ]}}}}]"#,
        end = marked_line + 1
    ));
    let expected = json(&format!(
        r#"["preview-image", {{"byteLength": 3, "annotations": {{"links": [], "figures": [
            {{"bounds": [1.5, 2, 3, 4], "file": "{name}", "line": 5, "endLine": 6}},
            {{"bounds": [0, 0, 1, 1], "file": "/elsewhere/pic.tex", "line": 7, "endLine": 9}}
        ]}}}}]"#
    ));
    assert_eq!(session.image_header(header), expected);
}

#[test]
fn included_files_know_the_text_macros_of_the_root() {
    let main = MAIN.replace(
        "\\begin{document}",
        "\\newcommand{\\red}[1]{\\textcolor{red}{#1}}\n\\begin{document}",
    );
    let project = Project::new(&[("main.tex", &main), ("ch.tex", "x \\red{new}\n")]);
    let mut session = project.session(&[("main.tex", &main), ("ch.tex", "x\n")]);
    let messages = session.start();
    let chapter = opened(&messages, &project.path("ch.tex")).unwrap();
    assert!(chapter.contains("\\red{\\DIFadd{new}}"), "{chapter}");
}

#[test]
fn included_files_pick_up_external_edits_to_an_unopened_root() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();

    let updated_main = MAIN.replace(
        "\\begin{document}",
        "\\newcommand{\\red}[1]{\\textcolor{red}{#1}}\n\\begin{document}",
    );
    std::fs::write(project.dir.join("main.tex"), &updated_main).unwrap();

    let chapter_name = project.path("ch.tex");
    session.handle_editor(sexp(&format!(
        "(open \"{chapter_name}\" \"x \\\\red{{new}}\\n\")"
    )));
    let messages = session.flush();
    let chapter = opened(&messages, &chapter_name).unwrap();
    assert!(chapter.contains("\\red{\\DIFadd{new}}"), "{chapter}");
}

#[test]
fn expired_budget_flushes_multiple_files_and_keeps_synctex_lines_valid() {
    let middle = (0..100)
        .map(|i| format!("Same {i}.\n\n"))
        .collect::<String>();
    let old_main = format!(
        "\\documentclass{{article}}\n\\begin{{document}}\nOld lead.\n\n{middle}\\input{{ch}}\n\\end{{document}}\n"
    );
    let new_main = format!(
        "\\documentclass{{article}}\n\\begin{{document}}\nNew lead.\n\n{middle}Added tail.\n\\input{{ch}}\n\\end{{document}}\n"
    );
    let old_ch = format!("Old start.\n\n{middle}Old end.\n");
    let new_ch = format!("New start.\n\n{middle}New end.\n");

    let project = Project::new(&[("main.tex", &new_main), ("ch.tex", &new_ch)]);
    let mut session = project.session(&[("main.tex", &old_main), ("ch.tex", &old_ch)]);
    session.start();

    session.handle_texpresso(sexp("(reset-sync)"));
    let messages = session.flush_with_budget(Budget::expired());
    let main_name = project.path("main.tex");
    let ch_name = project.path("ch.tex");
    let marked_main = opened(&messages, &main_name).unwrap();
    let marked_ch = opened(&messages, &ch_name).unwrap();
    // Under an expired budget, the unchanged middle paragraphs are not paired.
    assert!(marked_main.contains("\\DIFadd{Same 50.}"), "{marked_main}");
    assert!(marked_ch.contains("\\DIFadd{Same 50.}"), "{marked_ch}");

    // Translating SyncTeX lines stays valid on both files after a coarse flush.
    let expected_main_line = new_main
        .lines()
        .position(|l| l.contains("Added tail."))
        .unwrap()
        + 1;
    let marked_main_line = marked_main
        .lines()
        .position(|l| l.contains("Added tail."))
        .unwrap()
        + 1;
    let click = Value::message(
        "synctex",
        vec![
            Value::Str(main_name.clone()),
            Value::Int(marked_main_line as i64),
            Value::Int(1),
        ],
        Format::Sexp,
    );
    assert_eq!(
        session.handle_texpresso(click),
        vec![Message::ToEditor(sexp(&format!(
            "(synctex \"{main_name}\" {expected_main_line} -1)"
        )))]
    );

    let expected_ch_line = new_ch.lines().position(|l| l.contains("New end.")).unwrap() + 1;
    let marked_ch_line = marked_ch
        .lines()
        .position(|l| l.contains("New end."))
        .unwrap()
        + 1;
    let ch_click = Value::message(
        "synctex",
        vec![
            Value::Str(ch_name.clone()),
            Value::Int(marked_ch_line as i64),
            Value::Int(1),
        ],
        Format::Sexp,
    );
    assert_eq!(
        session.handle_texpresso(ch_click),
        vec![Message::ToEditor(sexp(&format!(
            "(synctex \"{ch_name}\" {expected_ch_line} -1)"
        )))]
    );
}

/// Applies `append` and `truncate` messages sent to the editor for one
/// channel, checking that every offset is in bounds and, in JSON mode, on a
/// UTF-8 character boundary.
#[derive(Debug, Default)]
struct EditorStream {
    bytes: Vec<u8>,
}

impl EditorStream {
    fn text(&self) -> &str {
        std::str::from_utf8(&self.bytes).expect("valid UTF-8 editor stream")
    }

    fn apply(&mut self, channel: &str, messages: &[Message]) {
        self.apply_format(channel, Format::Sexp, messages);
    }

    /// Serialises each outgoing message in `format`, parses it back as the
    /// editor would, and applies it to `self.bytes`.
    fn apply_format(&mut self, channel: &str, format: Format, messages: &[Message]) {
        for message in messages {
            let Message::ToEditor(raw_value) = message else {
                panic!("expected ToEditor message, got {message:?}");
            };
            let printed = wire::print(raw_value, format);
            let value = wire::parse(&printed, format).expect("valid wire message");
            let args = value.args();
            let matches_channel = match args.first() {
                Some(Value::Symbol(name) | Value::Str(name)) => name == channel,
                _ => false,
            };
            if !matches_channel {
                continue;
            }
            match value.verb() {
                Some("append") => match format {
                    Format::Sexp => {
                        let added = args[1].as_bytes().expect("append bytes");
                        self.bytes.extend_from_slice(added);
                    }
                    Format::Json => {
                        let added = args[1].as_str().expect("JSON append text");
                        self.bytes.extend_from_slice(added.as_bytes());
                    }
                },
                Some("truncate") => {
                    let size = args[1].as_int().expect("truncate size");
                    let size = usize::try_from(size).expect("non-negative truncate size");
                    assert!(
                        size <= self.bytes.len(),
                        "truncate {size} exceeds editor length {} ({:?})",
                        self.bytes.len(),
                        self.bytes
                    );
                    if format == Format::Json {
                        let text = std::str::from_utf8(&self.bytes).expect("JSON stream is UTF-8");
                        assert!(
                            text.is_char_boundary(size),
                            "truncate {size} splits UTF-8 character in {text:?}"
                        );
                    }
                    self.bytes.truncate(size);
                }
                other => panic!("unexpected stream verb {other:?}"),
            }
        }
    }
}

fn append_msg(channel: &str, text: &str, format: Format) -> Value {
    let target = match format {
        Format::Sexp => Value::Symbol(channel.to_owned()),
        Format::Json => Value::Str(channel.to_owned()),
    };
    Value::message("append", vec![target, Value::Str(text.to_owned())], format)
}

fn truncate_msg(channel: &str, size: usize, format: Format) -> Value {
    let target = match format {
        Format::Sexp => Value::Symbol(channel.to_owned()),
        Format::Json => Value::Str(channel.to_owned()),
    };
    Value::message("truncate", vec![target, Value::Int(size as i64)], format)
}

#[test]
fn translates_file_line_errors_and_l_lines_across_path_forms() {
    let new_main = MAIN.replace("Old words.\n", "Old words.\n\nAn added paragraph.\n");
    let old_ch = "Line one.\n\nLine two.\n\nLine three.\n";
    let new_ch = "Changed one.\n\nChanged two.\n\nTarget chapter line.\n";
    let project = Project::new(&[
        (
            "sub/main.tex",
            &new_main.replace("\\input{ch}", "\\input{ch}\n\\input{../shared}"),
        ),
        ("sub/ch.tex", new_ch),
        ("shared.tex", "Shared first.\n\nShared target.\n"),
        ("extra/late.tex", "Late first.\n\nLate target.\n"),
    ]);
    let mut session = project.session_at(
        "sub/main.tex",
        &[
            (
                "main.tex",
                &MAIN.replace("\\input{ch}", "\\input{ch}\n\\input{../shared}"),
            ),
            ("ch.tex", old_ch),
            ("../shared.tex", "Old shared.\n\nShared target.\n"),
            ("extra/late.tex", "Old late.\n\nLate target.\n"),
        ],
    );
    session.set_include_dirs(vec![project.dir.join("extra")]);
    let mut started = session.start();
    session.handle_texpresso(sexp("(input-file 3 \"late.tex\")"));
    started.extend(session.flush());

    let main_wire = project.path("sub/main.tex");
    let ch_wire = project.path("sub/ch.tex");
    let shared_wire = project.path("sub/../shared.tex");
    let late_wire = project.path("sub/late.tex");

    let line_of = |wire: &str, needle: &str| {
        opened(&started, wire)
            .unwrap()
            .lines()
            .position(|l| l.contains(needle))
            .unwrap()
            + 1
    };
    let marked_main = line_of(&main_wire, "added paragraph");
    let marked_ch = line_of(&ch_wire, "Target chapter line");
    let marked_shared = line_of(&shared_wire, "Shared target");
    let marked_late = line_of(&late_wire, "Late target");
    assert!(marked_main > 5);

    // Relative `./main.tex`, absolute wire path, `chapters/../ch.tex`,
    // `../shared.tex` above the root directory, and `late.tex` found via `-I`.
    let raw_out = format!(
        "./main.tex:{marked_main}: Undefined control sequence.\n\
         l.{marked_main} \\bad\n\
         {main_wire}:{marked_main}: Missing $ inserted.\n\
         chapters/../ch.tex:{marked_ch}: Undefined control sequence.\n\
         l.{marked_ch} \\badch\n\
         ../shared.tex:{marked_shared}: Extra alignment tab.\n\
         l.{marked_shared} & x\n\
         late.tex:{marked_late}: Bad math.\n\
         l.{marked_late} $x\n"
    );
    let expected_out = format!(
        "./main.tex:5: Undefined control sequence.\n\
         l.5 \\bad\n\
         {main_wire}:5: Missing $ inserted.\n\
         chapters/../ch.tex:5: Undefined control sequence.\n\
         l.5 \\badch\n\
         ../shared.tex:3: Extra alignment tab.\n\
         l.3 & x\n\
         late.tex:3: Bad math.\n\
         l.3 $x\n"
    );

    let mut out_view = EditorStream::default();
    let out_msgs = session.handle_texpresso(append_msg("out", &raw_out, Format::Sexp));
    out_view.apply("out", &out_msgs);
    assert_eq!(out_view.text(), expected_out);

    // `log` is tracked independently of `out`.
    let raw_log = format!("./ch.tex:{marked_ch}: Package foo Error.\nl.{marked_ch} \\foo\n");
    let mut log_view = EditorStream::default();
    let log_msgs = session.handle_texpresso(append_msg("log", &raw_log, Format::Sexp));
    log_view.apply("log", &log_msgs);
    assert_eq!(
        log_view.text(),
        "./ch.tex:5: Package foo Error.\nl.5 \\foo\n"
    );
}

#[test]
fn leaves_untracked_files_and_uncertain_line_numbers_unchanged() {
    let new_main = MAIN.replace("Old words.\n", "Old words.\n\nAn added paragraph.\n");
    let project = Project::new(&[("main.tex", &new_main), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let started = session.start();
    let main_wire = project.path("main.tex");
    let marked_main = opened(&started, &main_wire)
        .unwrap()
        .lines()
        .position(|l| l.contains("added paragraph"))
        .unwrap()
        + 1;

    // Before any file is known, `l.<n>` and `on input line <n>` stay as they are.
    let unknown = format!(
        "LaTeX Warning: Reference `a' on page 42 undefined on input line {marked_main}.\n\
         l.{marked_main} \\bad\n"
    );
    let mut view = EditorStream::default();
    let msgs = session.handle_texpresso(append_msg("out", &unknown, Format::Sexp));
    view.apply("out", &msgs);
    assert_eq!(view.text(), unknown);

    // Inside `(./main.tex`, an error named for an untracked `.sty` or an
    // untracked `.tex` outside the project leaves both `file:line:` and its
    // following `l.<n>` line unchanged, while `on page 42` in a warning for
    // `main.tex` is never touched.
    let mixed = format!(
        "(./main.tex\n\
         /nix/store/abc-texlive/tex/latex/foo.sty:{marked_main}: Undefined control sequence.\n\
         l.{marked_main} \\pkgmacro\n\
         /elsewhere/other.tex:{marked_main}: Undefined control sequence.\n\
         l.{marked_main} \\othermacro\n\
         (/nix/store/abc-texlive/tex/latex/bar.sty\n\
         Package bar Warning: Something on input line {marked_main}.\n\
         )\n\
         LaTeX Warning: Reference `sec:a' on page 42 undefined on input line {marked_main}.\n\
         )\n"
    );
    let expected = format!(
        "(./main.tex\n\
         /nix/store/abc-texlive/tex/latex/foo.sty:{marked_main}: Undefined control sequence.\n\
         l.{marked_main} \\pkgmacro\n\
         /elsewhere/other.tex:{marked_main}: Undefined control sequence.\n\
         l.{marked_main} \\othermacro\n\
         (/nix/store/abc-texlive/tex/latex/bar.sty\n\
         Package bar Warning: Something on input line {marked_main}.\n\
         )\n\
         LaTeX Warning: Reference `sec:a' on page 42 undefined on input line 5.\n\
         )\n"
    );
    view.bytes.clear();
    let reset = session.handle_texpresso(truncate_msg("out", 0, Format::Sexp));
    assert_eq!(reset, vec![Message::ToEditor(sexp("(truncate out 0)"))]);
    let msgs = session.handle_texpresso(append_msg("out", &mixed, Format::Sexp));
    view.apply("out", &msgs);
    assert_eq!(view.text(), expected);
}

#[test]
fn tracks_open_files_across_warnings_box_messages_and_echoed_parens() {
    let new_main = MAIN.replace(
        "Old words.\n\\input{ch}\n",
        "Old words.\n\n\\begin{itemize}\n\\item Added item.\n\\input{ch}\n\\end{itemize}\n",
    );
    let old_ch = "One.\n\nTwo.\n";
    let new_ch = "Changed one.\n\nChanged two.\n\nChapter paragraph.\n";
    let project = Project::new(&[("main.tex", &new_main), ("ch.tex", new_ch)]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", old_ch)]);
    let started = session.start();

    let main_marked = opened(&started, &project.path("main.tex")).unwrap();
    let ch_marked = opened(&started, &project.path("ch.tex")).unwrap();
    let m_begin = main_marked
        .lines()
        .position(|l| l.contains("\\begin{itemize}"))
        .unwrap()
        + 1;
    let m_item = main_marked
        .lines()
        .position(|l| l.contains("Added item."))
        .unwrap()
        + 1;
    let m_end_doc = main_marked
        .lines()
        .position(|l| l.contains("\\end{document}"))
        .unwrap()
        + 1;
    let m_ch = ch_marked
        .lines()
        .position(|l| l.contains("Chapter paragraph."))
        .unwrap()
        + 1;

    let raw = format!(
        "This is XeTeX, Version 3.141592653 (TeX Live 2026)\n\
         (./main.tex\n\
         (/nix/store/abc/article.cls (/nix/store/abc/size10.clo)) (./main.aux)\n\
         LaTeX Font Warning: Font shape `OT1/cmr/m/sc' undefined\n\
         (Font)              using `OT1/cmr/m/n' instead on input line {m_item}.\n\
         LaTeX Warning: Citation `smith.ab:2024:paper' on page 1 undefined on input line {m_item}.\n\
         Overfull \\hbox (12.34pt too wide) in paragraph at lines {m_begin}--{m_item}\n\
         Underfull \\vbox (badness 10000) detected at line {m_item}\n\
         Package siunitx Warning: Invalid option on line {m_item}.\n\
         (./ch.tex\n\
         ! Extra ), or forgotten $.\n\
         \\macro ->\\left( x\n\
         \x20                 \\bad\n\
         l.{m_ch} \\left( \\macro\n\
         \x20                     )\n\
         LaTeX Warning: Reference `ch:ref' undefined on input line {m_ch}.\n\
         ) [1]\n\
         ./main.tex:{m_end_doc}: LaTeX Error: \\begin{{itemize}} on input line {m_begin} ended by \\end{{document}}.\n\
         l.{m_end_doc} \\end{{document}}\n\
         )\n"
    );
    let expected = "This is XeTeX, Version 3.141592653 (TeX Live 2026)\n\
         (./main.tex\n\
         (/nix/store/abc/article.cls (/nix/store/abc/size10.clo)) (./main.aux)\n\
         LaTeX Font Warning: Font shape `OT1/cmr/m/sc' undefined\n\
         (Font)              using `OT1/cmr/m/n' instead on input line 6.\n\
         LaTeX Warning: Citation `smith.ab:2024:paper' on page 1 undefined on input line 6.\n\
         Overfull \\hbox (12.34pt too wide) in paragraph at lines 5--6\n\
         Underfull \\vbox (badness 10000) detected at line 6\n\
         Package siunitx Warning: Invalid option on line 6.\n\
         (./ch.tex\n\
         ! Extra ), or forgotten $.\n\
         \\macro ->\\left( x\n\
         \x20                 \\bad\n\
         l.5 \\left( \\macro\n\
         \x20                     )\n\
         LaTeX Warning: Reference `ch:ref' undefined on input line 5.\n\
         ) [1]\n\
         ./main.tex:9: LaTeX Error: \\begin{itemize} on input line 5 ended by \\end{document}.\n\
         l.9 \\end{document}\n\
         )\n";

    let mut view = EditorStream::default();
    let msgs = session.handle_texpresso(append_msg("log", &raw, Format::Sexp));
    view.apply("log", &msgs);
    assert_eq!(view.text(), expected);
}

#[test]
fn maps_auxiliary_markup_lines_like_synctex() {
    let old_main = "\\documentclass{article}\n\\title{Old title}\n\\begin{document}\n\\maketitle\nOld see \\ref{a}.\n\\end{document}\n";
    let new_main = "\\documentclass{article}\n\\title{New title}\n\\begin{document}\n\\maketitle\nNew see \\ref{b}.\n\\end{document}\n";
    let project = Project::new(&[("main.tex", new_main)]);
    let mut session = project.session(&[("main.tex", old_main)]);
    let started = session.start();
    let main_wire = project.path("main.tex");
    let marked = opened(&started, &main_wire).unwrap();

    let aux_lines: Vec<usize> = marked
        .lines()
        .enumerate()
        .filter_map(|(i, line)| line.ends_with("%DIFAUXCMD").then_some(i + 1))
        .collect();
    assert!(
        !aux_lines.is_empty(),
        "expected %DIFAUXCMD lines in:\n{marked}"
    );

    for marked_line in aux_lines {
        let click = Value::message(
            "synctex",
            vec![
                Value::Str(main_wire.clone()),
                Value::Int(marked_line as i64),
                Value::Int(0),
            ],
            Format::Sexp,
        );
        let replies = session.handle_texpresso(click);
        let [Message::ToEditor(synctex)] = replies.as_slice() else {
            panic!("expected synctex reply");
        };
        let synctex_line = synctex.args()[1].as_int().unwrap();

        let err =
            format!("./main.tex:{marked_line}: Error on auxiliary line.\nl.{marked_line} x\n");
        let mut view = EditorStream::default();
        session.handle_texpresso(truncate_msg("out", 0, Format::Sexp));
        let msgs = session.handle_texpresso(append_msg("out", &err, Format::Sexp));
        view.apply("out", &msgs);
        assert_eq!(
            view.text(),
            format!("./main.tex:{synctex_line}: Error on auxiliary line.\nl.{synctex_line} x\n")
        );
    }
}

#[test]
fn handles_split_appends_and_truncates_consistently() {
    let new_main = MAIN.replace("Old words.\n", "Old words.\n\nAn added paragraph.\n");
    let old_ch = "One.\n\nTwo.\n";
    let new_ch = "New one.\n\nNew two.\n\nChapter added.\n";
    let project = Project::new(&[("main.tex", &new_main), ("ch.tex", new_ch)]);
    let old_files = [("main.tex", MAIN), ("ch.tex", old_ch)];

    let mut reference = project.session(&old_files);
    let started = reference.start();
    let marked_main = opened(&started, &project.path("main.tex"))
        .unwrap()
        .lines()
        .position(|l| l.contains("added paragraph"))
        .unwrap()
        + 1;
    let marked_ch = opened(&started, &project.path("ch.tex"))
        .unwrap()
        .lines()
        .position(|l| l.contains("Chapter added."))
        .unwrap()
        + 1;
    assert!(marked_main >= 10 && marked_ch >= 5);

    let full_raw = format!(
        "(./main.tex\n\
         ./main.tex:{marked_main}: Undefined control sequence.\n\
         l.{marked_main} \\bad\n\
         LaTeX Warning: Reference `a' undefined on input line {marked_main}.\n\
         Overfull \\hbox (4pt too wide) in paragraph at lines {marked_main}--{marked_main}\n\
         (./ch.tex\n\
         ./ch.tex:{marked_ch}: Missing $ inserted.\n\
         l.{marked_ch} x_1\n\
         )\n\
         LaTeX Warning: Back in main on input line {marked_main}.\n\
         )\n"
    );
    let expected = "(./main.tex\n\
         ./main.tex:5: Undefined control sequence.\n\
         l.5 \\bad\n\
         LaTeX Warning: Reference `a' undefined on input line 5.\n\
         Overfull \\hbox (4pt too wide) in paragraph at lines 5--5\n\
         (./ch.tex\n\
         ./ch.tex:5: Missing $ inserted.\n\
         l.5 x_1\n\
         )\n\
         LaTeX Warning: Back in main on input line 5.\n\
         )\n";

    let mut ref_view = EditorStream::default();
    let one_shot = reference.handle_texpresso(append_msg("out", &full_raw, Format::Sexp));
    ref_view.apply("out", &one_shot);
    assert_eq!(ref_view.text(), expected);

    // Every fixed chunk size (including 1 byte per append, which splits every
    // file name, colon, `l.` prefix and multi-digit number) must leave the
    // editor with the exact same text.
    for step in [1usize, 2, 3, 5, 13] {
        let mut session = project.session(&old_files);
        session.start();
        let mut view = EditorStream::default();
        for chunk in full_raw.as_bytes().chunks(step) {
            let text = std::str::from_utf8(chunk).unwrap();
            let msgs = session.handle_texpresso(append_msg("out", text, Format::Sexp));
            view.apply("out", &msgs);
        }
        assert_eq!(view.text(), expected, "mismatch for chunk size {step}");
    }

    // Truncating at any point in texpresso's raw text (start of file, line
    // boundary, mid-line after `(./ch.tex`, or right inside the digits of a
    // rewritten line number) and then appending fresh output must keep the
    // editor's view consistent.
    let cut_after_ch_open = full_raw.find("(./ch.tex").unwrap() + "(./ch.tex".len();
    let cut_mid_number = full_raw.find(&format!("l.{marked_main}")).unwrap() + 3;
    let cut_after_ch_close = full_raw.find(")\nLaTeX Warning: Back").unwrap() + 2;
    let follow_up = format!(" \nLaTeX Warning: Fresh warning on input line {marked_ch}.\n");

    for cut in [0, 12, cut_mid_number, cut_after_ch_open, cut_after_ch_close] {
        let mut session = project.session(&old_files);
        session.start();
        let mut view = EditorStream::default();
        let msgs = session.handle_texpresso(append_msg("out", &full_raw, Format::Sexp));
        view.apply("out", &msgs);

        let msgs = session.handle_texpresso(truncate_msg("out", cut, Format::Sexp));
        view.apply("out", &msgs);

        let msgs = session.handle_texpresso(append_msg("out", &follow_up, Format::Sexp));
        view.apply("out", &msgs);

        // Compare against a fresh session that received `full_raw[..cut]` + `follow_up`.
        let mut fresh = project.session(&old_files);
        fresh.start();
        let mut fresh_view = EditorStream::default();
        let combined = format!("{}{follow_up}", &full_raw[..cut]);
        let msgs = fresh.handle_texpresso(append_msg("out", &combined, Format::Sexp));
        fresh_view.apply("out", &msgs);

        assert_eq!(
            view.text(),
            fresh_view.text(),
            "mismatch after truncating at raw byte {cut}"
        );
    }

    // In JSON mode, truncating on a byte inside a multi-byte UTF-8 character
    // keeps the editor's text on a valid character boundary without inserting
    // U+FFFD, whereas s-expression mode truncates at the exact raw byte offset.
    let mut json_utf8 = Session::new(
        &project.dir.join("main.tex"),
        Box::new(MemoryFiles::from_slice(&old_files)),
        Options::default(),
        Format::Json,
    );
    json_utf8.start();
    let mut json_view = EditorStream::default();
    let msgs = json_utf8.handle_texpresso(append_msg("out", "é😀", Format::Json));
    json_view.apply_format("out", Format::Json, &msgs);
    assert_eq!(json_view.text(), "é😀");
    let msgs = json_utf8.handle_texpresso(truncate_msg("out", 3, Format::Json));
    json_view.apply_format("out", Format::Json, &msgs);
    assert_eq!(json_view.text(), "é");
    let msgs = json_utf8.handle_texpresso(truncate_msg("out", 1, Format::Json));
    json_view.apply_format("out", Format::Json, &msgs);
    assert_eq!(json_view.text(), "");

    let mut sexp_utf8 = project.session(&old_files);
    sexp_utf8.start();
    let mut sexp_view = EditorStream::default();
    let msgs = sexp_utf8.handle_texpresso(append_msg("out", "é😀", Format::Sexp));
    sexp_view.apply("out", &msgs);
    assert_eq!(sexp_view.text(), "é😀");
    let msgs = sexp_utf8.handle_texpresso(truncate_msg("out", 3, Format::Sexp));
    sexp_view.apply("out", &msgs);
    assert_eq!(sexp_view.bytes, [0xc3, 0xa9, 0xf0]);
    let msgs = sexp_utf8.handle_texpresso(truncate_msg("out", 1, Format::Sexp));
    sexp_view.apply("out", &msgs);
    assert_eq!(sexp_view.bytes, [0xc3]);
}

#[test]
fn translates_quoted_file_names_with_spaces_and_column_numbers() {
    let new_ch = "First.\n\nAdded in spaced file.\n";
    let main = MAIN.replace("\\input{ch}", "\\input{my (1) ch}");
    let project = Project::new(&[("main.tex", &main), ("my (1) ch.tex", new_ch)]);
    let mut session = project.session(&[("main.tex", &main), ("my (1) ch.tex", "Old.\n")]);
    let mut started = session.start();
    session.handle_texpresso(sexp("(input-file 2 \"my (1) ch.tex\")"));
    started.extend(session.flush());
    let ch_wire = project.path("my (1) ch.tex");
    let marked_ch = opened(&started, &ch_wire)
        .unwrap()
        .lines()
        .position(|l| l.contains("Added in spaced file."))
        .unwrap()
        + 1;

    let raw = format!(
        "(\"./my (1) ch.tex\"\n\
         \"./my (1) ch.tex\":{marked_ch}:7: Undefined control sequence.\n\
         l.{marked_ch} \\bad\n\
         LaTeX Warning: Undefined on input line {marked_ch}.\n\
         )\n"
    );
    let expected = "(\"./my (1) ch.tex\"\n\
         \"./my (1) ch.tex\":3:7: Undefined control sequence.\n\
         l.3 \\bad\n\
         LaTeX Warning: Undefined on input line 3.\n\
         )\n";
    let mut view = EditorStream::default();
    let msgs = session.handle_texpresso(append_msg("out", &raw, Format::Sexp));
    view.apply("out", &msgs);
    assert_eq!(view.text(), expected);
}

#[test]
fn translates_json_and_line_mode_streams() {
    let new_main = MAIN.replace("Old words.\n", "Old words.\n\nAn added paragraph.\n");
    let old_ch = "One.\n";
    let new_ch = "Changed.\n\nSecond chapter paragraph.\n";
    let project = Project::new(&[("main.tex", &new_main), ("ch.tex", new_ch)]);
    let mut session = Session::new(
        &project.dir.join("main.tex"),
        Box::new(MemoryFiles::from_slice(&[
            ("main.tex", MAIN),
            ("ch.tex", old_ch),
        ])),
        Options::default(),
        Format::Json,
    );
    let started = session.start();
    let marked_main = opened(&started, &project.path("main.tex"))
        .unwrap()
        .lines()
        .position(|l| l.contains("added paragraph"))
        .unwrap()
        + 1;
    let marked_ch = opened(&started, &project.path("ch.tex"))
        .unwrap()
        .lines()
        .position(|l| l.contains("Second chapter paragraph."))
        .unwrap()
        + 1;

    let lines_msg = json(&format!(
        r#"["append-lines", "out", "(./main.tex", "(./ch.tex", "./ch.tex:{marked_ch}: Bad.", "l.{marked_ch} \\bad"]"#
    ));
    assert_eq!(
        session.handle_texpresso(lines_msg),
        vec![Message::ToEditor(json(
            r#"["append-lines", "out", "(./main.tex", "(./ch.tex", "./ch.tex:3: Bad.", "l.3 \\bad"]"#
        ))]
    );

    // Truncating back to 1 line drops `(./ch.tex` and the error lines, so the
    // active file returns to `main.tex`.
    let trunc = json(r#"["truncate-lines", "out", 1]"#);
    assert_eq!(
        session.handle_texpresso(trunc.clone()),
        vec![Message::ToEditor(trunc)]
    );
    let warning = json(&format!(
        r#"["append-lines", "out", "LaTeX Warning: Undefined on input line {marked_main}."]"#
    ));
    assert_eq!(
        session.handle_texpresso(warning),
        vec![Message::ToEditor(json(
            r#"["append-lines", "out", "LaTeX Warning: Undefined on input line 5."]"#
        ))]
    );
}

#[test]
fn counts_raw_bytes_across_split_utf8_and_non_utf8_appends() {
    let new_main = MAIN.replace("Old words.\n", "Old words.\n\nAn added paragraph.\n");
    let project = Project::new(&[("main.tex", &new_main), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let started = session.start();
    let marked_main = opened(&started, &project.path("main.tex"))
        .unwrap()
        .lines()
        .position(|l| l.contains("added paragraph"))
        .unwrap()
        + 1;

    // `é` (`\303\251`, 2 bytes) split across two appends, then truncated to 2
    // raw bytes, keeps `é`.
    let mut view = EditorStream::default();
    let first = session.handle_texpresso(sexp(r#"(append out "\303")"#));
    assert_eq!(
        first,
        vec![Message::ToEditor(sexp(r#"(append out "\303")"#))]
    );
    view.apply("out", &first);
    let second = session.handle_texpresso(sexp(r#"(append out "\251X\n")"#));
    view.apply("out", &second);
    assert_eq!(view.text(), "éX\n");
    let trunc = session.handle_texpresso(sexp("(truncate out 2)"));
    view.apply("out", &trunc);
    assert_eq!(trunc, vec![Message::ToEditor(sexp("(truncate out 2)"))]);
    assert_eq!(view.text(), "é");

    // Multi-byte UTF-8 mixed with rewritten line numbers, split 1 byte at a
    // time through the s-expression wire parser and printer.
    let utf8_raw = format!(
        "(./main.tex\n./main.tex:{marked_main}: Café 😀 error.\nl.{marked_main} \\bad\n)\n"
    );
    let utf8_expected = "(./main.tex\n./main.tex:5: Café 😀 error.\nl.5 \\bad\n)\n";
    for step in [1usize, 2, 3] {
        let mut chunked = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
        chunked.start();
        let mut chunked_view = EditorStream::default();
        for piece in utf8_raw.as_bytes().chunks(step) {
            let msg = Value::message(
                "append",
                vec![
                    Value::Symbol("out".to_owned()),
                    Value::from_bytes(piece.to_vec()),
                ],
                Format::Sexp,
            );
            let wire_line = wire::print(&msg, Format::Sexp);
            let parsed = wire::parse(&wire_line, Format::Sexp).unwrap();
            let replies = chunked.handle_texpresso(parsed);
            chunked_view.apply("out", &replies);
        }
        assert_eq!(chunked_view.text(), utf8_expected, "step {step}");
    }

    // Non-UTF-8 Latin-1 bytes (`\351` followed by ASCII) stay 1 byte rather
    // than growing into a 3-byte replacement character.
    let mut latin1 = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    latin1.start();
    let msgs = latin1.handle_texpresso(sexp(&format!(
        r#"(append out "caf\351\n./main.tex:{marked_main}: Error.\n")"#
    )));
    assert_eq!(
        msgs,
        vec![Message::ToEditor(sexp(
            r#"(append out "caf\351\n./main.tex:5: Error.\n")"#
        ))]
    );
    let trunc_first_line = latin1.handle_texpresso(sexp("(truncate out 5)"));
    assert_eq!(
        trunc_first_line,
        vec![Message::ToEditor(sexp("(truncate out 5)"))]
    );
}

#[test]
fn multiline_error_continuations_use_the_errors_file() {
    let new_main = MAIN.replace(
        "Old words.\n",
        "Old words.\n\n\\begin{itemize}\n\\item Added.\n",
    );
    let project = Project::new(&[("main.tex", &new_main), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let started = session.start();
    let marked = opened(&started, &project.path("main.tex")).unwrap();
    let m_begin = marked
        .lines()
        .position(|l| l.contains("\\begin{itemize}"))
        .unwrap()
        + 1;
    let m_end = marked
        .lines()
        .position(|l| l.contains("\\end{document}"))
        .unwrap()
        + 1;

    // With tracked `main.tex` open, a multi-line error from an untracked `.sty`
    // file must leave `on input line` on its continuation line unchanged too,
    // and then return to `main.tex` after `l.<n>`.
    let untracked_err = format!(
        "(./main.tex\n\
         /nix/pkg.sty:{m_begin}: LaTeX Error: A long message\n\
         continued on input line {m_begin}.\n\
         l.{m_begin} x\n\
         LaTeX Warning: Back in main on input line {m_begin}.\n\
         )\n"
    );
    let expected_untracked = format!(
        "(./main.tex\n\
         /nix/pkg.sty:{m_begin}: LaTeX Error: A long message\n\
         continued on input line {m_begin}.\n\
         l.{m_begin} x\n\
         LaTeX Warning: Back in main on input line 5.\n\
         )\n"
    );
    let mut view = EditorStream::default();
    let msgs = session.handle_texpresso(append_msg("out", &untracked_err, Format::Sexp));
    view.apply("out", &msgs);
    assert_eq!(view.text(), expected_untracked);

    // Conversely, a multi-line error for tracked `main.tex` rewrites `on input
    // line` on its continuation line even when `(./main.tex` was not seen.
    session.handle_texpresso(truncate_msg("out", 0, Format::Sexp));
    view.bytes.clear();
    let tracked_err = format!(
        "./main.tex:{m_end}: LaTeX Error: \\begin{{itemize}}\n\
         continued on input line {m_begin}.\n\
         l.{m_end} \\end{{document}}\n"
    );
    let msgs = session.handle_texpresso(append_msg("out", &tracked_err, Format::Sexp));
    view.apply("out", &msgs);
    assert_eq!(
        view.text(),
        "./main.tex:8: LaTeX Error: \\begin{itemize}\n\
         continued on input line 5.\n\
         l.8 \\end{document}\n"
    );
}

#[test]
fn quoted_non_file_parentheses_stay_balanced() {
    let new_main = MAIN.replace("Old words.\n", "Old words.\n\nAn added paragraph.\n");
    let project = Project::new(&[("main.tex", &new_main), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let started = session.start();
    let marked_main = opened(&started, &project.path("main.tex"))
        .unwrap()
        .lines()
        .position(|l| l.contains("added paragraph"))
        .unwrap()
        + 1;

    // `("hello")` is an ordinary parenthetical remark, not a file, so its `)`
    // closes it and the next `)` closes `./main.tex`. The warning after that
    // lies outside `./main.tex` and stays unchanged.
    let raw = format!(
        "(./main.tex\n\
         (\"hello\")\n\
         )\n\
         LaTeX Warning: on input line {marked_main}.\n"
    );
    let mut view = EditorStream::default();
    let msgs = session.handle_texpresso(append_msg("out", &raw, Format::Sexp));
    view.apply("out", &msgs);
    assert_eq!(view.text(), raw);
}

#[test]
fn streams_a_long_unfinished_line_in_linear_work() {
    let new_main = MAIN.replace("Old words.\n", "Old words.\n\nAn added paragraph.\n");
    let project = Project::new(&[("main.tex", &new_main), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let started = session.start();
    let marked_main = opened(&started, &project.path("main.tex"))
        .unwrap()
        .lines()
        .position(|l| l.contains("added paragraph"))
        .unwrap()
        + 1;

    let mut view = EditorStream::default();
    let msgs = session.handle_texpresso(append_msg("out", "(./main.tex\n", Format::Sexp));
    view.apply("out", &msgs);

    // 20,000 small appends without a newline: each sends only its new raw
    // bytes, without rescanning or truncating the growing line.
    let piece = "0123456789";
    let repeats = 20_000;
    for _ in 0..repeats {
        let msgs = session.handle_texpresso(append_msg("out", piece, Format::Sexp));
        assert_eq!(
            msgs,
            vec![Message::ToEditor(append_msg("out", piece, Format::Sexp))]
        );
        view.apply("out", &msgs);
    }

    let tail = format!(" on input line {marked_main}.\n)\n");
    let msgs = session.handle_texpresso(append_msg("out", &tail, Format::Sexp));
    view.apply("out", &msgs);

    let expected = format!(
        "(./main.tex\n{} on input line 5.\n)\n",
        piece.repeat(repeats)
    );
    assert_eq!(view.text(), expected);
}

#[test]
fn json_streams_count_replacement_characters_after_mid_utf8_truncate() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = Session::new(
        &project.dir.join("main.tex"),
        Box::new(MemoryFiles::from_slice(&[
            ("main.tex", MAIN),
            ("ch.tex", "x\n"),
        ])),
        Options::default(),
        Format::Json,
    );
    session.start();

    let mut view = EditorStream::default();
    for line in [
        r#"["append", "out", "é\n"]"#,
        r#"["truncate", "out", 1]"#,
        r#"["append", "out", "A\n"]"#,
        r#"["truncate", "out", 3]"#,
        r#"["append", "out", "Z\n"]"#,
    ] {
        let replies = session.handle_texpresso(json(line));
        view.apply_format("out", Format::Json, &replies);
    }
    assert_eq!(view.text(), "\u{fffd}A\nZ\n");

    // The same invariant holds on an unfinished line without `\n`.
    let mut unfinished = EditorStream::default();
    let replies = session.handle_texpresso(json(r#"["truncate", "out", 0]"#));
    unfinished.apply_format("out", Format::Json, &replies);
    for line in [
        r#"["append", "out", "é"]"#,
        r#"["truncate", "out", 1]"#,
        r#"["append", "out", "A"]"#,
        r#"["append", "out", "B"]"#,
        r#"["truncate", "out", 2]"#,
    ] {
        let replies = session.handle_texpresso(json(line));
        unfinished.apply_format("out", Format::Json, &replies);
    }
    assert_eq!(unfinished.text(), "\u{fffd}A");
}

#[test]
fn applies_non_utf8_edits_from_the_editor_in_raw_bytes() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();
    let name = project.path("main.tex");

    session.handle_editor(sexp(&format!(
        "(open \"{name}\" \"\\\\documentclass{{article}}\\n\\\\begin{{document}}\\nOld.\\n\\\\end{{document}}\\n\")"
    )));
    assert!(!session.flush().is_empty());

    // `change` with a non-UTF-8 byte (`\351`, 1 raw byte) inserts 5 raw bytes
    // before `Old.`, so byte offset `start + 5` points right at `Old.`.
    let body_offset = "\\documentclass{article}\n\\begin{document}\n".len();
    session.handle_editor(sexp(&format!(
        r#"(change "{name}" {body_offset} 0 "caf\351 ")"#
    )));
    session.handle_editor(sexp(&format!(
        r#"(change "{name}" {} 4 "New.")"#,
        body_offset + 5
    )));
    let flushed = session.flush();
    let text = opened(&flushed, &name).expect("updated open message after change");
    assert!(text.contains("caf\u{fffd} New."), "{text}");

    // `change-lines` and `change-range` accept `Value::Bytes` as well.
    session.handle_editor(sexp(&format!(r#"(change-lines "{name}" 2 1 "l\351ne\n")"#)));
    let flushed = session.flush();
    let text = opened(&flushed, &name).expect("updated open message after change-lines");
    assert!(text.contains("l\u{fffd}ne"), "{text}");

    session.handle_editor(sexp(&format!(r#"(change-range "{name}" 2 0 2 1 "L\351")"#)));
    let flushed = session.flush();
    let text = opened(&flushed, &name).expect("updated open message after change-range");
    assert!(text.contains("L\u{fffd}"), "{text}");
}

#[test]
fn passes_non_utf8_file_names_through_unchanged() {
    let new_main = MAIN.replace("Old words.\n", "Old words.\n\nAn added paragraph.\n");
    // Put a real `caf\u{fffd}.tex` file in the project so that any lossy
    // decoding of `caf\351.tex` or `caf\377.tex` would match it.
    let project = Project::new(&[
        ("main.tex", &new_main),
        ("ch.tex", "x\n"),
        ("caf\u{fffd}.tex", "First.\n\nAdded in replacement file.\n"),
    ]);
    let old_files = [
        ("main.tex", MAIN),
        ("ch.tex", "x\n"),
        ("caf\u{fffd}.tex", "First.\n"),
    ];
    let mut session = project.session(&old_files);
    let mut started = session.start();
    session.handle_texpresso(sexp("(input-file 2 \"caf\u{fffd}.tex\")"));
    started.extend(session.flush());

    let marked_main = opened(&started, &project.path("main.tex"))
        .unwrap()
        .lines()
        .position(|l| l.contains("added paragraph"))
        .unwrap()
        + 1;
    let marked_repl = opened(&started, &project.path("caf\u{fffd}.tex"))
        .unwrap()
        .lines()
        .position(|l| l.contains("Added in replacement file."))
        .unwrap()
        + 1;

    for raw in [
        r#"(open "caf\351.tex" "hello")"#,
        r#"(open "caf\377.tex" "world")"#,
        r#"(open-base64 "caf\351.tex" "aGVsbG8=")"#,
        r#"(change "caf\351.tex" 0 0 "x")"#,
        r#"(change-lines "caf\351.tex" 0 1 "x\n")"#,
        r#"(change-range "caf\351.tex" 0 0 0 1 "x")"#,
        r#"(close "caf\351.tex")"#,
        r#"(synctex-forward "caf\351.tex" 3)"#,
    ] {
        let msg = sexp(raw);
        assert_eq!(
            session.handle_editor(msg.clone()),
            vec![Message::ToTexpresso(msg)],
            "editor message {raw} was intercepted"
        );
        assert!(session.flush().is_empty());
    }

    let literal_open = wire::parse_bytes(b"(open \"caf\xe9.tex\" \"raw\")", Format::Sexp).unwrap();
    assert_eq!(
        session.handle_editor(literal_open.clone()),
        vec![Message::ToTexpresso(literal_open)]
    );
    assert!(session.flush().is_empty());

    for raw in [
        r#"(input-file 3 "caf\351.tex")"#,
        r#"(synctex "caf\351.tex" 20 4)"#,
    ] {
        let msg = sexp(raw);
        assert_eq!(
            session.handle_texpresso(msg.clone()),
            vec![Message::ToEditor(msg)],
            "texpresso message {raw} was rewritten"
        );
        assert!(session.flush().is_empty());
    }

    // In TeX's output, non-UTF-8 file names are treated as untracked files
    // even when `caf\u{fffd}.tex` is tracked on disk.
    let log_chunk = sexp(&format!(
        r#"(append out "(./main.tex\n(./caf\351.tex\n./caf\351.tex:{marked_repl}: Error.\nl.{marked_repl} \\bad\nLaTeX Warning: on input line {marked_main}.\n)\nLaTeX Warning: Back in main on input line {marked_main}.\n)\n")"#
    ));
    let expected_log = sexp(&format!(
        r#"(append out "(./main.tex\n(./caf\351.tex\n./caf\351.tex:{marked_repl}: Error.\nl.{marked_repl} \\bad\nLaTeX Warning: on input line {marked_main}.\n)\nLaTeX Warning: Back in main on input line 5.\n)\n")"#
    ));
    assert_eq!(
        session.handle_texpresso(log_chunk),
        vec![Message::ToEditor(expected_log)]
    );

    // JSON preview messages with non-UTF-8 file names are neither tracked nor
    // translated.
    let mut json_session = Session::new(
        &project.dir.join("main.tex"),
        Box::new(MemoryFiles::from_slice(&old_files)),
        Options::default(),
        Format::Json,
    );
    json_session.start();
    json_session.handle_texpresso(json("[\"input-file\", 2, \"caf\u{fffd}.tex\"]"));
    json_session.flush();

    for raw in [
        &b"[\"preview-search\", 1, \"caf\xe9.tex\", 3]"[..],
        &b"[\"preview-search-precise\", 1, \"caf\xe9.tex\", 3, 7, 0]"[..],
        &b"[\"preview-prepare\", 1, \"caf\xe9.tex\", 4, 1, 0]"[..],
    ] {
        let msg = wire::parse_bytes(raw, Format::Json).unwrap();
        assert_eq!(
            json_session.handle_editor(msg.clone()),
            vec![Message::ToTexpresso(msg)]
        );
    }

    let inverse = wire::parse_bytes(
        b"[\"preview-inverse-result\", 1, 1, 0, 1, {\"file\": \"caf\xe9.tex\", \"line\": 20, \"column\": 4, \"word\": \"x\"}]",
        Format::Json,
    )
    .unwrap();
    assert_eq!(
        json_session.handle_texpresso(inverse.clone()),
        vec![Message::ToEditor(inverse)]
    );

    let header = wire::parse_bytes(
        b"[\"preview-image\", {\"annotations\": {\"figures\": [{\"file\": \"caf\xe9.tex\", \"line\": 10, \"endLine\": 20}]}}]",
        Format::Json,
    )
    .unwrap();
    assert_eq!(json_session.image_header(header.clone()), header);
}

#[test]
fn preserves_literal_non_utf8_bytes_in_streams_and_edits() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();

    // Literal `caf E9 X \n` (6 raw bytes) followed by `(truncate out 5)` keeps
    // `caf E9 X` without losing `X`.
    let append = wire::parse_bytes(b"(append out \"caf\xe9X\\n\")", Format::Sexp).unwrap();
    assert_eq!(
        session.handle_texpresso(append),
        vec![Message::ToEditor(sexp(r#"(append out "caf\351X\n")"#))]
    );
    let trunc = wire::parse_bytes(b"(truncate out 5)", Format::Sexp).unwrap();
    assert_eq!(
        session.handle_texpresso(trunc),
        vec![Message::ToEditor(sexp("(truncate out 5)"))]
    );

    // In JSON mode, `0xe9` becomes a 3-byte replacement character on output,
    // while `truncate 5` still cuts right before `\n` (at 7 UTF-8 bytes),
    // keeping `X`.
    let mut json_session = Session::new(
        &project.dir.join("main.tex"),
        Box::new(MemoryFiles::from_slice(&[
            ("main.tex", MAIN),
            ("ch.tex", "x\n"),
        ])),
        Options::default(),
        Format::Json,
    );
    json_session.start();
    let mut view = EditorStream::default();
    let json_append =
        wire::parse_bytes(b"[\"append\", \"out\", \"caf\xe9X\\n\"]", Format::Json).unwrap();
    let replies = json_session.handle_texpresso(json_append);
    view.apply_format("out", Format::Json, &replies);
    assert_eq!(view.text(), "caf\u{fffd}X\n");
    let json_trunc = wire::parse_bytes(b"[\"truncate\", \"out\", 5]", Format::Json).unwrap();
    let replies = json_session.handle_texpresso(json_trunc);
    view.apply_format("out", Format::Json, &replies);
    assert_eq!(view.text(), "caf\u{fffd}X");

    // Literal invalid UTF-8 bytes in `open` and `change` keep raw byte offsets.
    let name = project.path("main.tex");
    let mut raw_open = Vec::new();
    raw_open.extend_from_slice(b"(open \"");
    raw_open.extend_from_slice(name.as_bytes());
    raw_open.extend_from_slice(
        b"\" \"\\\\documentclass{article}\\n\\\\begin{document}\\ncaf\xe9 Old.\\n\\\\end{document}\\n\")",
    );
    session.handle_editor(wire::parse_bytes(&raw_open, Format::Sexp).unwrap());
    assert!(!session.flush().is_empty());

    let old_offset = "\\documentclass{article}\n\\begin{document}\n".len() + 5;
    let mut raw_change = Vec::new();
    raw_change.extend_from_slice(format!("(change \"{name}\" {old_offset} 4 \"l").as_bytes());
    raw_change.push(0xe9);
    raw_change.extend_from_slice(b" New.\")");
    session.handle_editor(wire::parse_bytes(&raw_change, Format::Sexp).unwrap());
    let flushed = session.flush();
    let text = opened(&flushed, &name).expect("updated open message");
    assert!(text.contains("caf\u{fffd} l\u{fffd} New."), "{text}");
}

#[test]
fn sends_unfinished_trailing_bytes_immediately_in_sexp_and_holds_back_in_json() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut sexp_session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    sexp_session.start();

    // If texpresso sends `(append out "caf\351")` without a line break and
    // closes stdout, s-expression mode forwards all four bytes at once.
    assert_eq!(
        sexp_session.handle_texpresso(sexp(r#"(append out "caf\351")"#)),
        vec![Message::ToEditor(sexp(r#"(append out "caf\351")"#))]
    );
    assert_eq!(
        sexp_session.handle_texpresso(sexp(r#"(append log "line\ncaf\351")"#)),
        vec![Message::ToEditor(sexp(r#"(append log "line\ncaf\351")"#))]
    );

    // JSON mode still holds back an incomplete trailing UTF-8 character until
    // its remaining bytes arrive.
    let mut json_session = Session::new(
        &project.dir.join("main.tex"),
        Box::new(MemoryFiles::from_slice(&[
            ("main.tex", MAIN),
            ("ch.tex", "x\n"),
        ])),
        Options::default(),
        Format::Json,
    );
    json_session.start();
    let mut view = EditorStream::default();
    let first = wire::parse_bytes(b"[\"append\", \"out\", \"caf\xc3\"]", Format::Json).unwrap();
    let replies = json_session.handle_texpresso(first);
    assert_eq!(
        replies,
        vec![Message::ToEditor(json(r#"["append", "out", "caf"]"#))]
    );
    view.apply_format("out", Format::Json, &replies);
    let second = wire::parse_bytes(b"[\"append\", \"out\", \"\xa9\"]", Format::Json).unwrap();
    let replies = json_session.handle_texpresso(second);
    assert_eq!(
        replies,
        vec![Message::ToEditor(json(r#"["append", "out", "é"]"#))]
    );
    view.apply_format("out", Format::Json, &replies);
    assert_eq!(view.text(), "café");
}
