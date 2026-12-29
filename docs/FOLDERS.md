# Folders

**Open Folder** uses the system folder picker. `kwil <folder>` and dropping a
folder on the window do the same. The terminal frontend asks for the path.

While a folder is open, its files are listed at the left of the text. Without an
open folder there is no list, so a single file looks like before.

- A click on a file opens it, and you can type at once. A click on a folder opens
  or closes it, and the keyboard stays in the list. The file you are editing is
  highlighted.
- **Toggle Folder List** (**Ctrl+B** in the VS Code preset) hides and shows the
  list. It changes the setting `folder.show_list`, so the choice is kept.
  Opening a folder always shows the list.
- The list has the keyboard after a click on a folder and when the command shows
  it. Up and Down move, Right opens a folder, Left closes it or goes to the folder
  above, Enter opens a file and continues in the text, Tab and Esc return to the
  text. Meanwhile no key changes the text. Shortcuts such as saving still work.
- Whatever brings another tab to the front, such as a new file or the file finder,
  also gives it the keyboard.
- Drag the right edge to change the width; Kwil remembers it.
- With vertical tabs, the list shares their column, below the tabs.
- **Close Folder** closes the list; open files stay open.

The list shows every file, like a file manager: hidden files and files that
`.gitignore` excludes too. Only the `.git` folder is left out. The file finder and
Find in Files still leave out what `.gitignore` and `.ignore` files exclude.

Symbolic links and junctions are listed. A linked file opens like any other. A
linked folder is marked "(link)" and does not open in the list, so a link that
leads back up cannot go round in circles; use Open Folder to see its files.

The list only reads the folders you open in it, each one level deep, and never on
the thread that draws the window. A level shows its first 500 entries and **Show
more** adds 500. Up to 64 folders can be open in the list at a time. It is read
again when it appears, when the window gets the focus back and when Kwil saves a
new file. Nothing is read in between or while the list is hidden, and a drive that
does not answer does not hold up other folders.

The file finder needs the names of all files below the folder. It reads them when
you use it for the first time, not when a folder is opened or restored.

The open folder and the folders opened inside it are restored with the session,
also after a drive was away for a moment.
