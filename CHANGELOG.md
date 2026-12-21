# Changelog

The version numbers follow [Semantic Versioning](https://semver.org/). Until
1.0, any release may change the command line and the library API.

## 0.1.0 (unreleased)

This is the first release. difftexr compares two versions of a LaTeX
document and writes a document in latexdiff's markup that shows the changes.

- Compare two files, or a file with a git revision (`--git`, `--to`).
  `--flatten` inlines the files included with `\input`, `\include` and
  `\subfile`.
- Two styles of markup (`--style underline|cfont`), with colours chosen by
  `--add-color` and `--del-color`. When hyperref colours links, links in
  changed text take the colour of the markup.
- Changed equations are marked whole, or with `--math-markup fine` term by
  term where that can be done safely.
- Changed images are framed. With `-o`, `--graphics-markup both` also shows
  the old image next to the new one. Images are compared by the contents of
  their files, including EPS images.
- `--watch` compares again whenever one of the sources changes, and writes
  the output when it changed.
- `difftexr synctex` and `difftexr log` translate line numbers in SyncTeX
  files and TeX logs from the output back to the files you edit. They use the
  line map that `-o` writes when the new version is on disk.
- `difftexr texpresso` and `difftexr-texpresso` show the changes in
  texpresso's live preview while you edit.
- The library builds for WebAssembly, for use in a browser.
- The TeX code that difftexr writes into its output is covered by an
  exception to the GPL (see `LICENSE-EXCEPTION`).
- Release archives for Linux, macOS and Windows, with SHA-256 checksums.
