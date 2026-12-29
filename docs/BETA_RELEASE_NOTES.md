# Kwil 0.1.0-beta.14

An early beta for evaluation and feedback. This is not an RC or a claim that the
full [v1 specification](https://github.com/rennerdo30/kwil/blob/v0.1.0-beta.14/docs/SPEC.md)
is complete. Test with copies of important files.

## Downloads and installation

- **Windows:** `kwil-<version>-windows-x64-setup.exe` (or `-arm64-`) installs
  for your user without admin rights, with a Start menu entry and an
  uninstaller. The `.zip` is the portable alternative: keep `kwil.exe` and
  `kwil.com` together.
- **macOS / Linux:** extract `kwil-<version>-<platform>.tar.gz` and run `kwil`
  (`--tui` forces the terminal frontend).
- The bare `kwil-<target>` files are what the built-in updater downloads.

Every package contains `LICENSE.txt` and `THIRD-PARTY-NOTICES.txt`; the About
page shows the same notices. The builds are unsigned, so Windows SmartScreen and
macOS Gatekeeper warn on first start. `SHA256SUMS` detects damaged downloads; it
does not authenticate the publisher. There is no package manager distribution
or macOS notarization yet.

Beta builds now follow published betas and stable releases by default; stable
builds default to stable releases. An explicit update.channel setting always
wins. Set `channel = "stable"` in `[update]` to receive only stable releases;
update.check = false disables checks. Downloads still use SHA-256 verification,
without independent signature verification. beta.2 copies update to
this release by themselves; frozen beta.1 copies must be replaced manually. Stable download installers do not
select betas.

## Changes since beta.13

- **Word Wrap works properly now:**
  - Clicking puts the cursor where you point, and the clicked line stays in its
    place. Dragging selects exactly what you drag over.
  - Typing, clicking and scrolling answer at once: a click after about 1 ms and
    a letter after about 5 ms in a small file, instead of a quarter of a second.
  - Text also shows in very large windows. Before, windows with more than about
    16,000 visible characters stayed empty.
  - Letters typed while the view is still being laid out are kept, also when you
    save, close or change the tab right after them.
- **Hex view:** Go to Line and Find always take the keyboard, also when Find in
  Files is open below or the file is still loading. Before, the typed number
  could overwrite bytes.

## Changes in beta.13

The editor window is reworked so that everyday features are easy to find while
the window stays calm.

- **Unsaved text comes back:** after about 100 unsaved edits, beta.12 and older
  could show an empty tab with "Recovery failed" at the next start. Now unsaved
  text is restored after tens of thousands of edits. If this happened to you,
  start this version before you open the file again: a tab that is still open
  comes back by itself, a discarded one with Reopen Closed Tab.
- **Crash fixed:** Kwil could close when the caret was at a closing bracket with
  an empty line, or a line scrolled out to the left, above it. Beta.12 has this
  problem while Word Wrap is off.
- **Hex view fixed:** Go to Line and Find from the menu opened no prompt, and
  the number typed next overwrote bytes of the file.
- **Tabs in the title bar:** tabs share the top row with the window buttons, and
  the menus sit in one row below. The active tab is clear in both themes. Drag
  tabs to reorder them, also in the vertical list; the order survives a restart.
  A + button opens a new file. Linux keeps its own title bar above the tabs.
- **Menus you can find things in:** File, Edit, Search, View, Format, Tools and
  Help list the real commands with their shortcuts, and options show a check
  mark. Right-click menus show shortcuts and are grouped.
- **Status bar:** shows the line and column, how much is selected, indentation,
  encoding, line endings and language. Click one to change it.
- **Find in the current file** takes one row at the top right and shows where
  you are, such as "2 of 3,481". Find Next no longer skips matches that touch.
- **Find in Files** opens below the text instead of over it, with results
  grouped by file. The text stays editable, and F4 / Shift+F4 go through the
  results from anywhere. Drag its top edge to change the height.
- **Folder list:** open a folder and its files appear in a list beside the text.
  Click a file and type. The list stays hidden until a folder is open, and
  Ctrl+B shows or hides it (VS Code keys).
- **Editing help:** indent guides, other places of the selected word, and marks
  for lines you changed since the last save. Guides and the word highlight can
  be turned off in Settings.
- **Several cursors with the mouse:** Alt+click adds a cursor, Alt+drag selects
  a block, and Escape goes back to one cursor.
- **Closing brackets and quotes** are added as you type and removed together.
  This can be turned off.
- **Sort lines and change case** are in the Format menu and the command palette.
- **Format Document** changes only the lines that differ, and the cursor stays
  where it was.
- **Compare** shows the saved version on the left and your text on the right.
- **Wrapped code** keeps its colours in long files.
- **Clearer wording** in menus, settings and messages.
- **Screen readers** hear the position of a tab when it is moved or switched.

## Changes in beta.12

- **Main editor window overhaul:** selection and search highlights now paint
  behind glyphs so text keeps full contrast; cold start applies
  `font.line_height` (`1.4`), `ligatures`, and `tab_size`; Windows prefers
  `Cascadia Mono` before `Consolas`; dark theme joins the active tab seamlessly
  to the editor; crisp 1 px hairlines separate menu, tabs, gutter, and status;
  menu/tab/status bars use tighter 13 DIP text with grouped toolbar separators,
  status dividers, and display-cased `Rust`; active tab content centers in the
  raised sheet with a 3 DIP dirty dot and hover-reveal inactive close `×`;
  dynamic gutter width stops at EOF with monospace line numbers in word wrap;
  DPI-scaled `UiRole::Cursor` caret with left padding; active-line highlight,
  whitespace glyphs, bracket-match highlight, and quiet empty scrollbar tracks;
  click-outside-Find clears its visual focus border and caret.
- **Safety fixes and beta.11 regressions:** non-Windows close confirmation
  creates its `rfd` dialog on the main thread; Unix file dialog workers catch
  panics so shutdown never hangs; `Open` omits `suggested_name`; fixed hex
  fixed-header partial composite, scroll-by-copy, EOF row count, and binary
  offer preview sizing; restored modal `save_path` wheel priority and clamped
  `save_path` cursor moves to UTF-8 boundaries; fixed Welcome partial clipping,
  About overlong URL wrapping & focus redraw, `language_wheel` DPI scaling,
  `theme_ui` stale hover, bare-modifier `keyboard_focus`, `compare_hover_row`
  under overlays, `last_cursor` caching, `prompt_view` I-beam rect,
  `activate_window` edge cases, and non-blocking DX12 wait backoff.
- **Accessibility, File types, Diagrams and TUI:** exposed hosted File types,
  Hex view (suppressing hidden text lines/selection), Welcome, and About in
  AccessKit; fixed `Target::Query` redraw, `Target::Tab` cleanup, and
  `Target::Prompt` focus; added File types Retry button, custom field cursor /
  paste / Escape-blur, compact group buttons, and narrow badge fallback;
  refreshed Command-line PATH status on reopen; rounded and horizontally
  clipped Mermaid diagram labels; fixed TUI Compare tab clicks/`[x]`, focused
  expand, and unhandled mouse passthrough.
- **Startup and runtime performance:** cached system `fontdb::Database` and
  default monospace font read, deferred `DISPLAY`/`monospace` UI faces and
  ligature probing, started Windows/Linux font workers immediately after window
  creation, batched/deduped positioned `validate_source()`, precomputed
  `memmem::Finder`, hoisted `LogAppearance` `Arc`, binary-searched fallback
  keywords, prevented offscreen Markdown mermaid layout & recursive double-draw
  with partial height eviction and scaled image caching, skipped redundant
  `log_ui`/`compare_ui`/`hex_ui`/`tooltips_windows`/`bars`/`spans` work.
- **Platform, updater and packaging safety:** added macOS updater lock, version
  check, Team ID `73L5ZHST4Q` pin, bounded PID-reuse-safe wait, and quarantine
  ordering; bounded `SHA256SUMS` to `MAX_METADATA` and skipped check stamp on
  errors; hardened Unix atomic save `chown` `EPERM` handling and session/lock
  permissions; fixed `kwil.com` exit-75 TUI fallback, `--tui`/`--renderer`
  bypass, redirected stderr preservation, Unix IPC runtime dir, and detached
  Unix window restore; expanded KW-57 unsafe extension denylist; hardened Linux
  association writes; tightened `package-macos.py`, `macos.json`, NSIS
  uninstall timeout/mutex/cleanup, and `package-windows.ps1`.

## Changes in beta.11

- **Single-instance foreground activation:** double-clicking a file or running a
  second `kwil <file>` now restores the running window if minimized, targets the
  active popup/dialog on Windows, grants foreground permission via
  `AllowSetForegroundWindow`, activates the app on macOS, and falls back to
  taskbar attention when focus is denied. Hidden test windows never pop up.
- **Crisp icons, square logo and HiDPI polish:** regenerated `kwil.ico` with
  `16..256` PNG frames; replaced nearest-neighbor 32 px logo upscaling on About
  and Welcome with a smooth 128 px area-averaged raster; upgraded UI icons to
  analytic SDF anti-aliasing with a crisp small-stroke floor; redrew a symmetric
  8-tooth gear (`settings.svg`), normalized icon fill/centers, made logo SVGs
  strictly square/unclipped, and fixed the oversized `1.5×` search icon offset.
- **Core UX, selection, cursors and menus:** fixed mouse wheel scrolling in File
  Prompt and Find/Replace, Go to Line click-inside submitting, tab Copy Path
  `hwnd`, clickable menu overflow chevrons, and middle-click tab close while
  Find is open. Added double-click word / triple-click line selection, cached
  `Text`/`Pointer` mouse cursors across inputs and controls, word-editing chords
  in Palette and Find, pixel-delta wheel accumulation, non-closing click-outside
  Find, and menu/context-menu/Find/chrome polish.
- **Dialogs, pickers, Compare, Markdown and Settings:** centered scrollable
  Welcome with `Escape` dismissing; compact 600×480 About with cached wrap,
  keyboard nav and hover-diff redraws; fixed File Prompt wording and disabled
  buttons; stopped Theme picker hover-flashing; added Language filter box and
  scrollbar; added Compare header buttons and focused band expand; clamped
  Markdown preview scroll with scrollbar and DPI-scaled images; fixed Settings
  dropdown margin, bottom flip, guarded `Delete` reset, `Tab` search→results,
  clickable Command-line row, `Ctrl+Backspace`, and keyboard-only focus rings;
  widened Log filter chips; added Hex `00..0F` header, separators and paired
  highlight; wired grapheme-aware `save_path` cursor keys.
- **Performance:** horizontal scrolling updates body damage without reloading;
  DX12 handles transient `DXGI_ERROR_WAS_STILL_DRAWING` without permanent CPU
  fallback; `gpu.rs` coalesces damage rects and reuses its swizzle buffer;
  `UiFont` reuses `ScaleContext`; glyph/shaping caches use LRU eviction instead
  of full clears; `shapes_ligatures` uses a byte LUT; `checkpoint_session()`
  short-circuits when unchanged; overlay restores deduplicate chrome drawing;
  `accessibility_dirty` skips unchanged pointer-move events.
- **macOS packaging and updates:** added `.app`, `.dmg`, and `.pkg` packaging
  and bundle self-update support.

## Changes in beta.10

- **Copy, cut and paste in every one-line field.** Ctrl+C copies and Ctrl+X
  cuts the text of the command palette, Go to Line, theme picker, Find and
  Replace, log filter and timestamp, Settings and the Save As path. Before,
  Ctrl+C showed "unavailable" in the palette and closed Find while copying the
  editor's selection. Ctrl+Insert copies and Shift+Insert pastes, and the Save
  As path accepts Ctrl+V. These fields have no partial selection, so copy and
  cut take the whole text (KW-99).
- **Busy clipboard:** when another program (such as the remote desktop
  clipboard) holds the clipboard for a moment, copy and paste retry for up to
  10 ms instead of failing.

## Changes in beta.9

- **Use Kwil from the command line (Windows):** the first-run page, Settings →
  Files, the palette ("Add Kwil to PATH") and `kwil --register-command-line`
  offer to put Kwil on your user PATH and register it for Win+R. Then `kwil
  file.txt` works in any new terminal and Win+R `kwil` opens the editor. Nothing
  changes unless you choose it; uninstalling removes it again and leaves your
  other PATH entries untouched.
- **Kwil as Git's editor:** `kwil --wait FILE` returns only when you close the
  file, so `git config --global core.editor "kwil --wait"` (or `kwil.com
  --wait`) works. If Kwil is already open the file appears there; otherwise Kwil
  starts and stays open afterwards. It exits with an error when the file could
  not be opened or Kwil quit before showing it, so Git never continues with a
  message you did not see.
- **A consistent interface:** menus, the context menu, the palette, search and
  log results share one look for highlighted rows and one popup frame; buttons,
  switches and segments show a keyboard focus ring; spacing, sizes and hover
  states follow one scale in every screen and in light and dark themes.
- **Easier to read:** compare shows a header with the change count, toggles for
  whitespace and unchanged lines, and which side is the editor and which is the
  saved file. About lists its details in a clean grid (Copy diagnostics keeps
  the full build id). Settings pages have distinct icons, the keymap shows one
  line per command, file types show just the extension, sizes read as "64 MB",
  and status messages use plain words.
- **Compare uses your theme:** added and removed lines take the theme's diff
  colours, including translucent colours from imported themes.
- **Search:** regular expressions now match across large files and very long
  lines.
- **Replace in files:** use Matches or Alt+Enter on a selected preview file to
  inspect and exclude individual matches. Alt+Enter returns to the file list.
  Apply and cancellation report file counts, exclusions and failures.
- **Log watching:** following a growing UTF-8 log and filtering long lines with
  a regular expression stay fast; the terminal UI has the same log controls.
- **Encodings:** ISO-2022-JP files open and save.
- **Markdown:** large documents preview page by page near what you are reading.
- **Screen readers (Windows):** the UI Automation provider is checked against
  the real Windows API and keeps the last line's text.
- **Packages:** macOS and Linux zip archives besides tar.gz. The macOS builds of
  this beta are still unsigned.

## Changes in beta.8

- **Settings take effect:** ten settings that were saved but not yet used now
  change Kwil's behaviour, and so does smooth scrolling. Values are checked
  against their allowed ranges. Settings that only apply to newly opened files
  say so on the Settings page.
- **File types:** after the first registration you can register more file
  types or remove only some of them. Kwil keeps its record of what it
  registered up to date, so Unregister still removes everything Kwil added.
- **Faster command palette:** finding a file in a folder of 100,000 files now
  takes 5 to 13 ms per query on the CI runners (was up to 21 ms on Windows).
- **Rendering:** a pending redraw is no longer lost while the GPU waits for a
  free frame (seen with the software WARP renderer).
- **Compare any size:** comparing large files (or a large file against its
  saved version) works beyond the old limit; alignment, folding of unchanged
  regions and word highlights are worked out on disk within bounded memory.
  Compare says "1 change" and "1 unchanged line" in GUI and TUI.
- **Format Document / Format Selection:** formatting works right after a
  search, and Format Selection keeps the whitespace and line break the
  selection ended with, so the lines around it stay as they were.
- **Hot exit fix:** after Kwil restores unsaved tabs, new edits are saved to
  the recovery journal again and "Recovery pending" clears within seconds;
  before, an idle restored window could keep them unconfirmed.
- **Faster start on macOS:** fonts are prepared while the window is created;
  time to file content on the CI runner fell from about 207 to 138 ms (warm
  file) and from 188 to 153 ms (1 GiB file).
- Homepage: https://kwil.renner.dev
- CI: startup time to first file content and drawing regressions are measured
  on every change to main; the command palette is checked end to end in GUI
  and TUI; several flaky tests were fixed.

## Changes in beta.7

- **Hot exit and session restore:** quit with unsaved changes or untitled tabs
  and they come back on the next start, with undo where the recovery journal
  reaches; open tabs and their order are restored.
- **Single instance:** opening a file while Kwil runs adds a tab to the running
  window. `--new-window` opens a separate window without a saved session; it
  asks Save / Don't Save / Cancel before discarding unsaved changes.
- **Compressed files:** gzip, zstd, bzip2 and xz files (detected by content)
  open as text, decompressed to disk rather than into memory, and save back in
  the same compression. "Save uncompressed as…" exports a plain copy; the status
  bar shows the format.
- **Hex editor:** edit bytes in the hex or text column, go to offset, find a
  byte sequence, copy as hex, undo/redo and save, in GUI and TUI. Editing a
  freshly opened file in hex mode works.
- **Screen readers:** the GUI exposes menus, tabs, palette, prompts, settings,
  status bar and the visible editor text with caret and selection (AccessKit).
- **TUI:** Markdown Text/Preview/Split and the log-file commands (follow,
  filters, levels, marks, time range, highlight rules) now work in the terminal.
- **UI polish:** button labels no longer clip g/y/p; "1 file"/"1 match"
  singulars; long folder paths are shortened with "…"; the compare view's
  collapsed row aligns with the text.
- YAML formatting keeps the existing formatter (`pretty_yaml` changed values in
  tests; see docs/FORMATTERS.md).
- CI: lint runs in parallel jobs; build time and size are tracked on main and
  weekly; the benchmark workflow works again and times the palette over
  100,000 files (informational).

## Changes in beta.6

- **Replace in files:** enter a replacement in Find in Files, preview the
  affected files with match counts, untick files, then apply. Open files change
  in their tab (undoable, unsaved); closed files are saved with their encoding
  and line endings kept; files changed on disk since the preview are skipped.
- **Save As uses the system dialog.** Saving an untitled file opens the native
  Save dialog in the last-used folder or Documents, never the working folder.
  The TUI shows the full target path before writing.
- **Compare:** long unchanged regions fold into one expandable row (context
  lines configurable, default 3); changed words are highlighted in GUI and TUI;
  F7 / Shift+F7 jump between changes.
- **Language mode:** "Change Language Mode" with Plain Text and Auto Detect;
  map extensions or globs (`*.conf`) to languages in settings. Syntax colours
  follow the active theme and recolour without re-parsing.
- **Keymap presets:** VS Code (default), Notepad++ or Vim, switchable in
  Settings or the palette, with your overrides on top. The palette shows each
  command's current shortcut.
- **Classic Mac (CR-only) line endings:** such files open as separate lines,
  keep CR when editing and saving, show "CR" in the status bar and convert
  between LF, CRLF and CR.
- **File types page:** shows the real state right after unregistering; Register
  selected / Unregister selected / Register all text types. Bulk registration
  never includes executables, scripts or system-managed types.
- **Memory on large files:** the line index is capped (64 MiB, enough for
  files well over 100 GB); compare and very large clipboard copies refuse with
  a clear message instead of exhausting memory.
- Reload after an external change no longer falls back to the old text on
  Windows, and quitting after "Overwrite" no longer stalls.
- Randomized tests for text editing, line counting and 40 encodings, plus a
  weekly fuzz run.

## Changes in beta.5

- **Saving a file another program changed** no longer ends in a dead end. Kwil
  asks: overwrite the file with your version, or reload it from disk. Reload
  also works when the recovery journal failed on the change. (Overwrite is
  available for files up to 64 MiB, which Kwil keeps its own copy of.)
- **Tab context menu** (right-click a tab): Close, Close Others, Close to the
  Right, Close Saved, Close All, Save, Reload from Disk, Compare with Saved,
  Copy Path, Show in File Explorer / Reveal in Finder / Open Containing Folder.
  Closing never discards unsaved changes without asking.

## Changes in beta.4

Every command in the command palette now runs; none answers "command not
implemented" any more (a contract test for GUI and TUI enforces it).

- **Check for Updates** in the palette and under Help, in GUI and TUI.
- **Themes:** select with live preview (Esc restores), import a theme file,
  follow the system light/dark mode.
- **Log files:** follow mode with pause/resume, text and regex filters, level
  toggles, line marks, go to a time range, highlight rules.
- **Compare:** compare with another file or with the saved version, side by
  side with line and word highlights, next/previous change, ignore whitespace,
  collapse unchanged regions.
- **Files:** change encoding (reopen or save with), convert LF/CRLF line
  endings, reload from disk, keep local changes after an external change, open
  a folder as the workspace root.
- **Format Document / Format Selection:** built-in formatters for JSON, XML,
  HTML, YAML, TOML, CSS and SQL; rustfmt, black and prettier when installed
  (configurable per language, see docs/FORMATTERS.md).
- Formatting and Replace All work right after opening a file.

## Changes in beta.3


- Windows setup (NSIS, per user) and zip; tar.gz archives for macOS and Linux.
- Third-party license notices ship with every package and on the About page;
  CI refuses dependencies under licenses that are not accepted.
- Uninstalling removes Kwil's "Open with" entries first
  (`kwil --unregister-file-types`).
- Updating an installed Windows copy also updates its version in Installed apps.
- Smaller macOS and Linux binaries (symbols stripped).

## Changes in beta.2

- Deadline-bounded native worker exit waiting.
- GUI notification and receiver ownership retained through shutdown.
- Stable/prerelease update settings and numeric prerelease ordering.
- Guarded save/quit, readiness, cleanup and IPC regression fixes.
- Smooth window resizing: intermediate sizes are coalesced and no stale frame
  shows after a drag (KW-58).
- Scrollbars, typing, caret, selection, window controls and the window/taskbar
  icon checked and corrected (KW-48).
- Saving on Windows no longer warns about owner/ACL preservation unless the
  file's permissions really differ afterwards.
- File-type registrations use normal paths that Explorer can launch; broken
  Kwil-owned registrations repair themselves at startup (KW-70).
- Several intermittent test failures fixed (KW-68, KW-69).

## Evaluation areas

- CR-only (classic Mac) files open as separate lines, retain CR on Enter and save,
  and convert through the same line-ending command as LF and CRLF.
- GUI and TUI text editing, tabs, undo/redo and saving.
- File search, command palette, configurable keymaps and hex editing.
- Shared UTF-8, UTF-16, UTF-32 and supported legacy encoding paths.
- Syntax highlighting and bounded Markdown preview.

This list identifies areas to evaluate, not blanket platform or performance
acceptance. Exact candidate checks and remaining release gates are recorded in
[BETA.md](https://github.com/rennerdo30/kwil/blob/v0.1.0-beta.14/docs/BETA.md).

## Known limitations

- After a restart with tens of thousands of unsaved edits, opening files waits a
  few seconds until the text is restored. Saving the file ends this.
- Large originals use bounded positioned reads without requiring memory mapping.
  Real low-RAM machines and multi-GB files have not been measured.
- Complete metadata pre-growth admission is unfinished. Large or demanding
  editing workloads have not received bounded-memory acceptance.
- In-file search covers chunk boundaries, very long lines and large-file tails.
  Finite regexes use their computed maximum match length (up to 1 MiB).
  Unbounded regexes that cannot consume LF (e.g. `\d+`, `\w+`, `foo.*bar`,
  `[^\n]+`) search any-size files with a 64 KiB per-line cap by default.
  Overlong lines are skipped with an actionable warning; other lines are
  still searched. Their anchors default to multiline mode. Unbounded regexes
  that can consume LF (e.g. `(?s).*`, `[\s\S]*`, `\n+`) retain a
  64 KiB whole-document cap and show an error on larger inputs. Use bounded
  repetitions such as `.{0,4096}` to search beyond these limits.
- Folder replacement skips binary files and files with lines above the folder
  search memory limit, and reports skipped files and failures in its result.
- The TUI supports text-only Markdown preview and log follow, text/regex,
  level/time/unknown filters, highlight rules, marks and result navigation.
  Log row copy uses OSC 52 and requires terminal clipboard support.
- Log follow extends plain UTF-8/ASCII indexes after the initial follow refresh,
  using file identity and first/last 64 KiB prefix samples. Compressed,
  BOM-prefixed and legacy-encoded logs still reopen and re-index on changes.
  Extending their decoded backings remains follow-up work.
- Accessibility, remote rendering, platform integration, crash/recovery and
  performance budgets have not completed their full qualification.
- Markdown preview pages large documents on workers; indivisible blocks above 64 KiB use a labelled source view.
- ISO-2022-JP read/save uses sparse decoder-state checkpoints. Malformed input
  remains lossless raw bytes; other stateful encodings remain unsupported.

Report the platform, exact beta version, steps to reproduce and expected versus
actual behavior at https://github.com/rennerdo30/kwil/issues. Attach only files
and logs you choose to share; remove private content first.
