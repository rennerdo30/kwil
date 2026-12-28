# Search

Shortcuts are those of the default keymap; every action is also in the command
palette.

## In the current file

**Find** (**Ctrl+F**) opens a small card at the top right of the text. The
chevron, or **Replace** (**Ctrl+H**), adds the replacement row.

- Enter or F3 goes to the next match, Shift+Enter or Shift+F3 to the previous
  one. Both continue around the end of the file.
- The buttons after the field switch case (`Aa`, Alt+C), whole words (`W`,
  Alt+W), regular expressions (`.*`, Alt+R) and search in the selection (Alt+S).
- The counter shows **2 of 3,481** while a match is selected, only the number of
  matches otherwise, and **≈** while a large file is still being counted. The
  selected match has a frame. Selecting a match by hand shows its position for
  the first 256 matches, the ones that are highlighted.
- **Replace** replaces the selected match, or else the next one.
- Clicking the text keeps the card open. Esc closes it.

The search worker counts matches in file order, so the position needs neither a
second scan nor a list of all matches.

## In a folder

**Find in Files** (**Ctrl+Shift+F**) and **Replace in Files** open a panel below
the text. The text above stays visible and editable. Drag the panel's top edge
to change its height; Kwil remembers it.

- **Include** and **Exclude** take file patterns such as `*.rs` or `target/**`.
  Files that `.gitignore` excludes are skipped.
- Results are grouped by file and appear while the search runs. Click a file to
  fold or unfold it.
- A click opens a result and keeps the keyboard in the list. Enter or a double
  click opens it and continues in the text.
- F4 and Shift+F4 open the next and the previous result from anywhere.
- After an edit, a result opens at the nearest line that still has its text. If
  the line itself was changed, Kwil goes to the old place and says so.
- Down moves from a field into the list, Left and Right fold and unfold. Esc
  closes the panel.

The list keeps the first 10,000 matching lines; the count includes all of them.
Narrow the query or the file patterns to see the others. The terminal frontend
shows results page by page instead (Page Up, Page Down).

To replace, enter the text, choose **Preview**, clear the checkbox of every file
or match to leave alone (**Single matches** shows the matches of one file) and
choose **Apply**. F4 only goes through the preview; it opens no file. Files that
changed since the preview are skipped and listed with the reason. Esc stops a
running replacement.

## Regular expressions

A pattern without an upper length, such as `a.*b`, is matched line by line, and
lines longer than 64 KiB are skipped. Kwil says so when that happened, and it
replaces nothing then, because the result would be incomplete. Use a
bounded repetition such as `a.{0,4096}b` to search such lines too. A pattern
that has no upper length and also matches line breaks works only in files up to
64 KiB.
