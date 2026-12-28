# Folders

**Open Folder** uses the system folder picker. `kwil <folder>` and dropping a
folder on the window do the same. The terminal frontend asks for the path.

While a folder is open, its files are listed at the left of the text. Without an
open folder there is no list, so a single file looks like before.

- A click opens a file, or opens and closes a folder. The file you are editing
  is highlighted.
- **Toggle Folder List** (**Ctrl+B** in the VS Code preset) hides and shows the
  list. It changes the setting `folder.show_list`, so the choice is kept.
- The list has the keyboard after a click and when the command shows it. Up and
  Down move, Right opens a folder, Left closes it or goes to the folder above,
  Enter opens a file and continues in the text, Esc returns to the text.
- Drag the right edge to change the width; Kwil remembers it.
- With vertical tabs, the list shares their column, below the tabs.
- **Close Folder** closes the list; open files stay open.

The list leaves out `.git` and everything `.gitignore` and `.ignore` files
exclude, like the file finder. Folders are read on a worker, one level when it is
opened. A level shows its first 500 entries and **Show more** adds 500. The list
is read again when the window gets the focus back and when Kwil saves a new file;
nothing runs in the background in between.

The open folder and the folders opened inside it (up to 64) are restored with the
session.
