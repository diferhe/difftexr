use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::project::MemoryFiles;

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
            dir: std::fs::canonicalize(&dir).unwrap(),
        }
    }

    fn path(&self, name: &str) -> String {
        self.dir.join(name).display().to_string()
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
