# Design decisions

Why some things are as they are, so that they are not undone by accident.
Newest last. A decision that no longer holds is changed here, with the reason.

## 1. One native Rust app on every system

The core (`malasdoh-core`) knows nothing about windows; the interface
(`malasdoh`) is one egui library that the desktop, Android, iOS and
HarmonyOS programs all start. No web view, no background service, no
account. Cost: some things a system gives its own widgets for free, such as
descriptions for screen readers on phones, have to wait for egui or be
written by hand.

## 2. A save is one script on the server

The new contents are sent to a temporary file first. Then one script checks
that the file is still the version that was reviewed, writes it in place
(so owner, permissions, ACLs, SELinux label and links stay), reads it back and,
if that fails, puts the old one back. A connection that drops cannot leave
the script half done, because the server finishes it alone.

Not chosen: writing a new file and renaming it over the old one. It is atomic
but loses the owner, ACLs and hard links, and fails where only the file is
writable. The remaining window, a server that loses power within the write,
is covered by the backup on this computer, which is on disk before the save
starts.

## 3. An outcome that is not known is called unknown

"Saved" is said only after the contents were read back. When the answer is
lost, the file is "Unconfirmed" until it was looked at again. If MalasDoh
itself dies in between, a record made before the save is settled at the next
connection.

## 4. An upload never touches the old file until all of it is there

It goes to a temporary name beside the target. Without a shell on the server
to put it in place it is written directly, and the app says so.

## 5. Folder sync does not follow links

Neither to write nor to delete. What is a link on one side and a real folder
on the other is left alone and named. A sync deletes only the files it showed.

## 6. The terminal stands on `alacritty_terminal`

The earlier parser cut lines when the window shrank and lost its place in the
scrollback. Alacritty's engine is maintained, tested against real programs and
free of drawing code; MalasDoh draws its cells and handles keys, mouse and
paste itself.

Output is processed for a few milliseconds a frame. What is left waits in a
bounded queue and SSH's flow control slows the server down, so Ctrl+C is
answered during any flood.

## 7. One running copy for each data folder

Two copies wrote over each other's connections and settings. A second start
brings the first window to the front. `MALASDOH_HOME` gives a separate copy.

## 8. Backups are kept for each route

`10.0.0.5` behind two jump hosts is two servers. Connections that go through
a jump host, proxy or WireGuard tunnel have a folder with a suffix of their
own. Backups from before are still listed for all of them.

## 9. Backups are never deleted by themselves

They are what is left when all else went wrong. Settings show how much they
take and can delete those over 90 days old, always keeping each file's
newest.

## 10. Production asks more

Deleting, running a command on many servers and saving to many always ask on
production, and saving takes Ctrl+Enter instead of Enter, whatever the other
settings say.
