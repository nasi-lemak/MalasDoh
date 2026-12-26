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
- Settings show how much space backups take and can delete old ones.
