<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-wordmark-dark.svg" />
    <img src="assets/logo-wordmark-light.svg" alt="difftexr" height="52" />
  </picture>
</h1>

**[Try it in your browser](https://diferhe.github.io/difftexr-web/)** ·
[Download](https://github.com/diferhe/difftexr/releases) ·
[Benchmarks](https://diferhe.github.io/difftexr/)

difftexr compares two versions of a LaTeX document and writes a third
document that shows what changed. It does the same job as
[latexdiff](https://ctan.org/pkg/latexdiff) and uses the same markup, so the
output compiles with pdflatex, XeLaTeX, LuaLaTeX, tectonic and texpresso, and
`latexrevise` can accept or reject the changes.

It is written in Rust and is much faster than latexdiff. On a 220 KB document
with about 5% of paragraphs changed, difftexr took 30 ms and latexdiff took
133 s. The [benchmark page](https://diferhe.github.io/difftexr/) shows
current timings for a set of typical cases, measured on each push to main.

## Installation

Each [release](https://github.com/diferhe/difftexr/releases) has an archive
with a ready-made binary for each system: Linux and macOS on x86_64 and
aarch64, and Windows on x86_64. A file named `SHA256SUMS` lists the checksum
of each archive. Check the archive you downloaded against it, for example
with `sha256sum --check --ignore-missing SHA256SUMS`, then unpack it and put
`difftexr` (or `difftexr.exe`) in a directory on your `PATH`. The Linux and
macOS archives also contain `difftexr-texpresso`, which is described in
[Live preview with texpresso](#live-preview-with-texpresso).

The Linux binaries run on any distribution with glibc 2.17 or later. The
macOS binaries are not signed. If macOS refuses to run one that you
downloaded with a browser, remove its quarantine flag with
`xattr -d com.apple.quarantine difftexr`.

With Nix (with the `nix-command` and `flakes` features on), on Linux or
macOS, run a release from the flake, or install it into your profile:

```sh
nix run github:diferhe/difftexr/v0.1.0 -- old.tex new.tex -o diff.tex
nix profile install github:diferhe/difftexr/v0.1.0
```

Leave out `/v0.1.0` to get the latest version from the main branch.

With Cargo, Rust 1.88 or later builds it from the repository. Rust needs a
C linker as well, which on Windows comes with the Visual Studio C++ Build
Tools:

```sh
cargo install --locked --git https://github.com/diferhe/difftexr --tag v0.1.0
```

difftexr itself needs nothing else to run. Some features need other
programs:

- `--git` and `difftexr texpresso` need `git`. The Nix package brings its own.
- To compile the output, install the LaTeX package `xcolor`. The default
  underline style also needs `ulem`, and `--math-markup fine` needs `cancel`.
  TeX Live and MiKTeX include all three.
- Marked EPS images in documents compiled with pdflatex need Ghostscript (see
  [Figures](#figures)).
- The live preview needs [texpresso](https://github.com/let-def/texpresso),
  which runs on Linux and macOS. On Windows, use the Linux build of difftexr
  under WSL for it.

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
- `-o, --output FILE`: write to `FILE` instead of standard output. Its directory
  must already exist. The output and its line map cannot replace the main
  files, files named by recognised LaTeX include commands, or images checked
  during the comparison. This also protects their working-tree paths when
  comparing git revisions. The check compares paths after resolving symbolic
  links, so it can miss aliases through bind mounts or network shares.
  Bibliographies, listings, verbatim input and `TEXINPUTS` lookups are outside
  these checks. Difftexr rejects symbolic links as output files. The output
  directory may be a symbolic link.

  When writing a line map, a directory or a file without a readable difftexr
  line map header at `<stem>.difftexr-map` blocks both the TeX and map writes.
  Remove or rename that file or directory to continue. When the new version
  comes from git, difftexr warns, leaves that path in place, and writes the TeX.
  A symbolic link at the map path is replaced by the new map or removed when
  no map is written. Its target stays untouched.
- `--style underline|cfont`: how changes look. `underline` (the default, as in
  latexdiff) shows added text in blue with a wavy underline and deleted text
  in red, struck out. `cfont` uses only colour and font changes. The colours
  can be changed with `--add-color` and `--del-color`. With
  `\usepackage[colorlinks]{hyperref}`, links in changed text, such as
  `\ref` and `\cite`, take the colour of the markup in both styles. The
  arguments of `\url` and `\href` are read verbatim, so these commands are
  never put inside markup: the text of a changed `\href` is marked inside the
  link, an added `\url` is kept as it is, and a deleted one is commented out.
- `--add-color COLOR`, `--del-color COLOR`: the colours of added and deleted
  text, `blue` and `red` by default. Links in changed text take these colours
  too. A colour is either an xcolor colour or an HTML colour. An xcolor
  colour is a name such as `teal`, possibly mixed with other colours by
  percentages from 0 to 100, as in `blue!30` or `red!70!black`. A name is
  made of ASCII letters and digits, `.` and `-`, and does not start with
  `-`. An HTML colour is written as `HTML:1f77b4`. Other values are
  rejected, so that a colour cannot add TeX code to the document. The output
  defines each colour once, at the end of its preamble. A named colour must
  therefore be known to xcolor at the end of the document's preamble, for
  example from a `\definecolor` there. The name `.`, xcolor's current
  colour, stands for the colour that is current at that point, usually
  black, so `blue!50!.` is a dark blue.
- `--citation-markup whole|keys|off`: how changed citations look. With
  `whole` (the default), a changed citation such as `\cite{a,b}` →
  `\cite{a,c}` is shown twice: the old one deleted and the new one added.
  With `keys`, only the changed keys are marked, for `\cite`, `\citep` and
  `\parencite` without notes: the citation is shown split by key, here
  [1][2][3] with [2] deleted and [3] added. That split copy is what TeX
  cites, so it also decides citation order and counts. (`latexrevise -a` may
  warn about remaining deleted tokens on the split line, although its output
  is right.) Other citations, such
  as `\citet` or citations with a page note, are shown whole. `off` leaves
  citations out of the markup (`--no-citation-markup` does the same).
  In the `underline` style, citations, cross references from `cleveref`,
  quantities from `siunitx` and the contents of floats are marked by colour
  only, because the `ulem` package that draws the lines cannot handle them.
- `--math-markup whole|fine`: how changed equations look. With `whole` (the
  default, like latexdiff's `--math-markup=whole`), a changed equation is
  shown twice: the old one deleted and the new one added. With `fine`, only
  the changed terms are marked. Deleted terms take the colour of deleted text
  and are crossed out with `\cancel` (from the `cancel` package). Added terms
  take the colour of added text. See
  [Fine markup in equations](#fine-markup-in-equations).
- `--graphics-markup new-only|both|none`: how changed images look. With
  `new-only` (the default), a new image, or one whose file changed, gets a
  frame in the colour of added text, also when its `\includegraphics` line stayed the same. See
  [Figures](#figures). `both` also shows the old image, crossed out, next to
  the new one. `none` compares images as text only.
- `--text-command NAME`: a macro of your document whose argument is text,
  such as `red` for `\red{...}`, so that changes inside it are marked like
  changes inside `\emph`. Repeat it, or separate names with commas, or set
  `DIFFTEXR_TEXT_COMMANDS`. Macros that the preamble defines simply, such as
  `\newcommand{\red}[1]{\textcolor{red}{#1}}` or
  `\newcommand{\new}[1]{{\color{blue}#1}}`, are found without it.
- `--time-limit SECONDS`: maximum seconds to spend searching for minimal
  changes (default `10`, or `2` for `difftexr texpresso`), such as `0.5`.
  When the limit is reached, difftexr still writes valid LaTeX with coarser
  markup in the remaining changes. `0` removes all time limits, which can be
  slow on large rewrites.

The markup options also read `DIFFTEXR_STYLE`, `DIFFTEXR_CITATION_MARKUP`,
`DIFFTEXR_MATH_MARKUP`, `DIFFTEXR_GRAPHICS_MARKUP`, `DIFFTEXR_TEXT_COMMANDS`,
`DIFFTEXR_ADD_COLOR` and `DIFFTEXR_DEL_COLOR` from the environment when they
are not given on the command line. `--time-limit` reads `DIFFTEXR_TIME_LIMIT`
in the same way.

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

## TeX logs

When `pdflatex` compiles `diff.tex`, errors and warnings in `diff.log` point
at `diff.tex` and its marked-up line numbers. `difftexr log` rewrites
`diff.log` in place using the same `diff.difftexr-map` file as
`difftexr synctex`, so that editors and tools that read TeX's log (such as
vimtex, latexmk, TeXstudio and VS Code LaTeX Workshop) jump to the files you
edit:

```sh
difftexr --git HEAD --flatten main.tex -o diff.tex
pdflatex -interaction=nonstopmode diff.tex
difftexr log diff.log
```

Run it even when `pdflatex` stops on an error, because the log is still
written. Pass `--map FILE` when the log is in another directory than the map,
for example after `pdflatex -output-directory=build`.

Like `difftexr synctex`, it rewrites the file in place and keeps its
permissions, because compiling replaces `diff.log` each time and editors look
for it under that name. A second run on the same log changes nothing.

`difftexr log` and `difftexr synctex` refuse files that are older than
`diff.tex` or the map by more than two seconds. That happens when `--watch`
writes a new version and `pdflatex` has not run again yet. The margin allows
for file systems that store whole seconds, so a new version written within two
seconds after the compilation is not noticed. To keep reruns from looking
newer, `difftexr -o` leaves `diff.tex` and the map untouched when neither of
them changed.

Only lines that refer to `diff.tex` change. Lines of `diff.tex` that come
from deleted text or from markup map to the nearest line of the new version,
as for SyncTeX. With `--flatten`, one line of `diff.tex` can come from an
included file. Log readers take the file of `l.42` or `on input line 42` from
the `(file` and `)` markers that TeX writes when it opens and closes a file.
So `difftexr log` names the main file in place of `(./diff.tex`, and wraps
each error or warning from an included file in markers for that file. When
the lines of one message come from two files, its numbers stay unchanged, and
the message is wrapped in markers for `diff.tex`.

Some numbers are not recognised. That happens when the document prints
unbalanced parentheses, which confuses the file markers, or when TeX breaks a
file name or a phrase across two lines of the log.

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

Editor plugins usually start texpresso themselves. For them, the Linux and
macOS archives and the Nix package also contain `difftexr-texpresso`, which
takes exactly texpresso's arguments. It is the same program under another
name. After `cargo install`, make it yourself next to the installed binary,
by default with `ln -s difftexr ~/.cargo/bin/difftexr-texpresso`. Set it as
the plugin's texpresso program, and choose the revision and style with
environment variables:

| Variable               | Meaning                                  | Default     |
| ---------------------- | ---------------------------------------- | ----------- |
| `DIFFTEXR_GIT`         | the git revision to compare with         | `HEAD`      |
| `DIFFTEXR_OLD`         | a file to compare the root document with | none        |
| `DIFFTEXR_STYLE`       | `underline` or `cfont`                   | `underline` |
| `DIFFTEXR_CITATION_MARKUP` | `whole`, `keys` or `off`           | `whole`     |
| `DIFFTEXR_MATH_MARKUP` | `whole` or `fine`                        | `whole`     |
| `DIFFTEXR_TEXT_COMMANDS` | macros whose argument is text, such as `red,note` | none |
| `DIFFTEXR_ADD_COLOR`   | the colour of added text, such as `HTML:1f77b4` | `blue` |
| `DIFFTEXR_DEL_COLOR`   | the colour of deleted text, such as `red!70!black` | `red` |
| `DIFFTEXR_TIME_LIMIT`  | seconds per preview update across changed files, or `0` for no limit | `2` |
| `DIFFTEXR_TEXPRESSO`   | the texpresso program to start           | `texpresso` |

Line numbers in TeX's errors and warnings, in texpresso's output and log,
are translated to the files you edit. The file comes from a `file:line:`
error or from the `(file` markers in the log, as described in
[TeX logs](#tex-logs). When difftexr cannot tell which file TeX was reading,
it leaves the number as it is.

The git revision is resolved once at startup, so new commits do not shift the
baseline during a session.

## Live preview with other viewers

`--watch` keeps difftexr running. Each time one of the files it read changes
on the disk, it compares again and replaces the output file, but only if the
result changed. The output is written to a temporary file first and then
renamed, so a viewer never sees half a file. `--watch` needs `-o`. As with
`difftexr texpresso`, a git revision such as `HEAD` is resolved once when
`--watch` starts. If an edit makes the output or its line map an input,
difftexr reports the conflict and waits for another change.

```sh
difftexr --watch --git HEAD --flatten main.tex -o diff.tex
```

To compile the result whenever it changes, run a file watcher next to it,
for example [watchexec](https://github.com/watchexec/watchexec):

```sh
watchexec --watch diff.tex -- sh -c 'tectonic --synctex diff.tex && difftexr synctex diff.synctex.gz'
```

With `pdflatex`, `difftexr log` can translate `diff.log` in the same command,
including runs that fail with a TeX error:

```sh
watchexec --watch diff.tex -- sh -c 'pdflatex -synctex=1 -interaction=nonstopmode diff.tex && difftexr synctex diff.synctex.gz; difftexr log diff.log'
```

For live preview in [texpresso](https://github.com/let-def/texpresso), use
`difftexr texpresso` instead (see
[Live preview with texpresso](#live-preview-with-texpresso)).

## Fine markup in equations

With `--math-markup fine`, when an equation appears in both versions, difftexr
compares it term by term. A term is a symbol together with its scripts and
primes, such as `c^2`, or a construct such as `\frac{a}{b}` or
`\left( ... \right)`, whose contents are compared in turn. For `E = mc^2` →
`E = mc^3`, only `c^2` and `c^3` are marked. Rows of `align`, `gather`,
`alignat`, `flalign` and `eqnarray`, and of `cases` and matrices inside an
equation, can be added and deleted. A deleted row gets `\nonumber`, so that
the numbers of the other equations do not change.

Only what is known to be safe is marked term by term. An equation is shown
whole, as without the option, if:

- more than about half of it changed, because many small changes are then
  harder to read than the old and the new equation,
- it uses something that cannot be marked safely, such as `\over`, a
  command whose argument has no braces (`\frac12`), or a changed `\middle`,
  `\color` or `\displaystyle`,
- rows were added or deleted in `multline` or `split`, a line break such as
  `\\[2pt]` changed, or the environment, its arguments or the delimiters
  (`$$` and `\[`) changed.

Commands that difftexr does not know, such as `\cos(x)` or `\qty(...)` from
the physics package, are compared as a whole together with the groups and
parentheses that follow them. Text inside `\text{...}` is also compared as a
whole. Inside equations, the spacing of the new version is kept, so
`latexrevise -d` may give back the old equation with different spaces, which
TeX ignores in mathematics.

## Front matter

Changes in the title, authors, affiliations, addresses, dates, abstracts and
keywords are marked word by word, also inside the parts of a name or an
address, such as `\fnm{...}` or `\city{...}`. This works with the standard
classes, KOMA-Script, memoir, amsart, REVTeX, elsarticle, IEEEtran, llncs,
acmart, Springer Nature's sn-jnl and the authblk package.

- A deleted author, affiliation or similar command is commented out and not
  shown. Classes differ in where they print these commands, and some do not
  print them at all.
- `\email`, `\orcid` and similar links are not marked, and neither are
  key-value arguments such as elsarticle's `\affiliation{organization=...}`.
- If `\title`, `\subtitle`, `\author` or `\date` is set in the preamble, the
  marked-up command is repeated after `\begin{document}` on a line that
  `latexrevise` removes. This is done only where it cannot change the title
  block: with the standard classes, KOMA-Script and memoir (and IEEEtran for
  the title and authors), without authblk or titling, and when the command
  appears once.

## Figures

Like `git diff`, which says when a binary file changed, difftexr compares the
files that `\includegraphics` loads in each version, by their contents. With
`--git`, the old files come from that revision.

- An image whose file changed gets a frame in the colour of added text, and
  the old command is kept as deleted, so that `latexrevise` gives back both
  versions. The frame is drawn on top of the image and takes no space, so
  the layout does not change.
- A new image, or one whose options changed, gets a frame too.
- An image whose file was only renamed (`git mv a.pdf b.pdf`, and the line
  now says `b`) gets no frame. One that was renamed and changed gets one.
- `--watch` notices when only an image changes, or when an image appears
  that the search looked for.
- With `--graphics-markup both`, an image whose file changed is shown next to
  its old version, which is scaled to the height of the new one and crossed
  out in the colour of deleted text. If the two are wider than the line, both
  are scaled down. The old image is copied into `difftexr-graphics/` next to
  the output file, so compile the output from its own directory. The copies
  are named by their contents and never deleted by difftexr. You can delete
  the directory when nothing is compiling, and difftexr writes the copies
  again the next time it runs. A very small image is shown at least 1em high
  next to its old version. Of the old options, only `page`, `trim`,
  `viewport`, `clip` and `angle` are used, and only if their values use no
  macros. Options that differ only in spaces, line breaks and comments count
  as the same. Without `--output`, `both` works like `new-only`.
- With `both`, an image whose name or options changed is also shown next to
  the old image that it replaces. To find that old image, difftexr lines up
  the images of both versions in the order in which they stand. Images whose
  name and options stayed the same line up with each other. Between two of
  them, the old images with a name or options that are gone are paired in
  order with the new images with a name or options that are new. Each new
  image that gets a frame is shown next to the old image that it is paired
  with. So when a figure gets a new file with another name and other
  contents, the old figure is shown next to it, whether or not its caption
  changed too. A new image without an old one to pair with is only framed.
  Nothing is shown next to an image if its old version would look the same:
  the same file with the same `page`, `trim`, `viewport`, `clip` and
  `angle`, as when only the width changed.
- EPS images are compared like the others. To show an old EPS image, pdfTeX
  converts its copy with epstopdf while the output compiles, which needs
  Ghostscript and shell escape (TeX Live allows this conversion by default).
  If the EPS images of a document compile only because they were converted to
  PDF earlier, the document may compile while its output does not.

difftexr looks for a file the way graphicx does: for each extension in turn,
in the main file's directory and then in each `\graphicspath` directory. It
follows the lists of both pdfTeX and XeTeX and only uses a file that both
would load.

In the cases below, the file of an image is not compared, so a file that
changed under an unchanged line is not noticed. An added image, or one whose
line changed, is still framed if markup can go around it. The cases are:

- its name or the graphics settings use macros, or the settings change in
  the body, in a group or in a hook such as `\AtBeginDocument`,
- the file is PS, or EPS with the extension `.EPS`, which pdfTeX cannot load,
- the preamble changes how EPS files are converted, with `\epstopdfsetup`,
  epstopdf with options, `\DoNotLoadEpstopdf`, pst-pdf or pdftricks (the
  last three only affect EPS images),
- the file would be found through TeX's own search path (`TEXINPUTS`), or
  through a symbolic link or a submodule in git,
- the image is in a `\subfile` from another directory, inlined with
  `--flatten`,
- the image is in mathematics, in a definition, in a loop or a conditional,
  or in an opaque environment such as `tikzpicture`.

Only the contents of the file count. A figure that looks different because a
macro or `\setkeys{Gin}{...}` changed is not noticed. The texpresso live preview
compares images as text until it watches image files.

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
- Unchanged parts of the new document are copied byte for byte when the input
  uses LF line endings. The command-line tool converts CRLF line endings in
  TeX files to LF in the output.

## Web demo

Try difftexr in the [web demo](https://diferhe.github.io/difftexr-web/). It
runs difftexr in WebAssembly and compiles the marked-up output to PDF with
BusyTeX, all in the browser. Its source is in the
[difftexr-web](https://github.com/diferhe/difftexr-web) repository.

## Development

The flake provides a development shell with Rust, TeX Live and tectonic:

```sh
nix develop
cargo test       # unit and snapshot tests
cargo build
DIFFTEXR=target/debug/difftexr bash scripts/check-fixtures.sh
                 # compile every fixture and check latexrevise
DIFFTEXR=target/debug/difftexr bash scripts/check-graphics-protocol.sh
                 # check the TeX commands that frame changed images
nix flake check  # all of the above, in the Nix sandbox
```

Each directory in `tests/fixtures/` holds an `old.tex` and a `new.tex`, or an
`old/` and a `new/` directory with a `main.tex` and the images it uses. The
snapshot test stores the output in `tests/snapshots/`. Review changes with
`cargo insta review`. The check script also reads these optional files in a
fixture directory: `options`, with extra difftexr options on one line,
`visible.txt`, with words that must be found in the compiled output,
`colours.txt`, with colours that must or must not be found in the rendered
pages of the output, one per line, such as `absent 00ff00` or
`present ec008c`, and `requires-xelatex`, which makes the fixture fail if the
new version does not compile with xelatex instead of skipping xelatex.

### Benchmark

`nix run .#bench -- -o bench.md` measures how long difftexr and pdflatex take
with each feature of the command line, and writes a Markdown table to
`bench.md`. It makes an old and a new version of a document with changed
words, equations, citations, references and images, and compares them once
for each case, such as `--style cfont`, `--graphics-markup both` or `--git`.
Each case is compared with a baseline that compares images as text only, and
its diff output with the new version of the document compiled without a
diff. The cases take turns in rounds. The table shows the fastest run of
each, with the median in brackets, because the fastest run depends least on
other work on the machine. `-n` sets the number of paragraphs (300 by
default) and `-r` the number of rounds (7 by default). In the development
shell, run `DIFFTEXR=target/release/difftexr bash scripts/bench.sh` instead.

`-j results.json` writes the results as JSON, and `nix run .#bench-report`
turns them into the table (`markdown`), the page with the charts (`html`) or
the comment for a pull request (`comment`). `-b` gives a second difftexr
binary, which runs in the same rounds, so that two versions can be compared
on one machine at the same time. A case that the second binary does not
support, because it does not know one of the options, is left out of the
comparison.

The Benchmark workflow runs on every pull request and every push to main.
Each run puts the table in its summary and uploads the page as an artifact.
On a pull request, it compares difftexr from the pull request with its base
in 9 rounds, and writes one comment that later runs edit. It compares the
two binaries round by round. A case counts as slower or faster if the median
of the ratios moves by more than 5 % and at least 8 of the 9 rounds agree,
which is a sign test at the 5 % level. A large change on which the rounds do
not agree is shown as uncertain. This is a rule of thumb, because the
runners of GitHub are noisy. On main, the workflow adds the run to the
`bench-history` branch and publishes the page, with the history of the last
100 commits, at <https://diferhe.github.io/difftexr/>.

The Pages report also compares difftexr with latexdiff and latexdiff-fast.
Times from different machines cannot be compared, so this comparison times
difftexr again, in the same rounds and on the same machine as latexdiff. The
page names the commit, the date, the CPU and the versions that were measured.

latexdiff is slow, so the comparison does not run for every commit. It runs
on main only when `bench-history` has no results for its key. The key
changes when the documents change (the paragraph count, the document
generator and the images), and also when the latexdiff version, the
measurement script, the package of the fast variant or the Nix lock file
change. A change to difftexr alone keeps the saved results. To measure again
anyway, start the workflow by hand with `force_latexdiff`. The regular page
does not wait for this job, and it is published again when new results
arrive. Pull request comments and summaries show difftexr only.

To run a small comparison locally:

```sh
nix run .#bench -- -n 30 -r 2 -j results.json
nix run .#bench-latexdiff -- -n 30 -r 2 -c -j latexdiff.json
nix run .#bench-report -- html results.json /dev/null latexdiff.json > report.html
```

Without options, it uses 300 paragraphs and two timed rounds, without a
warm-up round. Each latexdiff call may take up to 40 seconds, which `-t`
changes. A call that takes longer is recorded as "more than 40 s". Other
errors are recorded with their exit code and log. Each difftexr call may take
up to five seconds, or `-t` if that is smaller. With `-c`, each output is
also compiled with pdflatex, outside the timed part, and a failed compilation
is recorded without stopping the comparison. The report shows the comparison
only when its key and suite match those of `results.json`. Pass `/dev/null`
in place of `history.json` when there is no history.

The fast variant is built from the pinned upstream latexdiff 1.4.0 release,
matching the current TeX Live version. It inlines the upstream fast algorithm,
which calls Unix `diff` and can produce different markup. See the
[upstream distribution](https://github.com/ftilmann/latexdiff/tree/1.4.0).
The options below apply to both upstream variants.

| Case | Upstream options |
| --- | --- |
| baseline | `-t UNDERLINE --graphics-markup=none` |
| graphics | `-t UNDERLINE --graphics-markup=new-only` |
| graphics-both | `-t UNDERLINE --graphics-markup=both` |
| cfont | `-t CFONT --graphics-markup=none` |
| fine-math | `-t UNDERLINE --graphics-markup=none --math-markup=fine` |
| generic-driver | Baseline options on the document with `\DocumentMetadata` |
| flatten | Baseline options with `--flatten` on the split document |
| git | `latexdiff-vc --git --force -r HEAD` with baseline options and `--fast` for the fast variant |

These are the closest options, with some differences in behaviour. Upstream
uses coarse math markup by default, while difftexr uses whole equations.
Upstream graphics modes detect changes in image commands, so they do not
mark changed image contents at the same path in these documents. The
citation modes and custom colours have no direct equivalent in this mapping
and are omitted. The page shows median times and the median of the paired
ratios as the speedup. It labels timeouts and errors explicitly.

## License

Copyright (C) 2026 mmazelanik

difftexr is free software: you can redistribute it and/or modify it under the
terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version. See [LICENSE](LICENSE) for the full text.

The TeX code that difftexr copies into the documents it writes is covered by
an exception, given in [LICENSE-EXCEPTION](LICENSE-EXCEPTION). The GPL places
no conditions on a document written by difftexr, or on the PDF made from it.
The text, images and other material of your document keep their own terms.
