use super::keys::seq_key;

#[test]
fn marks_changes_inside_an_abstract_command() {
    // Classes such as sn-jnl take the abstract as a command argument.
    let old = "\\abstract{Old words stay.}\n";
    let new = "\\abstract{New words stay.}\n";
    let result = crate::diff(old, new, &crate::Options::default());
    assert!(result.text.starts_with("\\abstract{"), "{}", result.text);
    assert!(result.text.contains("\\DIFdel{Old }"), "{}", result.text);
    assert!(result.text.contains("\\DIFadd{New }"), "{}", result.text);
}

fn keys(old: &str, new: &str) -> String {
    let options = crate::Options {
        citation_markup: crate::CitationMarkup::Keys,
        ..crate::Options::default()
    };
    crate::diff(old, new, &options).text
}

#[test]
fn marks_citations_key_by_key() {
    let out = keys("See \\cite{a,b} and.\n", "See \\cite{a,c} and.\n");
    assert!(
        out.contains(
            "\\DIFcitekeys{\\cite{a}\\DIFlinksnext\\DIFdelFL{\\cite{b}}\\DIFlinksnext\\DIFaddFL{\\cite{c}} }{%DIFAUXCMD\n"
        ),
        "{out}"
    );
    assert!(out.contains("%DIFDELCMD < \\cite{a,b} %%%"), "{out}");
    assert!(
        out.contains("\\DIFaddFL{\\cite{a,c} }\\DIFaddend %\n}%DIFAUXCMD"),
        "{out}"
    );
    // Only added, only deleted, reordered.
    let out = keys("\\citep{a}.\n", "\\citep{a,b}.\n");
    assert!(
        out.contains("{\\citep{a}\\DIFlinksnext\\DIFaddFL{\\citep{b}}}"),
        "{out}"
    );
    let out = keys("\\parencite{a,b}.\n", "\\parencite{b}.\n");
    assert!(
        out.contains("{\\DIFlinksnext\\DIFdelFL{\\parencite{a}}\\parencite{b}}"),
        "{out}"
    );
    let out = keys("\\cite{a,b}.\n", "\\cite{b,a}.\n");
    assert!(out.contains("\\DIFcitekeys{"), "{out}");
    // Inside a section title and a footnote, and before `~` or punctuation.
    let out = keys("\\section{On \\cite{a}}\n", "\\section{On \\cite{b}}\n");
    assert!(out.contains("\\section{On \\DIFdelbegin"), "{out}");
    let out = keys(
        "x\\footnote{See \\cite{a}.}\n",
        "x\\footnote{See \\cite{b}.}\n",
    );
    assert!(out.contains("\\DIFcitekeys{"), "{out}");
    let out = keys("\\cite{a}~x\n", "\\cite{b}~x\n");
    assert!(out.contains("}%DIFAUXCMD\n~x"), "{out}");
}

#[test]
fn citations_that_do_not_split_are_marked_whole() {
    let whole = |old: &str, new: &str| {
        let out = keys(old, new);
        assert!(!out.contains("\\DIFcitekeys"), "{out}");
    };
    whole("\\citep[p.~3]{a}\n", "\\citep[p.~3]{a,b}\n");
    whole("\\cite{a}\n", "\\citep{a}\n");
    whole("\\citet{a}\n", "\\citet{a,b}\n");
    whole("\\citep{*a,b}\n", "\\citep{*a,c}\n");
    whole("\\cite{\\key,b}\n", "\\cite{\\key,c}\n");
    whole("\\cite{a,a}\n", "\\cite{a,b}\n");
    // Whole mode is unchanged.
    let out = crate::diff("\\cite{a,b}\n", "\\cite{a,c}\n", &crate::Options::default()).text;
    assert!(out.contains("\\DIFdelFL{\\cite{a,b}\n}"), "{out}");
    // An unrelated addition nearby keeps its own markup.
    let out = keys("\\cite{a} x\n", "\\cite{b} x y\n");
    assert!(out.contains("\\DIFadd{y"), "{out}");
}

#[test]
fn marks_changes_in_front_matter() {
    let diff = |old: &str, new: &str| crate::diff(old, new, &crate::Options::default()).text;
    // Only the changed part of a name or an affiliation is marked.
    let out = diff(
        "\\author[1]{\\fnm{Mark} \\sur{Bason}}\n",
        "\\author[1]{\\fnm{Marc} \\sur{Bason}}\n",
    );
    assert!(out.starts_with("\\author[1]{\\fnm{"), "{out}");
    assert!(
        out.contains("\\DIFdel{Mark}") && out.contains("\\DIFadd{Marc}"),
        "{out}"
    );
    let out = diff(
        "\\affiliation{Old Department, University}\n",
        "\\affiliation{New Department, University}\n",
    );
    assert!(out.contains("\\affiliation{\\DIFdelbegin"), "{out}");
    // An added author keeps the command, with its text marked.
    let out = diff("\\author{A}\n", "\\author{A}\n\\author{B}\n");
    assert!(out.contains("\\author{\\DIFadd{B}}"), "{out}");
    // A deleted author is commented out, not shown.
    let out = diff("\\author{A}\n\\author{B}\n", "\\author{A}\n");
    assert!(out.contains("%DIFDELCMD < \\author{"), "{out}");
    assert!(!out.contains("\\DIFdel{B}"), "{out}");
    // A changed optional argument shows the command as deleted and added.
    let out = diff("\\author[1]{A}\n", "\\author[2]{A}\n");
    assert!(out.contains("%DIFDELCMD < \\author[1]"), "{out}");
    assert!(out.contains("\\author[2]{\\DIFadd{A}}"), "{out}");
    // A key-value argument is not text.
    let out = diff(
        "\\affiliation{organization={Old}, city={X}}\n",
        "\\affiliation{organization={New}, city={X}}\n",
    );
    assert!(!out.contains("organization={\\DIF"), "{out}");
}

#[test]
fn front_matter_names_do_not_break_other_commands() {
    let body = |preamble: &str, body: &str| {
        format!(
            "\\documentclass{{article}}\n{preamble}\\begin{{document}}\n{body}\n\\end{{document}}\n"
        )
    };
    // A document's own \state with two arguments stays whole.
    let preamble = "\\newcommand{\\state}[2]{\\rule{#1}{#2}}\n";
    let out = crate::diff(
        &body(preamble, "\\state{1pt}{2pt}"),
        &body(preamble, "\\state{3pt}{4pt}"),
        &crate::Options::default(),
    )
    .text;
    assert!(!out.contains("\\state{\\DIFadd"), "{out}");
    // Even without a definition, extra groups stay with the command.
    let out = crate::diff(
        "\\city{a}{b}\n",
        "\\city{c}{d}\n",
        &crate::Options::default(),
    )
    .text;
    assert!(!out.contains("\\city{\\DIF"), "{out}");
    // Optional arguments, as in beamer and elsarticle, stay attached.
    let out = crate::diff(
        "\\date{Long}\n",
        "\\date[Short]{Long}\n",
        &crate::Options::default(),
    )
    .text;
    assert!(out.contains("\\date[Short]{"), "{out}");
    let out = crate::diff(
        "x\n",
        "x\n\\affiliation[lab]{organization={Lab},city={X}}\n",
        &crate::Options::default(),
    )
    .text;
    assert!(
        out.contains("\\affiliation[lab]{organization={Lab},city={X}}"),
        "{out}"
    );
    // `=` in an ordinary footnote is text.
    let out = crate::diff(
        "Text\\footnote{Cost = cheap}.\n",
        "Text\\footnote{Cost = dear}.\n",
        &crate::Options::default(),
    )
    .text;
    assert!(out.contains("\\DIFadd{dear}"), "{out}");
}

#[test]
fn marks_text_inside_the_documents_own_macros() {
    let preamble = "\\documentclass{article}\n\\usepackage{xcolor}\n\
                    \\newcommand{\\red}[1]{\\textcolor{red}{#1}}\n\\begin{document}\n";
    let old = format!("{preamble}One. Three.\n\\end{{document}}\n");
    let new = format!("{preamble}One. \\red{{Two.}} Three.\n\\end{{document}}\n");
    let result = crate::diff(&old, &new, &crate::Options::default());
    assert!(
        result.text.contains("\\red{\\DIFadd{Two.}}"),
        "{}",
        result.text
    );

    // Without a definition, a macro can be named in the options.
    let options = crate::Options {
        text_commands: vec![crate::TextCommand::new("hl")],
        ..crate::Options::default()
    };
    let result = crate::diff("A old b.", "A \\hl{new} b.", &options);
    assert!(
        result.text.contains("\\hl{\\DIFadd{new}}"),
        "{}",
        result.text
    );
    let result = crate::diff("A old b.", "A \\hl{new} b.", &crate::Options::default());
    assert!(!result.text.contains("\\hl{\\DIFadd"), "{}", result.text);
}

#[test]
fn keys_ignore_comments_and_line_breaks() {
    let a = crate::parse::parse("Some  text % note\nhere.");
    let b = crate::parse::parse("Some text\nhere.");
    assert_eq!(
        seq_key("Some  text % note\nhere.", &a),
        seq_key("Some text\nhere.", &b)
    );
}

#[test]
fn preamble_comments_do_not_hide_deleted_citations() {
    let preamble = "\\documentclass{article}\n\
                    % \\usepackage[style=verbose]{biblatex}\n\
                    \\usepackage[\n  % autocite=footnote,\n  style=numeric\n]{biblatex}\n\
                    \\begin{document}\n";
    let old = format!("{preamble}See \\autocite{{alpha}} here.\n\\end{{document}}\n");
    let new = format!("{preamble}See here.\n\\end{{document}}\n");
    let out = crate::diff(&old, &new, &crate::Options::default()).text;
    assert!(out.contains("\\DIFdelFL{\\autocite{alpha}"), "{out}");

    let old = "\\documentclass{article}\n\\usepackage{natbib}\n\
               \\begin{document}\nSee \\citep{alpha} here.\n\\end{document}\n";
    let new = "\\documentclass{article}\n\
               \\usepackage[\n  numbers % ] in comment\n]{natbib}\n\
               \\begin{document}\nSee here.\n\\end{document}\n";
    let out = crate::diff(old, new, &crate::Options::default()).text;
    assert!(out.contains("\\DIFdelFL{\\citep{alpha}"), "{out}");
}

#[test]
fn expired_budget_keeps_lists_and_tables_valid() {
    let middle_items = (0..40)
        .map(|i| format!("\\item Same item {i}\n"))
        .collect::<String>();
    let old_list = format!("\\item Removed first\n{middle_items}\\item Old last\n");
    let new_list = format!("\\item Added first\n{middle_items}\\item New last\n");

    // When the budget expires inside diff_list, unpaired deleted items come
    // before the first live \item and are commented out completely.
    let options = crate::Options::default();
    let old_list_nodes = crate::parse::parse(&old_list);
    let new_list_nodes = crate::parse::parse(&new_list);
    let mut list_differ = super::Differ::new(
        &old_list,
        &new_list,
        &options,
        crate::align::Budget::expired(),
    );
    list_differ.diff_list(
        &old_list_nodes,
        &new_list_nodes,
        crate::markup::Context::default(),
    );
    let (list_text, list_anchors) = list_differ.out.finish();
    assert!(!list_text.contains("\\DIFdel{"), "{list_text}");
    assert!(
        list_text.contains("%DIFDELCMD < \\item Removed first"),
        "{list_text}"
    );
    assert!(list_text.contains("\\DIFadd{Added first"), "{list_text}");
    for anchor in &list_anchors {
        assert_eq!(
            list_text[anchor.output..anchor.output + anchor.len],
            new_list[anchor.source..anchor.source + anchor.len]
        );
    }

    // When the budget expires inside diff_table, unpaired deleted rows are
    // commented out rather than typeset as extra rows.
    let middle_rows = (0..40)
        .map(|i| format!("r{i} & v{i} \\\\\n"))
        .collect::<String>();
    let old_rows = format!("a & 1 \\\\\n{middle_rows}b & 2 \\\\\n");
    let new_rows = format!("c & 3 \\\\\n{middle_rows}d & 4 \\\\\n");
    let old_row_nodes = crate::parse::parse(&old_rows);
    let new_row_nodes = crate::parse::parse(&new_rows);
    let mut table_differ = super::Differ::new(
        &old_rows,
        &new_rows,
        &options,
        crate::align::Budget::expired(),
    );
    table_differ.diff_table(
        &old_row_nodes,
        &new_row_nodes,
        crate::markup::Context::default(),
    );
    let (table_text, table_anchors) = table_differ.out.finish();
    assert!(!table_text.contains("\\DIFdel{"), "{table_text}");
    assert!(table_text.contains("%DIFDELCMD < a & 1"), "{table_text}");
    for anchor in &table_anchors {
        assert_eq!(
            table_text[anchor.output..anchor.output + anchor.len],
            new_rows[anchor.source..anchor.source + anchor.len]
        );
    }

    // At the whole-document level, an expired budget comments out the old
    // environment delimiters and keeps anchors valid.
    let old_doc = format!("\\begin{{itemize}}\n{old_list}\\end{{itemize}}\n");
    let new_doc = format!("\\begin{{itemize}}\n{new_list}\\end{{itemize}}\n");
    let doc_res = crate::diff_with_budget(
        &old_doc,
        &new_doc,
        &options,
        None,
        crate::align::Budget::expired(),
    );
    assert!(doc_res.text.contains("%DIFDELCMD < \\begin{itemize}"));
    for anchor in &doc_res.anchors {
        assert_eq!(
            doc_res.text[anchor.output..anchor.output + anchor.len],
            new_doc[anchor.source..anchor.source + anchor.len]
        );
    }
}

#[test]
fn citation_markup_off_still_marks_cleveref_and_siunitx() {
    let options = crate::Options {
        citation_markup: crate::CitationMarkup::Off,
        ..crate::Options::default()
    };
    let old = "See \\cite{a}, \\cref{eq:1}, and \\qty{1}{m}.\n";
    let new = "See \\cite{b}, \\cref{eq:2}, and \\qty{2}{m}.\n";
    let result = crate::diff(old, new, &options).text;
    assert!(result.contains("%DIFDELCMD < \\cite{a}"), "{result}");
    assert!(!result.contains("\\DIFdelFL{\\cite{a}}"), "{result}");
    assert!(!result.contains("\\DIFaddFL{\\cite{b}}"), "{result}");
    assert!(result.contains("\\DIFdelFL{\\cref{eq:1}}"), "{result}");
    assert!(result.contains("\\DIFaddFL{\\cref{eq:2}}"), "{result}");
    assert!(result.contains("\\DIFdelFL{\\qty{1}{m}}"), "{result}");
    assert!(result.contains("\\DIFaddFL{\\qty{2}{m}}"), "{result}");
}

#[test]
fn unclosed_inline_math_is_commented_out_instead_of_wrapped() {
    let old = "$a\n\nkeep\n";
    let new = "keep\n";
    let result = crate::diff(old, new, &crate::Options::default()).text;
    assert!(!result.contains("\\DIFdel{$a}"), "{result}");
    assert!(result.contains("%DIFDELCMD < $a"), "{result}");
}

#[test]
fn does_not_show_deleted_text_with_a_removed_control_symbol() {
    let old = "\\documentclass{article}\n\\newcommand\\?{x}\n\\begin{document}\nSee \\(a\\?\\) here.\n\\end{document}\n";
    let new = "\\documentclass{article}\n\\begin{document}\nSee \\(b\\) here.\n\\end{document}\n";
    let out = crate::diff(old, new, &crate::Options::default()).text;
    assert!(!out.contains("\\DIFdelFL{\\(a\\?\\)}"), "{out}");
    assert!(!out.contains("\\DIFdel{\\(a\\?\\)}"), "{out}");
}

#[test]
fn marks_links_of_commands_that_the_body_defines() {
    let old = "\\documentclass{article}\n\\begin{document}\n\\let\\Re\\ref\nSee \\(a\\) here.\n\\end{document}\n";
    let new = "\\documentclass{article}\n\\begin{document}\n\\let\\Re\\ref\nSee \\(a + \\Re{s}\\) here.\n\\end{document}\n";
    let out = crate::diff(old, new, &crate::Options::default()).text;
    assert!(
        out.contains("\\DIFlinksnext%DIFAUXCMD\n\\DIFaddFL{\\(a + \\Re{s}\\) }"),
        "{out}"
    );
}

#[test]
fn shows_deleted_accents_when_an_active_tilde_was_removed() {
    // `\def~` defines the active character `~`, not the accent `\~`.
    let old = "\\documentclass{article}\n\\def~{x}\n\\begin{document}\nSe\\~{n}or here.\n\\end{document}\n";
    let new = "\\documentclass{article}\n\\begin{document}\nSir here.\n\\end{document}\n";
    let out = crate::diff(old, new, &crate::Options::default()).text;
    assert!(out.contains("\\DIFdel{Se\\~{n}or }"), "{out}");
}

#[test]
fn marks_links_of_preamble_commands_in_front_matter() {
    let old = "\\documentclass{article}\n\\usepackage{hyperref}\n\\let\\Re\\ref\n\\title{Old}\n\\begin{document}\n\\maketitle\nText.\n\\end{document}\n";
    let new = "\\documentclass{article}\n\\usepackage{hyperref}\n\\let\\Re\\ref\n\\title{\\(\\Re{s}\\)}\n\\begin{document}\n\\maketitle\nText.\n\\end{document}\n";
    let out = crate::diff(old, new, &crate::Options::default()).text;
    // The repeated title is one line, so the marker stands inline.
    let repeat = out
        .lines()
        .find(|l| l.starts_with("\\title{") && l.ends_with("%DIFAUXCMD"))
        .expect("the title should be repeated");
    assert!(repeat.contains("\\DIFlinksnext\\DIF"), "{repeat}");
}

// --- Images ----------------------------------------------------------------------

mod images {
    use crate::graphics::{Graphics, resolve_text};
    use crate::project::MemoryFiles;
    use crate::{GraphicsMarkup, Options, diff, diff_with_graphics};

    fn document(body: &str) -> String {
        format!(
            "\\documentclass{{article}}\n\\usepackage{{graphicx}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n"
        )
    }

    /// Compares two bodies whose images load `old_files` and `new_files`.
    fn compare(
        old: &str,
        new: &str,
        old_files: &[(&str, &str)],
        new_files: &[(&str, &str)],
        markup: GraphicsMarkup,
    ) -> (String, String, crate::Diff) {
        let (old, new) = (document(old), document(new));
        let graphics = Graphics {
            old: resolve_text(&old, &MemoryFiles::from_slice(old_files), None).resolutions,
            new: resolve_text(&new, &MemoryFiles::from_slice(new_files), None).resolutions,
            old_images_dir: Some("difftexr-graphics".to_owned()),
        };
        let options = Options {
            graphics_markup: markup,
            ..Options::default()
        };
        let result = diff_with_graphics(&old, &new, &options, &graphics);
        (old, new, result)
    }

    fn assert_anchors(new: &str, result: &crate::Diff) {
        for anchor in &result.anchors {
            assert_eq!(
                result.text[anchor.output..anchor.output + anchor.len],
                new[anchor.source..anchor.source + anchor.len],
                "{anchor:?}"
            );
        }
    }

    #[test]
    fn a_changed_file_on_an_unchanged_line_is_framed() {
        let body = "Before \\includegraphics[width=3cm]{fig} after.";
        let (_, new, result) = compare(
            body,
            body,
            &[("fig.png", "old")],
            &[("fig.png", "new")],
            GraphicsMarkup::NewOnly,
        );
        assert!(result.uses_graphics);
        assert!(
            result.text.contains("\\DIFgraphicsnew"),
            "the extension defines it"
        );
        let expected = "Before \\DIFdelbegin %DIFDELCMD < \\includegraphics[width=3cm]{fig} %%%\n\
                        \\DIFdelend \\DIFaddbegin %\n\\DIFgraphicsnext%DIFAUXCMD\n\
                        \\DIFaddFL{\\includegraphics[width=3cm]{fig}}\\DIFaddFL{ }\\DIFaddend after.";
        assert!(result.text.contains(expected), "{}", result.text);
        assert_anchors(&new, &result);
    }

    #[test]
    fn unchanged_files_and_text_only_comparisons_give_todays_output() {
        let body = "Before \\includegraphics{fig} after.";
        let plain = diff(&document(body), &document(body), &Options::default());
        for (old_files, markup) in [
            (&[("fig.png", "same")][..], GraphicsMarkup::NewOnly),
            (&[("fig.png", "old")][..], GraphicsMarkup::None),
        ] {
            let (_, _, result) = compare(body, body, old_files, &[("fig.png", "same")], markup);
            assert_eq!(result.text, plain.text);
            assert!(!result.uses_graphics);
        }
        // `diff` never frames, even an added image.
        let added = diff(
            &document("One."),
            &document("One. \\includegraphics{fig} two."),
            &Options::default(),
        );
        assert!(!added.uses_graphics);
        assert!(!added.text.contains("DIFgraphics"));
    }

    #[test]
    fn a_renamed_file_is_not_framed_but_a_renamed_and_edited_one_is() {
        let (old, new) = ("A \\includegraphics{a} b.", "A \\includegraphics{b} b.");
        let (_, _, renamed) = compare(
            old,
            new,
            &[("a.png", "x")],
            &[("b.png", "x")],
            GraphicsMarkup::NewOnly,
        );
        assert!(
            !renamed.text.contains("\\DIFgraphicsnext"),
            "{}",
            renamed.text
        );
        let (_, new_text, edited) = compare(
            old,
            new,
            &[("a.png", "x")],
            &[("b.png", "y")],
            GraphicsMarkup::NewOnly,
        );
        assert!(edited.text.contains("\\DIFgraphicsnext"), "{}", edited.text);
        assert_anchors(&new_text, &edited);
        // A changed option shows, whatever the files are.
        let (_, _, options) = compare(
            "A \\includegraphics[width=1cm]{a} b.",
            "A \\includegraphics[width=2cm]{a} b.",
            &[("a.png", "x")],
            &[("a.png", "x")],
            GraphicsMarkup::NewOnly,
        );
        assert!(
            options.text.contains("\\DIFgraphicsnext"),
            "{}",
            options.text
        );
    }

    #[test]
    fn an_added_image_is_framed_outside_difadd() {
        let (_, new, result) = compare(
            "One.",
            "One.\n\nText with \\includegraphics{fig} and \\textbf{\\includegraphics{fig}} inline.",
            &[],
            &[("fig.png", "x")],
            GraphicsMarkup::NewOnly,
        );
        let body = &result.text[result.text.find("\\begin{document}").unwrap()..];
        assert_eq!(body.matches("\\DIFgraphicsnext").count(), 2, "{body}");
        // No prefix line stands inside \DIFadd{...}, where ulem works.
        for (i, _) in body.match_indices("\\DIFgraphicsnext") {
            let before = &body[..i];
            let inside = before
                .rfind("\\DIFadd{")
                .is_some_and(|o| !before[o..].contains('}'));
            assert!(!inside, "{body}");
        }
        assert_anchors(&new, &result);
    }

    #[test]
    fn nested_incomplete_and_repeated_images_get_no_broken_markup() {
        let files = (
            &[("a.png", "old"), ("b.png", "old"), ("fig.png", "old")][..],
            &[("a.png", "new"), ("b.png", "new"), ("fig.png", "new")][..],
        );
        for body in [
            "X \\includegraphics[width={\\widthof{\\includegraphics{a}}}]{b} y.",
            "X \\includegraphics[0,0][10,10]{fig} y.",
            "\\multido{}{2}{\\includegraphics{fig}} y.",
        ] {
            let (_, new, result) = compare(body, body, files.0, files.1, GraphicsMarkup::NewOnly);
            assert_anchors(&new, &result);
            let body_text = &result.text[result.text.find("\\begin{document}").unwrap()..];
            if body.contains("[0,0]") || body.contains("multido") {
                assert!(!body_text.contains("DIFgraphics"), "{body_text}");
            } else {
                assert_eq!(
                    body_text.matches("\\DIFgraphicsnext").count(),
                    1,
                    "{body_text}"
                );
            }
        }
    }

    #[test]
    fn an_added_copy_of_an_existing_image_is_framed_where_it_is_added() {
        let files = [("fig.png", "same")];
        for new in [
            "Added \\includegraphics{fig} first.\n\nA \\includegraphics{fig} end.",
            "A \\includegraphics{fig} end.\n\nAdded \\includegraphics{fig} last.",
        ] {
            let (_, new_text, result) = compare(
                "A \\includegraphics{fig} end.",
                new,
                &files,
                &files,
                GraphicsMarkup::NewOnly,
            );
            let body = &result.text[result.text.find("\\begin{document}").unwrap()..];
            assert_eq!(body.matches("\\DIFgraphicsnext").count(), 1, "{body}");
            let framed = body.find("\\DIFgraphicsnext").unwrap();
            assert!(body[..framed].contains("Added"), "{body}");
            assert_anchors(&new_text, &result);
        }
    }

    #[test]
    fn renames_and_unknown_copies_do_not_hide_frames() {
        // A copy in a loop, whose file is unknown, does not hide the change
        // of an ordinary copy.
        let body = "{\\multido{}{2}{\\includegraphics{fig}}}\n\nA \\includegraphics{fig} b.";
        let (_, _, result) = compare(
            body,
            body,
            &[("fig.png", "old")],
            &[("fig.png", "new")],
            GraphicsMarkup::NewOnly,
        );
        let text = &result.text[result.text.find("\\begin{document}").unwrap()..];
        assert_eq!(text.matches("\\DIFgraphicsnext").count(), 1, "{text}");

        // An unchanged image with the same contents does not use up the
        // rename of another one.
        let same = [("a.png", "x"), ("b.png", "x"), ("c.png", "x")];
        let (_, _, result) = compare(
            "A \\includegraphics{a}\n\nB \\includegraphics{b}",
            "A \\includegraphics{a}\n\nB \\includegraphics{c}",
            &same,
            &same,
            GraphicsMarkup::NewOnly,
        );
        let text = &result.text[result.text.find("\\begin{document}").unwrap()..];
        assert!(!text.contains("\\DIFgraphicsnext"), "{text}");

        // A deleted image elsewhere does not hide the frame of an added copy
        // of an image that stays.
        let (_, _, result) = compare(
            "A \\includegraphics{a}\n\nB \\includegraphics{b}",
            "New \\includegraphics{a}\n\nA \\includegraphics{a}",
            &same,
            &same,
            GraphicsMarkup::NewOnly,
        );
        let text = &result.text[result.text.find("\\begin{document}").unwrap()..];
        assert_eq!(text.matches("\\DIFgraphicsnext").count(), 1, "{text}");
    }

    #[test]
    fn both_shows_a_copy_of_the_old_image() {
        let body = "A \\includegraphics[width=2cm,page=2,trim=1 2 3 4,clip]{fig} b.";
        let (_, new, result) = compare(
            body,
            body,
            &[("fig.png", "old")],
            &[("fig.png", "new")],
            GraphicsMarkup::Both,
        );
        assert_eq!(result.old_images.len(), 1);
        let image = &result.old_images[0];
        assert_eq!(image.source, std::path::PathBuf::from("fig.png"));
        assert!(image.name.ends_with(".png"));
        let line = format!(
            "\\DIFgraphicsboth{{\\DIFgraphicsold[page=2,trim=1 2 3 4,clip]{{difftexr-graphics/{}}}}}%DIFAUXCMD\n",
            image.name
        );
        assert!(result.text.contains(&line), "{}", result.text);
        assert_anchors(&new, &result);
        // An added image has no old file to show.
        let (_, _, added) = compare(
            "A.",
            "A \\includegraphics{fig}.",
            &[],
            &[("fig.png", "new")],
            GraphicsMarkup::Both,
        );
        assert!(added.old_images.is_empty());
        assert!(
            added.text.contains("\\DIFgraphicsnext%DIFAUXCMD"),
            "{}",
            added.text
        );
    }

    /// Returns the old files that the output shows, in order, as the names
    /// of the old images in `files` whose copies they are.
    fn shown_old_files(result: &crate::Diff, files: &[(&str, &str)]) -> Vec<String> {
        let name = |copy: &str| {
            let image = result.old_images.iter().find(|i| i.name == copy).unwrap();
            let path = image.source.to_string_lossy().into_owned();
            files.iter().find(|(p, _)| *p == path).unwrap().0.to_owned()
        };
        result
            .text
            .match_indices("difftexr-graphics/")
            .map(|(at, prefix)| {
                let rest = &result.text[at + prefix.len()..];
                name(&rest[..rest.find('}').unwrap()])
            })
            .collect()
    }

    #[test]
    fn both_shows_the_old_image_that_an_image_with_another_name_replaces() {
        let old_files = [("a.png", "a"), ("b.png", "b"), ("keep.png", "keep")];
        let new_files = [("c.png", "c"), ("d.png", "d"), ("keep.png", "keep")];
        let figure = |name: &str, caption: &str| {
            format!(
                "\\begin{{figure}}\n\\includegraphics[width=2cm,page=3]{{{name}}}\n\\caption{{{caption}}}\n\\end{{figure}}\n"
            )
        };
        // Both the image of the figure and its caption changed.
        let old = figure("a", "The old plot.") + "\n" + &figure("keep", "Kept.");
        let new = figure("c", "A new plot of something else.") + "\n" + &figure("keep", "Kept.");
        let (_, new_text, result) =
            compare(&old, &new, &old_files, &new_files, GraphicsMarkup::Both);
        assert_eq!(shown_old_files(&result, &old_files), ["a.png"]);
        assert!(
            result
                .text
                .contains("\\DIFgraphicsold[page=3]{difftexr-graphics/"),
            "{}",
            result.text
        );
        assert_anchors(&new_text, &result);
        // With `new-only`, the image is framed and nothing more.
        let (_, _, framed) = compare(&old, &new, &old_files, &new_files, GraphicsMarkup::NewOnly);
        assert!(framed.old_images.is_empty());
        assert!(framed.text.contains("\\DIFgraphicsnext%DIFAUXCMD"));

        // Images between the same unchanged images are paired in order, and
        // extra new images are only framed.
        let (_, _, result) = compare(
            "\\includegraphics{a} \\includegraphics{b} \\includegraphics{keep}",
            "\\includegraphics{c} \\includegraphics{d} \\includegraphics{e} \\includegraphics{keep}",
            &old_files,
            &[new_files.as_slice(), &[("e.png", "e")]].concat(),
            GraphicsMarkup::Both,
        );
        assert_eq!(shown_old_files(&result, &old_files), ["a.png", "b.png"]);
        let body = &result.text[result.text.find("\\begin{document}").unwrap()..];
        assert_eq!(body.matches("\\DIFgraphicsnext").count(), 1, "{body}");
    }

    #[test]
    fn both_pairs_only_images_that_are_gone_and_look_different() {
        let old_files = [("a.png", "a"), ("w.png", "w"), ("keep.png", "keep")];
        // An image that moved past another one is still there, so it does
        // not count as replaced.
        let (_, _, result) = compare(
            "\\includegraphics{a} \\includegraphics{keep}",
            "\\includegraphics{keep} \\includegraphics{c} \\includegraphics{a}",
            &old_files,
            &[("a.png", "a"), ("c.png", "c"), ("keep.png", "keep")],
            GraphicsMarkup::Both,
        );
        assert!(result.old_images.is_empty(), "{}", result.text);
        // A new width with the same file would show the same picture twice.
        let (_, _, result) = compare(
            "\\includegraphics[width=1cm]{w}",
            "\\includegraphics[width=2cm]{w}",
            &old_files,
            &[("w.png", "w")],
            GraphicsMarkup::Both,
        );
        assert!(result.old_images.is_empty(), "{}", result.text);
        assert!(result.text.contains("\\DIFgraphicsnext%DIFAUXCMD"));
        // Another page of the same file is another picture.
        let (_, _, result) = compare(
            "\\includegraphics[page=1]{w}",
            "\\includegraphics[page=2]{w}",
            &old_files,
            &[("w.png", "w")],
            GraphicsMarkup::Both,
        );
        assert_eq!(shown_old_files(&result, &old_files), ["w.png"]);
        // A rename keeps its old image, so another new image is not paired
        // with that one, also when an unchanged image stands between them.
        for new in [
            "\\includegraphics{renamed} \\includegraphics{c} \\includegraphics{keep}",
            "\\includegraphics{c} \\includegraphics{keep} \\includegraphics{renamed}",
        ] {
            let (_, _, result) = compare(
                "\\includegraphics{a} \\includegraphics{keep}",
                new,
                &old_files,
                &[("renamed.png", "a"), ("c.png", "c"), ("keep.png", "keep")],
                GraphicsMarkup::Both,
            );
            assert!(result.old_images.is_empty(), "{new}: {}", result.text);
        }
        // An image whose name the new version still has is not replaced,
        // even if fewer copies of it are left.
        let (_, _, result) = compare(
            "\\includegraphics{a} \\includegraphics{a} \\includegraphics{keep}",
            "\\includegraphics{c} \\includegraphics{d} \\includegraphics{keep} \\includegraphics{a}",
            &old_files,
            &[
                ("a.png", "a"),
                ("c.png", "c"),
                ("d.png", "d"),
                ("keep.png", "keep"),
            ],
            GraphicsMarkup::Both,
        );
        assert!(result.old_images.is_empty(), "{}", result.text);
    }

    #[test]
    fn both_lines_images_up_by_name_and_skips_nested_ones() {
        // `b` keeps its name and gets a new file, so it lines up with its old
        // version. Old `a` before it and new `c` after it are not paired.
        let (_, _, result) = compare(
            "\\includegraphics{a}\n\n\\includegraphics{b}",
            "\\includegraphics{b}\n\n\\includegraphics{c}",
            &[("a.png", "a"), ("b.png", "b")],
            &[("b.png", "b, edited"), ("c.png", "c")],
            GraphicsMarkup::Both,
        );
        let old_files = [("a.png", "a"), ("b.png", "b")];
        assert_eq!(shown_old_files(&result, &old_files), ["b.png"]);
        // The image in the options of `outer` is written with it, so it is
        // not paired with `c`, which replaces `b`.
        let old_files = [("outer.png", "o"), ("inner.png", "i"), ("b.png", "b")];
        let (_, _, result) = compare(
            "\\includegraphics[width={\\widthof{\\includegraphics{inner}}}]{outer} \\includegraphics{b}",
            "\\includegraphics{replacement} \\includegraphics{c}",
            &old_files,
            &[("replacement.png", "r"), ("c.png", "c")],
            GraphicsMarkup::Both,
        );
        assert_eq!(shown_old_files(&result, &old_files), ["outer.png", "b.png"]);
        // An image in the options of another one does not rename `a`, so `a`
        // is still replaced by `replacement`, and `b` by `c`.
        let old_files = [("a.png", "a"), ("b.png", "b")];
        let (_, _, result) = compare(
            "\\includegraphics{a} \\includegraphics{b}",
            "\\includegraphics[width={\\widthof{\\includegraphics{renamed}}}]{replacement} \\includegraphics{c}",
            &old_files,
            &[
                ("renamed.png", "a"),
                ("replacement.png", "r"),
                ("c.png", "c"),
            ],
            GraphicsMarkup::Both,
        );
        assert_eq!(shown_old_files(&result, &old_files), ["a.png", "b.png"]);
        // The same holds when the image in the options keeps the old name.
        let (_, _, result) = compare(
            "\\includegraphics{a} \\includegraphics{b}",
            "\\includegraphics[width={\\widthof{\\includegraphics{a}}}]{replacement} \\includegraphics{c}",
            &old_files,
            &[("a.png", "a"), ("replacement.png", "r"), ("c.png", "c")],
            GraphicsMarkup::Both,
        );
        assert_eq!(shown_old_files(&result, &old_files), ["a.png", "b.png"]);
        // An old image in the options of `outer` keeps `c` from being framed,
        // but `c` still takes its place in the order, so `d` replaces `b`.
        let old_files = [("outer.png", "o"), ("c.png", "c"), ("b.png", "b")];
        let (_, _, result) = compare(
            "\\includegraphics[width={\\widthof{\\includegraphics{c}}}]{outer} \\includegraphics{b}",
            "\\includegraphics{c} \\includegraphics{d}",
            &old_files,
            &[("c.png", "c"), ("d.png", "d")],
            GraphicsMarkup::Both,
        );
        assert_eq!(shown_old_files(&result, &old_files), ["b.png"]);
        // A new image in the options of another one does not keep `renamed`
        // from renaming `a`, so `d` replaces `b`.
        let old_files = [("a.png", "a"), ("keep.png", "keep"), ("b.png", "b")];
        let (_, _, result) = compare(
            "\\includegraphics{a} \\includegraphics{keep} \\includegraphics{b}",
            "\\includegraphics[width={\\widthof{\\includegraphics{a}}}]{c} \\includegraphics{keep} \\includegraphics{renamed} \\includegraphics{d}",
            &old_files,
            &[
                ("a.png", "a"),
                ("c.png", "c"),
                ("keep.png", "keep"),
                ("renamed.png", "a"),
                ("d.png", "d"),
            ],
            GraphicsMarkup::Both,
        );
        assert_eq!(shown_old_files(&result, &old_files), ["b.png"]);
        let old_files = [("a.png", "a"), ("b.png", "b")];
        // A rename uses up one copy of `a` only, so `c` and `d` replace the
        // other copy and `b`.
        let (_, _, result) = compare(
            "\\includegraphics{a} \\includegraphics{a} \\includegraphics{b}",
            "\\includegraphics{renamed} \\includegraphics{c} \\includegraphics{d}",
            &old_files,
            &[("renamed.png", "a"), ("c.png", "c"), ("d.png", "d")],
            GraphicsMarkup::Both,
        );
        assert_eq!(shown_old_files(&result, &old_files), ["a.png", "b.png"]);
    }

    #[test]
    fn images_in_mathematics_are_not_framed() {
        let body = "$x \\includegraphics{fig}$";
        let (_, _, result) = compare(
            body,
            body,
            &[("fig.png", "old")],
            &[("fig.png", "new")],
            GraphicsMarkup::NewOnly,
        );
        assert!(!result.uses_graphics, "{}", result.text);
    }

    #[test]
    fn a_changed_file_is_framed_whenever_the_text_comparison_sees_no_change() {
        for (old, new) in [
            (
                "\\includegraphics[trim={1 2 3 4 }]{fig}",
                "\\includegraphics[trim={1 2 3 4}]{fig}",
            ),
            (
                "\\includegraphics[width=1cm,\n  angle=90]{fig}",
                "\\includegraphics[width=1cm, angle=90]{fig}",
            ),
            (
                "\\includegraphics[width=2cm]{fig}",
                "\\includegraphics[width=2cm % size\n]{fig}",
            ),
        ] {
            let (_, _, result) = compare(
                old,
                new,
                &[("fig.png", "old")],
                &[("fig.png", "new")],
                GraphicsMarkup::NewOnly,
            );
            assert!(
                result.text.contains("\\DIFgraphicsnext%"),
                "{old}: {}",
                result.text
            );
        }
    }

    #[test]
    fn images_whose_names_differ_only_in_spaces_are_not_framed_when_unchanged() {
        let body = "\\includegraphics{a b} and \\includegraphics{a  b}";
        let files = [("a b.png", "A"), ("a  b.png", "B")];
        let (_, _, result) = compare(body, body, &files, &files, GraphicsMarkup::NewOnly);
        assert!(
            !result.text.contains("\\DIFgraphicsnext%"),
            "{}",
            result.text
        );
    }

    #[test]
    fn an_unchanged_image_in_rewritten_text_is_not_framed() {
        let files = [("fig.png", "same"), ("other.png", "same too")];
        for (old, new) in [
            (
                "\\fbox{\\includegraphics{fig}}",
                "\\framebox{\\includegraphics{fig}}",
            ),
            (
                "One sentence about it. \\includegraphics{fig} And more.",
                "A wholly different paragraph now. \\includegraphics{fig} Even more.",
            ),
        ] {
            let (_, _, result) = compare(old, new, &files, &files, GraphicsMarkup::NewOnly);
            assert!(
                !result.text.contains("\\DIFgraphicsnext%"),
                "{}",
                result.text
            );
        }
        // A copy that the old version did not have is framed.
        let (_, _, result) = compare(
            "\\includegraphics{fig}",
            "\\includegraphics{fig} New text \\includegraphics{fig}",
            &files,
            &files,
            GraphicsMarkup::NewOnly,
        );
        assert_eq!(
            result.text.matches("\\DIFgraphicsnext%").count(),
            1,
            "{}",
            result.text
        );
    }
}
