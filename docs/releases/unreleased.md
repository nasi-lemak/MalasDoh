Not released yet. What changes for someone who uses 0.2.0:

### Behaves differently

- **One running copy.** Starting MalasDoh again shows the window that is
  already open. A copy with its own `MALASDOH_HOME` is separate.
- **Alt works as Meta in terminals** (Alt+B, Alt+F). To type characters with
  Alt instead, turn it off in Settings → General.
- **Pastes leave out control characters**, and a single pasted line no longer
  runs by itself: its line end is dropped while "ask before pasting several
  lines" is on.
- **Terminals keep their output after a reconnect.** Enter starts a new shell
  below it.
- **Ctrl+Plus, Ctrl+Minus and Ctrl+0** set the size of the whole app and are
  remembered. Ctrl+Shift+Minus (Ctrl+_) goes to the program.
- **Ctrl+Q goes to the program in the terminal** and no longer quits (Linux,
  Windows).
- **In a split view, terminals stay on their side.** Ctrl+PgUp/PgDn and a click
  on a tab only move the keyboard; another tab opens on the side used last.
- **"Replace files?"** is answered with Ctrl+Enter, too.
- **Closing a terminal where something runs asks first.**
- **In small windows the connection list folds away** once a connection is
  shown. The button at the top left brings it back.
- **Names with numbers sort by the number:** web-2 before web-10, for
  connections and files.
- **Backups of servers behind a jump host, proxy or tunnel** go to a folder of
  their own. Older ones are still listed.
- **Android:** no autocorrection in text fields, since it changed host names
  and configuration.

### Safer

- A save cannot be left half done by a lost connection, and never overwrites a
  change made between the preview and the write.
- Uploads over existing files leave the old one whole until the new one is
  complete.
- "Permissions…" on files that differ sets nothing until you choose, and says so
  if a file or folder was refused.
- After a conflict on the same line, "Merge by hand" lets you save what you
  merged without overwriting blindly.
- Sync marks files that would replace a newer one.
- A full disk on the server leaves the old file as it was, and a retry waits
  for what the server is still doing.
- Folders that cannot be read are left out and named instead of stopping the
  transfer.
- A big paste no longer holds up the other terminals and files of a connection.
- Folder sync does not write or delete through links, deletes only the files it
  showed, and backs each one up.
- Copies between servers keep permissions and are checked by checksum.
- If MalasDoh or the computer dies during a save, the next start says so and
  looks at which version the server has.
- Deleting a connection deletes all of its passwords from the keychain.

### New

- Files in older encodings (Windows-1252, GB18030, Shift JIS, UTF-16 and
  others) open and are saved as they are.
- A new terminal engine: lines wrap anew when the window changes size, the
  scrollback stays put, wide characters and line drawing are right, and
  Ctrl+C stops any flood of output.
- Select several connections to move, change or delete them together; rename
  groups. PuTTY and WinSCP imports keep proxies and tunnels.
- Move, copy and duplicate files on the server. Ctrl+Enter copies to the other
  pane.
- Phones: landscape layout, editing keys, dialogs that scroll.
- Find in the editor takes regular expressions; Find files looks for names and
  says which folders it could not read.
- Permissions for several files and whole folders.
- Drag files onto a folder in the server's list to move or copy them there.
- Shift+Insert pastes; Shift+PgUp scrolls inside tmux.
- PuTTY's tunnels are imported.
- iOS: with the app lock on, the app switcher shows nothing.
- Settings show how much space backups take and can delete old ones.
