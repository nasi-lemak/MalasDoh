# When something does not work

## Connecting

| What it says | What to look at |
| --- | --- |
| The server refused the login | The message lists what was offered and what the server accepts. A key must be in `~/.ssh/authorized_keys` of that user (SSH keys → Install on a server does it). |
| Something is there, but it did not talk SSH | The port belongs to another service, the server is too busy, or it has blocked your address after failed logins. |
| The host key has changed | Compare the fingerprints with someone who runs the server. After a reinstall it is expected; otherwise do not continue. The old key stays trusted until you accept the new one. |
| Asks for a password every time | "Remember" needs a keychain. On Linux that is a Secret Service (GNOME Keyring, KWallet); without one nothing is stored. |

## Saving

| What it says | What it means |
| --- | --- |
| The save was cut short | The connection went during the save, so nobody knows yet which version the server has. "Look at the server" reads the file and says. |
| A conflict: the file changed on the server | Someone, or a tool such as Ansible or Puppet, changed the file after you opened it. Compare, take over their changes, or keep yours. If a tool manages the file, change it there: it will write its version again. |
| No space left on device | Nothing was changed. The message says whether the server or this computer is full. The backup here must be written before a save starts. |
| The check failed, the original was put back | The output of the checker is shown. Your text is still in the editor. |
| Needs a terminal for sudo | `Defaults requiretty` in sudoers prevents sudo from programs. Use an exception for your user, or a connection as root. |

To go back to an earlier version: right-click the file → Backups…, or Tools →
Change history. Both show the difference first and save like any other edit.

## Terminal

- **A program does not react to the mouse, or MalasDoh does not:** programs that
  ask for the mouse get it. Hold Shift to select or open the menu.
- **Boxes instead of characters:** choose a font that has them in Settings →
  Appearance. The fonts installed on this computer are tried for writing the
  chosen one lacks.
- **Alt+letter types a character instead of reaching the shell:** Settings →
  General, "Alt with a key is a shortcut of the program".
- **Everything too small or too large:** Ctrl+Plus, Ctrl+Minus, Ctrl+0.

## The program itself

- **Does not open a window:** it needs OpenGL 2 or newer. In a virtual machine
  or over a remote desktop, `LIBGL_ALWAYS_SOFTWARE=1` helps on Linux; on
  Windows, a newer graphics driver.
- **Closed by itself:** `crash.log` in the data folder has a report. It can
  hold paths and host names, so look through it before you send it to anyone.
  Unsaved edits are offered again on the next start.
- **Starting it again only shows the first window:** there is one running copy
  for each data folder. For a second, separate one set `MALASDOH_HOME` to
  another folder.
- **Settings or connections are gone:** a file that cannot be read is copied
  beside it as `profiles.toml.unreadable` (or likewise), and the app says what
  it had to leave out.

## Updating and moving

New versions read the files of older ones; nothing has to be converted. An
older version may not know newer settings, so export your connections
(Connection → Export) before going back. To move to another computer, use the
same export. It is encrypted with a passphrase. Saved passwords and pasted keys
stay in the keychain of the old computer and are not in it.
