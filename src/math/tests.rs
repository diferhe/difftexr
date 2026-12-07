use super::*;

/// Applies the steps to give the marked-up body, in a simple notation:
/// `[-x-]` for deleted, `{+x+}` for added, `(-x-)` for hidden,
/// `<&>` for a separator and `<\nonumber>` for an auxiliary command.
fn render(old: &str, new: &str, ops: &[Op]) -> String {
    let mut out = String::new();
    for op in ops {
        match op {
            Op::Copy(r) => out.push_str(&new[r.clone()]),
            Op::Delete(r) => out.push_str(&format!("[-{}-]", &old[r.clone()])),
            Op::DeleteHidden(r) => out.push_str(&format!("(-{}-)", &old[r.clone()])),
            Op::DeleteSeparator { live, .. } => out.push_str(&format!("<{live}>")),
            Op::DeleteAux(command) => out.push_str(&format!("<{command}>")),
            Op::Add(r) => out.push_str(&format!("{{+{}+}}", &new[r.clone()])),
            Op::AddRaw(r) => out.push_str(&format!("{{={}=}}", &new[r.clone()])),
        }
    }
    out
}

fn open_budget() -> Budget {
    Budget::new(None)
}

fn fine(old: &str, new: &str, env: Option<&str>) -> Option<String> {
    let analysis = analyse(old, 0..old.len(), new, 0..new.len(), env, open_budget())?;
    Some(render(old, new, &analysis.ops))
}

#[test]
fn marks_a_changed_script_with_its_base() {
    assert_eq!(
        fine("E = mc^2", "E = mc^3", None).unwrap(),
        "E = m[-c^2-]{+c^3+}"
    );
}

#[test]
fn compares_braced_scripts_and_fractions_from_the_inside() {
    assert_eq!(fine("x^{2n}", "x^{2m}", None).unwrap(), "x^{2[-n-]{+m+}}");
    assert_eq!(
        fine("\\frac{a+b}{c}", "\\frac{a+d}{c}", None).unwrap(),
        "\\frac{a+[-b-]{+d+}}{c}"
    );
    assert_eq!(
        fine("\\left( a + b \\right)", "\\left( a + c \\right)", None).unwrap(),
        "\\left( a + [-b-]{+c+} \\right)"
    );
}

#[test]
fn keeps_commands_with_their_lookahead_arguments() {
    // physics' \cos(x) and an unknown macro with a group stay whole.
    assert_eq!(
        fine("a + \\cos(x)", "a + \\cos(y)", None).unwrap(),
        "a + [-\\cos(x)-]{+\\cos(y)+}"
    );
    assert_eq!(
        fine("\\bigl( a", "\\bigl[ a", None).unwrap(),
        "[-\\bigl(-]{+\\bigl[+} a"
    );
}

#[test]
fn refuses_what_cannot_be_marked_safely() {
    assert!(fine("\\frac12 + a", "\\frac13 + a", None).is_none());
    assert!(fine("a \\over b + c", "a \\over d + c", None).is_none());
    // Inside braces, an infix command makes the group one unit.
    assert_eq!(
        fine("{a \\over b} + c", "{a \\over d} + c", None).unwrap(),
        "[-{a \\over b}-]{+{a \\over d}+} + c"
    );
    assert!(fine("\\sqrt x + a", "\\sqrt y + a", None).is_none());
    // A change to \middle cannot be shown.
    assert!(
        fine(
            "\\left( a \\middle| b \\right)",
            "\\left( a \\middle/ b \\right)",
            None
        )
        .is_none()
    );
}

#[test]
fn hides_deleted_labels_and_adds_new_ones_outside_markup() {
    assert_eq!(
        fine("a = b \\label{x}", "a = c \\label{y}", Some("equation")).unwrap(),
        "a = [-b-](- \\label{x}-){+c+}{= =}{=\\label{y}=}"
    );
}

#[test]
fn deletes_and_adds_rows_of_alignments() {
    let old = "x &= 1 \\\\\n  y &= 2\n";
    let new = "x &= 1\n";
    assert_eq!(
        fine(old, new, Some("align")).unwrap(),
        "x &= 1\n<\\\\>[-y-]<&>[-= 2-]<\\nonumber>"
    );
    let old = "x &= 1\n";
    let new = "x &= 1 \\\\\n  w &= 7\n";
    assert_eq!(
        fine(old, new, Some("align")).unwrap(),
        "x &= 1 {=\\\\=}{=\n  =}{+w+}{= =}{=&=}{+= 7+}\n"
    );
    // Rows of a multline cannot be added or deleted.
    assert!(fine("a \\\\ b", "a", Some("multline")).is_none());
}

#[test]
fn measures_how_much_changed() {
    let small = analyse("a+b+c+d", 0..7, "a+b+c+e", 0..7, None, open_budget()).unwrap();
    assert!(small.similarity > THRESHOLD, "{}", small.similarity);
    let large = analyse("a+b", 0..3, "x-y", 0..3, None, open_budget()).unwrap();
    assert!(large.similarity < THRESHOLD, "{}", large.similarity);
    // A changed script is a small change, not a change of the whole term.
    let script = analyse("x^{2}+y", 0..7, "x^{3}+y", 0..7, None, open_budget()).unwrap();
    assert!(script.similarity > THRESHOLD, "{}", script.similarity);
}

#[test]
fn fixes_found_in_review() {
    // A macro takes its argument after a space, so they stay together.
    assert_eq!(
        fine("\\foo {a}+b", "\\baz {a}+b", None).unwrap(),
        "[-\\foo {a}-]{+\\baz {a}+}+b"
    );
    assert!(fine("x^\\foo {a}+b", "x^\\baz {a}+b", None).is_none());
    // A comment removes the line break after it, so `a%` and `b` on
    // the next line are `ab`, not `a b`.
    assert_eq!(key("\\text{a% c\n  b}"), "\\text{ab}");
    assert!(
        fine("\\text{a% c\nb}+c", "\\text{a b}+c", None)
            .unwrap()
            .contains("[-")
    );
    // A changed line break cannot be declined.
    assert!(fine("a&=b\\\\[2pt]c&=d", "a&=b\\\\[4pt]c&=e", Some("align")).is_none());
    // An unchanged label does not make a changed equation look similar.
    let old = "a+b\\label{abcdefghijklmnopqrstuvwxyz}";
    let new = "x-y\\label{abcdefghijklmnopqrstuvwxyz}";
    let analysis = analyse(
        old,
        0..old.len(),
        new,
        0..new.len(),
        Some("equation"),
        open_budget(),
    )
    .unwrap();
    assert!(analysis.similarity < THRESHOLD, "{}", analysis.similarity);
}

#[test]
fn keeps_primes_and_limits_with_their_base() {
    assert_eq!(fine("f'(x)", "f''(x)", None).unwrap(), "[-f'-]{+f''+}(x)");
    assert_eq!(
        fine("\\sum\\limits_{k=1} a", "\\sum\\limits_{k=0} a", None).unwrap(),
        "\\sum\\limits_{k=[-1-]{+0+}} a"
    );
    // Digits stay together, and a script takes only what TeX gives it.
    assert_eq!(fine("x^23", "x^24", None).unwrap(), "[-x^23-]{+x^24+}");
}

#[test]
fn compares_only_what_is_mathematics() {
    // Text arguments are compared as a whole.
    assert_eq!(
        fine("a \\text{if } b", "a \\text{when } b", None).unwrap(),
        "a [-\\text{if }-]{+\\text{when }+} b"
    );
    // A declaration acts on the rest of its group, so a changed one
    // cannot go inside markup. An unchanged one stays where it is.
    assert!(fine("\\color{red} x + y", "\\color{blue} x + y", None).is_none());
    assert_eq!(
        fine("\\displaystyle x + y", "\\displaystyle x + z", None).unwrap(),
        "\\displaystyle x + [-y-]{+z+}"
    );
    // An unchanged \middle stays where it is.
    assert_eq!(
        fine(
            "\\left( a \\middle| b \\right)",
            "\\left( a \\middle| c \\right)",
            None
        )
        .unwrap(),
        "\\left( a \\middle| [-b-]{+c+} \\right)"
    );
}

#[test]
fn handles_comments_and_nested_environments() {
    // A comment that contains a brace does not confuse the grouping, and
    // an unchanged comment is kept.
    assert_eq!(
        fine("a % {note\n+ b", "a % {note\n+ c", None).unwrap(),
        "a % {note\n+ [-b-]{+c+}"
    );
    // A comment does not count as a change, so a changed one is taken
    // from the new version.
    assert_eq!(
        fine("a % one\n+ b", "a % two\n+ b", None).unwrap(),
        "a % two\n+ b"
    );
    assert_eq!(
        fine(
            "\\begin{cases} 0 & x < 0 \\\\ 1 & x \\geq 0 \\end{cases}",
            "\\begin{cases} 0 & x < 0 \\\\ 1 & x > 0 \\end{cases}",
            None
        )
        .unwrap(),
        "\\begin{cases} 0 & x < 0 \\\\ 1 & x [-\\geq-]{+>+} 0 \\end{cases}"
    );
}

#[test]
fn expired_deadline_gives_up_but_finishes_with_valid_steps() {
    // Only the first and the last term change, so the long unchanged middle
    // is found only by searching for it. With time left, the search finds
    // it. With the deadline already past, the search stops at once and the
    // middle counts as deleted and added. If the deadline were ignored, both
    // results would be the same.
    let middle = (0..100)
        .map(|i| format!("x_{{{i}}}"))
        .collect::<Vec<_>>()
        .join(" + ");
    let old = format!("a + {middle} + b");
    let new = format!("c + {middle} + d");
    let open = Budget::new(None);
    let expired = Budget::expired();

    let searched = analyse(&old, 0..old.len(), &new, 0..new.len(), None, open).unwrap();
    let given_up = analyse(&old, 0..old.len(), &new, 0..new.len(), None, expired).unwrap();
    assert!(searched.similarity > 0.9, "{}", searched.similarity);
    assert!(
        given_up.similarity < 0.5,
        "the expired deadline was not honoured: {}",
        given_up.similarity
    );

    // Giving up still writes every byte of the new source, in order.
    let mut cursor = 0;
    for op in &given_up.ops {
        if let Op::Copy(range) | Op::Add(range) | Op::AddRaw(range) = op {
            assert_eq!(range.start, cursor);
            cursor = range.end;
        }
    }
    assert_eq!(cursor, new.len());
}

#[test]
fn deep_nesting_falls_back_instead_of_overflowing_the_stack() {
    let deep_old = format!("{}a{}", "{".repeat(20_000), "}".repeat(20_000));
    let deep_new = format!("{}b{}", "{".repeat(20_000), "}".repeat(20_000));
    assert!(
        analyse(
            &deep_old,
            0..deep_old.len(),
            &deep_new,
            0..deep_new.len(),
            None,
            Budget::new(None),
        )
        .is_none()
    );

    let old_doc = format!("${deep_old}$");
    let new_doc = format!("${deep_new}$");
    let options = crate::Options {
        math_markup: crate::MathMarkup::Fine,
        ..crate::Options::default()
    };
    let diff = crate::diff(&old_doc, &new_doc, &options);
    assert!(diff.text.contains(&new_doc));
}
