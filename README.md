# difftexr

difftexr compares two versions of a LaTeX document and writes a third
document that shows what changed. It does the same job as
[latexdiff](https://ctan.org/pkg/latexdiff) and uses the same markup, so the
output compiles with pdflatex, XeLaTeX, LuaLaTeX, tectonic and texpresso, and
`latexrevise` can accept or reject the changes.

It is written in Rust and is much faster than latexdiff. On a 220 KB document
with about 5% of paragraphs changed, difftexr took 30 ms and latexdiff took
133 s.

## Usage

```sh
difftexr old.tex new.tex -o diff.tex
pdflatex diff.tex          # or: tectonic diff.tex
```

To compare against a git revision, give the main file and the revision.
The new version is the file as it is now, or the revision given with `--to`:

```sh
difftexr --git HEAD~3 --flatten main.tex -o diff.tex
difftexr --git v1.0 --to v2.0 --flatten main.tex -o diff.tex
```

Options:

- `--flatten`: inline the files included with `\input`, `\include` and
  `\subfile`, for both versions, before comparing. Paths are relative to the
  directory of the main file, as in LaTeX, and `\includeonly` is respected.
  With `--git`, every included file is read from the revision too.
- `--git REVISION`, `--to REVISION`: see above.
- `-o, --output FILE`: write to `FILE` instead of standard output.
- `--style underline|cfont`: how changes look. `underline` (the default, as in
  latexdiff) shows added text in blue with a wavy underline and deleted text
  in red, struck out. `cfont` uses only colour and font changes.
- `--no-citation-markup`: leave citations out of the markup. By default a
  changed citation such as `\cite{a}` → `\cite{b}` is marked as a whole.
  In the `underline` style, citations, cross references from `cleveref` and
  the contents of floats are marked by colour only, because the `ulem`
  package that draws the lines cannot handle them.

If `new.tex` has no `\begin{document}`, difftexr treats it as a fragment and
prints a warning. The document that includes the output must then define
the `\DIF...` commands.

## SyncTeX

SyncTeX lets a PDF viewer jump from a place in the PDF to the line of the
source that produced it, and back. For a marked-up PDF, that source would be
the generated `diff.tex`. `difftexr synctex` changes this so that the viewer
jumps to and from the files you edit instead, even with `--flatten`:

```sh
difftexr --git HEAD --flatten main.tex -o diff.tex   # also writes diff.difftexr-map
pdflatex -synctex=1 diff.tex                        # or: tectonic --synctex diff.tex
difftexr synctex diff.synctex.gz
```

Then open `diff.pdf` in a viewer with SyncTeX support, such as zathura,
Okular, Skim or Sioyek, and set it up for your editor as usual. Clicking
added or unchanged text leads to its line; clicking deleted text leads to
the place where it was removed. `difftexr synctex` must run again after each
compilation, because compiling replaces the SyncTeX file.

## Live preview with texpresso

[texpresso](https://github.com/let-def/texpresso) renders a LaTeX
document while you type in your editor. `difftexr texpresso` sits between the
editor and texpresso, so that texpresso renders the changes against a git
revision instead:

```sh
difftexr texpresso --git HEAD~1 -- main.tex    # in place of: texpresso main.tex
```

Everything after `--` goes to texpresso. difftexr gives texpresso a marked-up
version of each `.tex` file of the document: the text in the editor, or on
the disk for files that the editor has not opened, compared with the same
file in the git revision. It updates the marked-up version after each edit.
Line numbers in SyncTeX messages are translated in both directions, so a
click in the rendered page leads to the right line of the file you edit, and
forward search from the editor finds the right place in the page.

Editor plugins usually start texpresso themselves. For them, the Nix package
also installs `difftexr-texpresso`, which takes exactly texpresso's
arguments. Set it as the plugin's texpresso program, and choose the revision
and style with environment variables:

| Variable            | Meaning                               | Default     |
| ------------------- | ------------------------------------- | ----------- |
| `DIFFTEXR_GIT`       | the git revision to compare with      | `HEAD`      |
| `DIFFTEXR_STYLE`     | `underline` or `cfont`                | `underline` |
| `DIFFTEXR_TEXPRESSO` | the texpresso program to start        | `texpresso` |

Messages in texpresso's log, such as the line of a TeX error, refer to the
marked-up text, not to the file you edit.

## Live preview with other viewers



`--watch` keeps difftexr running. Each time one of the files it read changes
on the disk, it compares again and replaces the output file, but only if the
result changed. The output is written to a temporary file first and then
renamed, so a viewer never sees half a file. `--watch` needs `-o`.

```sh
difftexr --watch --git HEAD --flatten main.tex -o diff.tex
```

To compile the result whenever it changes, run a file watcher next to it,
for example [watchexec](https://github.com/watchexec/watchexec):

```sh
watchexec --watch diff.tex -- sh -c 'tectonic --synctex diff.tex && difftexr synctex diff.synctex.gz'
```

For [texpresso](https://github.com/let-def/texpresso), whose documentation
does not say that it notices changes on the disk by itself, its editor
protocol has a `(rescan)` command that reloads changed files. Sending it on
each change should work, though this has not been tested yet:

```sh
watchexec --postpone --watch diff.tex -- echo '(rescan)' | texpresso diff.tex
```

A proxy that updates the diff while you type in an editor with texpresso is
planned.

## How it works

difftexr parses both files into a tree of commands, groups and environments.
It matches paragraphs first, then compares changed paragraphs word by word,
and continues inside commands and environments that kept their shape. Lists,
tables, floats and display mathematics each have their own rules, so that
the output stays valid LaTeX:

- Text that cannot be typeset safely inside markup, such as a deleted
  `\label` or a deleted table row, is commented out on `%DIFDELCMD` lines.
- Deleted equations are shown without a number.
- A table whose column layout changed is shown as a new table.
- Unchanged parts of the new document are copied byte for byte.

## Development

The flake provides a development shell with Rust, TeX Live and tectonic:

```sh
nix develop
cargo test       # unit and snapshot tests
cargo build
DIFFTEXR=target/debug/difftexr bash scripts/check-fixtures.sh
                 # compile every fixture and check latexrevise
nix flake check  # all of the above, in the Nix sandbox
```

Each directory in `tests/fixtures/` holds an `old.tex` and a `new.tex`. The
snapshot test stores the output in `tests/snapshots/`; review changes with
`cargo insta review`.

## License

Copyright (C) 2026 mmazelanik

difftexr is free software: you can redistribute it and/or modify it under the
terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version. See [LICENSE](LICENSE) for the full text.
