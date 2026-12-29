# Beta readiness

V1 remains the full scope in [SPEC.md](SPEC.md). Betas are for evaluation and
feedback; see the [release notes](BETA_RELEASE_NOTES.md) for what each one
changes and its known limitations.

## Published

- **0.1.0-beta.13**, published 2026-12-29 from `e0611b9`: editor window rework
  (tabs in the title bar, complete menus, compact Find, Find in Files below the
  text, folder list, editing helpers), unsaved text restored after any usual
  number of edits, and fixes for a crash at closing brackets and hex prompts.
- **0.1.0-beta.12**, published 2026-12-20 from `33e1bfd`: main editor window
  overhaul (highlights behind text, joined active tab, hairlines, dynamic
  gutter, bracket match), dialog, hex view, accessibility and terminal Compare
  fixes, faster start and drawing, and safer updates and packages.
- **0.1.0-beta.11**, published 2026-12-20 from `f6169a3`: single-instance
  foreground activation, SDF icons and multi-size app icon, smooth HiDPI logo,
  core UX/input/menu and dialog polish, horizontal-scroll and cache perf fixes,
  and macOS `.app`/`.dmg`/`.pkg` packaging with bundle self-updating.
- **0.1.0-beta.10**, published 2026-12-08 from `2df38f0`: copy, cut and paste
  in every one-line field (palette, Find and Replace, log filter, Settings,
  Save As path), Ctrl+Insert and Shift+Insert, and clipboard busy retry.
- **0.1.0-beta.9**, published 2026-11-17 from `cd08e9c`: command line and Win+R
  on Windows, `kwil --wait` for Git, one consistent interface, theme-coloured
  compare, regex search across large files, replace-in-files exclusions,
  ISO-2022-JP, Markdown preview paging.
- **0.1.0-beta.8**, published 2026-11-02 from `7a8d743`: settings take effect,
  incremental file-type registration, faster command palette, compare of any
  size, formatting fixes, faster macOS start; beta.7 updated itself to it.
- **0.1.0-beta.7**, published 2026-11-02 from main `4509ee8`: hot exit and
  session restore, single instance, compressed files, hex editor, screen reader
  support, TUI Markdown and log commands; beta.6 updated itself to it.
- **0.1.0-beta.6**, published 2026-11-02 from main `7ca9199`: replace in files,
  native Save As, compare folding, language mode, keymap presets, CR-only line
  endings, file types page, large-file memory limits; beta.5 updated itself to it.
- **0.1.0-beta.5**, published 2026-10-31 from main `1044fc3`: overwrite or
  reload after an external change, tab context menu; beta.4 updated itself to it.
- **0.1.0-beta.4**, published 2026-10-29 from main `8ea5eab`: every palette
  command runs; beta.3 updated itself to it.
- **0.1.0-beta.3**, published 2026-10-29 from main `62a814e`: Windows setup and
  zip, macOS/Linux tar.gz, license notices; beta.2 updated itself to it.
- **0.1.0-beta.2**, published as a GitHub prerelease on 2026-10-29 from main
  `6dff1ba`: bare executables for six targets plus `SHA256SUMS`. A build
  versioned 0.1.0-beta.1 updated itself to it on Windows x64, and the replaced
  files match the published checksums.
- **0.1.0-beta.1** was never published; its tag stays as history.

## Next candidate: 0.1.0-beta.14

Word Wrap rework: clicks, drags, keys and typing answer from the page on
screen, letters are never dropped while a page is laid out, and very large
windows show their text. Hex prompts always take the keyboard.

## In beta.3

Adds the per-user NSIS setup and zip for Windows, tar.gz archives for macOS and
Linux, third-party license notices in every package and on the About page,
uninstall cleanup of "Open with" entries, and the Installed apps version update
by the updater. The bare binaries stay, so beta.2 copies update to it.

The release workflow installs, runs and uninstalls the x64 setup on a hosted
runner before the draft is created. The ARM64 setup is built the same way but
not run (no ARM64 NSIS runner check).

## Known incomplete areas

- Any-size comparison integration and final word-refinement qualification.
- Complete any-size opening/indexing and regex/long-line paths, and folder replacement.
- Log-watcher integration and native terminal/remote acceptance. TUI custom themes,
  theme switching and Format Document/Selection are integrated; terminals without
  truecolor use the 256-colour palette.
- Further save/recovery qualification and complete metadata pre-growth admission.
- Accessibility, remaining platform behavior, native/remote performance and enforcing budget gates.
- Code signing, macOS notarization and update signatures (keys from the owner, KW-4, KW-5).

## Before each beta

1. Merge to main with green CI on the exact commit.
2. Bump the version, tag `v0.1.0-beta.N`; the release workflow builds the draft.
3. Check the draft's Windows binaries (version, update, GUI opens a file).
4. The owner publishes. Agents prepare the candidate; only the owner publishes.

An RC is appropriate only after the complete v1 feature and acceptance checklist is closed, leaving release-level regression testing rather than major implementation gaps.
