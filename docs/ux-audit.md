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
| 1 | No dialog says which server it acts on: save, delete, conflict, close, restore, sync. With `web-1` and `web-2` open, the only clue is the tab's name behind the dialog. | Fixed. Every such dialog starts with the server's name, address and environment, and its button names the server. |
| 2 | Nothing sets production apart from staging: same tab, same colours, same dialogs. | Fixed. A connection has an environment (its own, or from its group's name): a label in words on the tab, the bar and in dialogs. Production saves take Ctrl+Enter, not Enter. |
| 3 | A failed rollback reads "Not saved: …" in one line, though the version that failed its check **is** live on the server. | Fixed. Its own state, which says which version is live and offers the way out. |
| 4 | A rollback refused with "permission denied" offers "Save as root?" instead of saying the file needs recovery. | Fixed. Says the file needs recovery. |
| 5 | The connection dropping after the write (during read-back or the check) also reads "Not saved", though the file was written. | Fixed. "Unconfirmed", with how far it got; it can be looked at again. |
| 6 | A reload command that cannot run turns a finished save into "Not saved", and the next save then conflicts with itself. | Fixed. The save counts; the reload command's failure is told apart. |
| 7 | "Permission denied" takes Enter as "Save as root": pressing Enter twice after Ctrl+S writes as root. | Fixed. Only a click saves as root, and it is not offered to root. |
| 8 | Enter deletes: remote files, and saved connections. | Fixed. Deleting takes a click (or Tab to the button). |
| 9 | Reload throws unsaved edits away in one click, with no question and no way back. So does "Discard mine, load theirs". | Fixed. Asks; what was discarded can be brought back. |
| 10 | Reload while disconnected leaves the editor at "Reloading…" for good: it can no longer be saved. | Fixed. Says "not connected" and stays editable. |
| 11 | Files selected and then hidden by the filter (or by unticking Hidden) stay selected: Delete, Download and Compress act on rows you cannot see. | Fixed. Only rows in view stay selected. |
| 12 | "Type into several terminals" starts with **every** connected server ticked. | Fixed. Starts with only the server shown ticked. |
| 13 | Folder sync starts deletions from the same plain button as copies, and its button does not mention them. Local files it deletes are not backed up, and it does not say so. | Fixed. The button names copies and deletions per side, and a line says what has a backup and what does not. |
| 14 | Changing the direction or options after comparing leaves the old plan on screen, ready to run. | Fixed. A plan is only run with the folders and options it was made for. |
| 15 | Closing the "Edit on many servers" window while it saves cuts the connections in the middle of the save. | Fixed. It cannot be closed halfway through saving. |
| 16 | Closing a connection, or quitting, stops running transfers, syncs and multi-server saves without a word. | Fixed. Closing and quitting name what is still running. |
| 17 | Restoring a backup of a file open with unsaved edits makes two editors for one file, which overwrite each other's crash-recovery copy. | Fixed. The backup opens in the editor already open, for review. |
| 18 | A password prompt from another connection takes the keyboard while you type in a terminal, so a command (and its Enter) can go to the wrong server as a password. | Fixed. A question waits for a pause in the typing or a click, names its server, and keeps to it. |
| 19 | On a slow link the file list can jump back: an older folder's listing that arrives late replaces the folder you opened after it. | Fixed. A late listing of an older folder is ignored. |
| 20 | Deleting several files stops at the first error and reports only that; how many were already deleted is not said. | Fixed. Goes on, and lists each failure and how many were deleted. |

## P1

| # | Finding | Status |
|---|---|---|
| 21 | Editor line numbers are wrong below any wrapped line, and so are the change marks and "Go to line". | Fixed. |
| 22 | The conflict dialog has five equal buttons, no recommendation, and does not say what each one does to the server. | Fixed. One recommended choice; each says what it does to the server. |
| 23 | After a save it is hard to tell what happened: size, "save #1", backups and check run together in one grey line. | Fixed. "Saved to web-1, read back and verified", with Undo. |
| 24 | Terminal and file tabs share one row with Split, Local files, Forwards and Snippets, all drawn alike. | Fixed. Server tabs on top, a bar for the server, then its terminals and files. |
| 25 | No way to give the terminal or editor the whole window and get the layout back. | Fixed. Maximise (Ctrl+Shift+M). |
| 26 | Panel widths are kept per tab and forgotten on exit. | Fixed. Kept for the app, also after a small window. |
| 27 | Everything you can do with a file is behind a right click. | Fixed. A row of actions for what is selected, or for the folder. |
| 28 | "cd here in terminal" types into whatever runs in the terminal, vim included, and there is no way to open a terminal in a folder. | Fixed. "Open a terminal here". |
| 29 | No way from the terminal's folder to the file list, or from an open file to its place in the list. | Fixed. "Terminal's folder" and "Show in the file list". |
| 30 | Diffs are unified only, cannot be stepped through, and draw every line each frame (slow for large ones). | Fixed. One or two columns, Previous and Next, and only the rows in view are drawn. |
| 31 | Transfers do not say which server, and a copy between servers that failed is filed as cancelled. | Fixed. |
| 32 | Multi-server results after a failure still say "ready" for servers that were never tried. | Fixed, also in "Edit on many servers" and patches. |
| 33 | Changing the path or pressing Load again in "Edit on many servers" throws the typed change away. | Fixed. |
| 34 | A file deleted on the server while open cannot be saved back: the message offers nothing. | Fixed. It can be written again. |
| 35 | An empty list looks the same for an empty folder, a filter with no match, and hidden files. | Fixed, on both sides. |
| 36 | Bad octal permissions close the dialog and lose what was typed; a name already in use is only found out from the server's error. | Fixed. Checked while typing. |
| 37 | The Remote Desktop, WireGuard and Teleport state of a connection is not visible once it is open. | Fixed. The bar says how the server is reached. |
| 38 | "New folder" uses the folder shown when OK is pressed, which "follow the terminal" may have changed meanwhile. | Fixed. The dialog keeps the folder it was opened for. |
| 39 | Closing with unsaved edits does not say which files or where the edits are kept. | Fixed. |

## P2

| # | Finding | Status |
|---|---|---|
| 40 | No command search: features are found only by opening every menu. | Fixed. Ctrl+Shift+P also finds open tabs, files and connections. |
| 41 | "root" in the file toolbar does not say whether it is a state or an action. | Fixed. "AS ROOT" with Stop. |
| 42 | "More options" is one long list of unrelated settings. | Fixed. Sections that say what is set in them. |
| 43 | The keyboard's owner (list, terminal or editor) is hard to see. | Fixed. An outline in the accent colour. |
| 44 | Weak text is about 3:1 on its background, and small text is 9 pt. | Fixed. At least 4.5:1, and 11 pt; a test checks the themes. |
| 45 | "→" in "Tools → SSH keys" shows as an empty box: the interface font lacks it. | Fixed. A test checks every sign in the code. |
| 46 | Terminal tabs all read "Terminal 1", "Terminal 2"; a lasting one is told apart by a refresh symbol. | Fixed. The folder is in the name, and tabs can be named. |
| 47 | Backups are listed by raw file name, in UTC, without size. | Fixed. Age, time and size. Times are still UTC. |
| 48 | Terms differ: hosts / servers, change journal / history, bookmarks / saved folders, synchronise / sync. | Mostly fixed. "Servers", "history" and "sync" throughout; saved folders are still called bookmarks. |
| 49 | Tabs cannot be reordered, and those that do not fit are found only by scrolling. | Fixed. Drag to move; a menu lists those that do not fit. |
| 50 | Right click pastes into the terminal, which surprises people not used to PuTTY; there is no menu. | Fixed. A menu on new installations; older ones keep pasting, and either can be chosen (see Decisions). |

## P3

| # | Finding | Status |
|---|---|---|
| 51 | A computer icon on every row of the connection list says nothing. | Fixed. |
| 52 | The server's address is repeated in the status bar in very small type, and nowhere prominent. | Fixed. |
| 53 | Diff colours cover only the text, so blocks have ragged edges. | Fixed. |

## Found while using the new version

Found by going through the workflows below in the running app, and fixed.

| # | | Finding |
|---|---|---|
| 54 | P0 | One saved connection that could not be read emptied the whole list, which the next save wrote to disk. |
| 55 | P0 | A jump host's key or password question showed the name of the server behind it: a key could be trusted, or a password typed, for the wrong one. |
| 56 | P0 | A double click on "Trust and connect" also trusted the next server's key, which nobody had read. |
| 57 | P0 | Saving an edit to many production servers did not ask. |
| 58 | P1 | Deleting a jump host made the connections through it connect directly, without a word. The question now names them. |
| 59 | P0 | "Run on many servers" left some servers out silently, and retried by name, which two servers can share. |
| 60 | P0 | A checked patch could be applied after its folder was changed. |
| 61 | P1 | Ctrl+K, shown on the search box, belongs to the shell in a terminal: the server name typed after it ran as a command. Ctrl+Shift+K works everywhere. |
| 62 | P1 | After a file dialog or a window, the keyboard went to the terminal instead of the list. |
| 63 | P1 | The file lists could not be reached without a mouse. Ctrl+Shift+E goes there and back. |
| 64 | P1 | The history showed every save but could not bring an old version back. |
| 65 | P1 | Copying to another server switched tabs without saying so. |
| 66 | P1 | Quitting ended Remote Desktop connections without saying so. |
| 67 | P1 | Reconnecting moved away from the file being edited. |
| 68 | P2 | Long server names were cut at the end that tells them apart. |
| 69 | P2 | The row reached with the arrow keys scrolled out of view in long lists. |
| 70 | P2 | Sizes and dates on selected rows were hardly readable. |
| 71 | P2 | "Download…" did not ask where to when this computer's files were open. |
| 72 | P2 | Dialogs stretched across wide screens; windows opened over the connection list. |

### From an independent review of the code

A second reader looked only for ways to lose data, reach the wrong server or be
told something untrue. All of these were real and are fixed. Most were there
before this work; 77 and 78 came with it.

| # | Class | Finding |
| --- | --- | --- |
| 73 | P0 | After a connection's address was edited, the root password typed for the old server, its interrupted transfers and its checked plans carried over to the new one. They are dropped now, open files say where they came from, and saving them always shows a review. The password is also forgotten on Disconnect, as the dialog promised. |
| 74 | P0 | "Edit on many servers" saved to a server unticked after the preview. Changing the choice drops the preview. |
| 75 | P0 | Enter in a password question pressed the button of a dialog behind it, such as Save. Keys go only to the dialog in front. |
| 76 | P0 | A patch checked in one folder could be applied after the window was reopened for another, or as root. The check is dropped. |
| 77 | P1 | Restoring from the change history could pick another server with the same private address. The button names the server, and a different connection name is pointed out. |
| 78 | P1 | "Your earlier edits are kept" stopped being true at the next save. They are kept, with the version they were made on, so bringing them back still finds conflicts. |
| 79 | P1 | A restored backup was compared with the file as opened, not as it is now. |
| 80 | P1 | "Run again on the ones that failed" did not ask for production servers. |
| 81 | P1 | Saving to many servers and applying a patch said "check passed" when the checker was not installed, and left out a failed reload. |
| 82 | P2 | "Edit on many servers" stayed disabled after a slow load was given up. |
| 83 | P2 | "Browse as root" and a patch check stayed busy when asked while disconnected. |
| 84 | P1 | Upload and Delete in this computer's list also took selected files that the filter hid. |

Found while making the terminal's menu the default, and fixed:

| # | Class | Finding |
| --- | --- | --- |
| 85 | P1 | Over a program that uses the mouse, the menu opened with Shift+right click vanished when Shift was let go. |
| 86 | P1 | The Escape that closed the terminal's menu was also typed into the shell. |
| 87 | P1 | Clicks on a menu or dialog drawn over a program that uses the mouse could reach the program too. |
| 88 | P2 | After a click in the terminal's menu, such as on Copy, typing went nowhere until the terminal was clicked. |

## Workflows, before and after

| Workflow | Before | Now |
|---|---|---|
| Edit a config on production | Ctrl+S, Enter. The dialog does not name the server. | Ctrl+S, read the diff under "PRODUCTION web-1", Ctrl+Enter. Says "read back and verified". |
| Undo a bad save | Find the backup by its raw file name | "Undo this save…" in the editor, or restore from the history, reviewed as any save |
| A save cut off by the network | "Not saved", though it may have been | "Unconfirmed", with how far it got and "look again" |
| Find a feature | Open every menu | Ctrl+Shift+P |
| Delete files | Delete, Enter | Delete, then a click on "Delete from web-1" |
| Connect, edit and save without a mouse | Not possible | Ctrl+Shift+K, Ctrl+Shift+E, Enter, Ctrl+S, Ctrl+Enter |
| Change one file on ten servers | Preview, save | Preview, a question that names the production servers and those left out, save |

## How it was checked

In the running app on Linux, against two throwaway sshd's on one machine, with
sample data: making and importing connections, a jump host, switching and
reordering tabs, reopening the last session, a lasting terminal through a
dropped connection, editing with review, refused saves, a file changed by
someone else, a failed check, restoring from backups and from the history,
comparing and copying between two servers, uploading over existing files,
downloading 3000 files, a sync with a deletion, applying a patch,
running and editing on several servers, a drop with unsaved edits, quitting
with work pending, and the whole edit without a mouse. Also with 300
connections, a 4000 line diff, narrow windows, 1.75x scaling and all seven
themes.

Not checked by hand:

- Windows, macOS, Android and iOS: CI builds them (and starts the phone apps),
  but nobody has gone through this version there. `windows-testing.md` has the
  steps for Windows.
- A real Teleport cluster, WireGuard peer or Remote Desktop server: only their
  windows, with sample settings.
- Slow links: only by reading the code and cutting connections.
- Screen readers. egui offers its widgets to them; the terminal and the lists
  are drawn by hand and are not described.

## Decisions for the owner

- **Right click in a terminal** (decided): a menu on new installations.
  Installations from before keep PuTTY's way, which stays a setting.
- **Production always asks** before deleting, before a command on many servers
  and before saving to many, whatever "ask before deleting" says.
- **Ctrl+Shift+P** used to go to the connection search, now to all commands.
- **The file list does not refresh by itself.** F5 does, and so do the app's own
  changes.
- **History and backup times are UTC.** Local time needs a time zone library.
