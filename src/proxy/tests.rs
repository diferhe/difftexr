use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// The old version of the files, held in memory.
struct Memory(HashMap<PathBuf, String>);

impl Files for Memory {
    fn read(&self, path: &Path) -> io::Result<String> {
        self.0
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }
}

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
        let old = Memory(
            old.iter()
                .map(|(name, text)| (PathBuf::from(name), (*text).to_owned()))
                .collect(),
        );
        Session::new(
            &self.dir.join("main.tex"),
            Box::new(old),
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
    assert!(session.from_editor(open).is_empty());
    // Line 2, column 4 is after "Old ": insert "fresh ".
    let edit = format!("(change-range \"{name}\" 2 4 2 4 \"fresh \")");
    assert!(session.from_editor(sexp(&edit)).is_empty());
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
    let to_editor = session.from_texpresso(click);
    assert_eq!(
        to_editor,
        vec![Message::ToEditor(sexp(&format!(
            "(synctex \"{name}\" 5 0)"
        )))]
    );

    // Forward search from line 5 leads to the marked-up line.
    let forward = sexp(&format!("(synctex-forward \"{name}\" 5)"));
    assert_eq!(
        session.from_editor(forward),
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
    session.from_editor(sexp(&format!("(open \"{name}\" \"typed\\n\")")));
    let typed = session.flush();
    assert!(opened(&typed, &name).unwrap().contains("\\DIFadd{typed"));

    assert!(
        session
            .from_editor(sexp(&format!("(close \"{name}\")")))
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
        session.from_editor(theme.clone()),
        vec![Message::ToTexpresso(theme)]
    );
    let log = sexp("(append log \"This is XeTeX\")");
    assert_eq!(
        session.from_texpresso(log.clone()),
        vec![Message::ToEditor(log)]
    );
    // A file outside the document directory is not marked up.
    let other = sexp("(open \"/elsewhere/x.tex\" \"text\")");
    assert_eq!(
        session.from_editor(other.clone()),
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
    session.from_texpresso(sexp("(input-file 3 \"late.tex\")"));
    let messages = session.flush();
    let late = opened(&messages, &project.path("late.tex")).unwrap();
    assert!(late.contains("\\DIFadd{late text"), "{late}");
}

#[test]
fn sends_everything_again_after_reset_sync() {
    let project = Project::new(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    let mut session = project.session(&[("main.tex", MAIN), ("ch.tex", "x\n")]);
    session.start();
    session.from_texpresso(sexp("(reset-sync)"));
    let messages = session.flush();
    assert!(opened(&messages, &project.path("main.tex")).is_some());
    assert!(opened(&messages, &project.path("ch.tex")).is_some());
}
