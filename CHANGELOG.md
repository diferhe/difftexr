# Changelog

The version numbers follow [Semantic Versioning](https://semver.org/). Until
1.0, any minor version may change the command line and the library API.

## 0.1.0 (unreleased)

This is the first release. difftexr compares two versions of a LaTeX
document and writes a document in latexdiff's markup that shows the changes.

- Compare two files, or a file with a git revision (`--git`, `--to`).
  `--flatten` inlines the files included with `\input`, `\include` and
  `\subfile`.
- Two styles of markup (`--style underline|cfont`), with colours chosen by
  `--add-color` and `--del-color`. Links in changed text take the colour of
  the markup.
- Changed equations are marked whole, or term by term with
  `--math-markup fine`.
- Changed images are framed, and `--graphics-markup both` shows the old image
  next to the new one. EPS images are compared by their contents.
- `--watch` writes the output again whenever one of the sources changes.
- `difftexr synctex` and `difftexr log` translate line numbers in SyncTeX
  files and TeX logs from the output back to the sources.
- `difftexr texpresso` and `difftexr-texpresso` show the changes in
  texpresso's live preview while you edit.
- The library builds for WebAssembly, for use in a browser.
- The TeX code that difftexr writes into its output is covered by an
  exception to the GPL (see `LICENSE-EXCEPTION`).
