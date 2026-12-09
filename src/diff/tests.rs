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
