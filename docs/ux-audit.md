# UX audit, December 2026

What was found by reading every screen's code and by using version 0.2.0
(commit 1197ed5) against throwaway local SSH servers.

- **P0**: data loss, wrong-server actions, misleading outcomes, broken workflows
- **P1**: significant usability and workflow problems
- **P2**: discoverability, consistency, accessibility
- **P3**: visual refinement

The Status column says what this pass did about each.

## P0

| # | Finding | Status |
|---|---|---|
| 1 | No dialog says which server it acts on: save, delete, conflict, close, restore, sync. With `web-1` and `web-2` open, the only clue is the tab's name behind the dialog. | |
| 2 | Nothing sets production apart from staging: same tab, same colours, same dialogs. | |
| 3 | A failed rollback reads "Not saved: …" in one line, though the version that failed its check **is** live on the server. | |
| 4 | A rollback refused with "permission denied" offers "Save as root?" instead of saying the file needs recovery. | |
| 5 | The connection dropping after the write (during read-back or the check) also reads "Not saved", though the file was written. | |
| 6 | A reload command that cannot run turns a finished save into "Not saved", and the next save then conflicts with itself. | |
| 7 | "Permission denied" takes Enter as "Save as root": pressing Enter twice after Ctrl+S writes as root. | |
| 8 | Enter deletes: remote files, and saved connections. | |
| 9 | Reload throws unsaved edits away in one click, with no question and no way back. So does "Discard mine, load theirs". | |
| 10 | Reload while disconnected leaves the editor at "Reloading…" for good: it can no longer be saved. | |
| 11 | Files selected and then hidden by the filter (or by unticking Hidden) stay selected: Delete, Download and Compress act on rows you cannot see. | |
| 12 | "Type into several terminals" starts with **every** connected server ticked. | |
| 13 | Folder sync starts deletions from the same plain button as copies, and its button does not mention them. Local files it deletes are not backed up, and it does not say so. | |
| 14 | Changing the direction or options after comparing leaves the old plan on screen, ready to run. | |
| 15 | Closing the "Edit on many servers" window while it saves cuts the connections in the middle of the save. | |
| 16 | Closing a connection, or quitting, stops running transfers, syncs and multi-server saves without a word. | |
| 17 | Restoring a backup of a file open with unsaved edits makes two editors for one file, which overwrite each other's crash-recovery copy. | |
| 18 | A password prompt from another connection takes the keyboard while you type in a terminal, so a command (and its Enter) can go to the wrong server as a password. | |
| 19 | On a slow link the file list can jump back: an older folder's listing that arrives late replaces the folder you opened after it. | |
| 20 | Deleting several files stops at the first error and reports only that; how many were already deleted is not said. | |

## P1

| # | Finding | Status |
|---|---|---|
| 21 | Editor line numbers are wrong below any wrapped line, and so are the change marks and "Go to line". | |
| 22 | The conflict dialog has five equal buttons, no recommendation, and does not say what each one does to the server. | |
| 23 | After a save it is hard to tell what happened: size, "save #1", backups and check run together in one grey line. | |
| 24 | Terminal and file tabs share one row with Split, Local files, Forwards and Snippets, all drawn alike. | |
| 25 | No way to give the terminal or editor the whole window and get the layout back. | |
| 26 | Panel widths are kept per tab and forgotten on exit. | |
| 27 | Everything you can do with a file is behind a right click. | |
| 28 | "cd here in terminal" types into whatever runs in the terminal, vim included, and there is no way to open a terminal in a folder. | |
| 29 | No way from the terminal's folder to the file list, or from an open file to its place in the list. | |
| 30 | Diffs are unified only, cannot be stepped through, and draw every line each frame (slow for large ones). | |
| 31 | Transfers do not say which server, and a copy between servers that failed is filed as cancelled. | |
| 32 | Multi-server results after a failure still say "ready" for servers that were never tried. | |
| 33 | Changing the path or pressing Load again in "Edit on many servers" throws the typed change away. | |
| 34 | A file deleted on the server while open cannot be saved back: the message offers nothing. | |
| 35 | An empty list looks the same for an empty folder, a filter with no match, and hidden files. | |
| 36 | Bad octal permissions close the dialog and lose what was typed; a name already in use is only found out from the server's error. | |
| 37 | The Remote Desktop, WireGuard and Teleport state of a connection is not visible once it is open. | |
| 38 | "New folder" uses the folder shown when OK is pressed, which "follow the terminal" may have changed meanwhile. | |
| 39 | Closing with unsaved edits does not say which files or where the edits are kept. | |

## P2

| # | Finding | Status |
|---|---|---|
| 40 | No command search: features are found only by opening every menu. | |
| 41 | "root" in the file toolbar does not say whether it is a state or an action. | |
| 42 | "More options" is one long list of unrelated settings. | |
| 43 | The keyboard's owner (list, terminal or editor) is hard to see. | |
| 44 | Weak text is about 3:1 on its background, and small text is 9 pt. | |
| 45 | "→" in "Tools → SSH keys" shows as an empty box: the interface font lacks it. | |
| 46 | Terminal tabs all read "Terminal 1", "Terminal 2"; a lasting one is told apart by a refresh symbol. | |
| 47 | Backups are listed by raw file name, in UTC, without size. | |
| 48 | Terms differ: hosts / servers, change journal / history, bookmarks / saved folders, synchronise / sync. | |
| 49 | Tabs cannot be reordered, and those that do not fit are found only by scrolling. | |
| 50 | Right click pastes into the terminal, which surprises people not used to PuTTY; there is no menu. | |

## P3

| # | Finding | Status |
|---|---|---|
| 51 | A computer icon on every row of the connection list says nothing. | |
| 52 | The server's address is repeated in the status bar in very small type, and nowhere prominent. | |
| 53 | Diff colours cover only the text, so blocks have ragged edges. | |
