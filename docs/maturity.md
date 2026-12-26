# Maturity record

What the reliability and usability programme after 0.2.0 found, changed and
measured, and what is still open. "Before" is commit `e21b349`; "after" is this
version.

How it was checked: throwaway OpenSSH servers on one Linux machine, the real
app on virtual displays driven by keyboard and mouse, and the test suites. The
reviews were done by AI agents playing seven roles. **No person took part in a
usability study, and nothing here was checked on a physical phone, tablet, Mac
or Windows computer.**

## What changed

### Saving files

| Problem before | Evidence | Now | Tests | Still open |
|---|---|---|---|---|
| A connection lost during a save could leave a file half written | Connection cut at each stage | One script on the server checks, writes, reads back and puts the old version back if that fails; it finishes without the connection | `save_faults` (10) | A server that loses power within the write: the backup on this computer remains |
| A change by someone else between preview and write was lost | File changed inside that window | Checked again just before the write; it becomes a conflict | `save_faults` | – |
| MalasDoh dying during a save left no trace | Process killed during a save | A record made before the save is settled at the next connection by looking at the file | core and app tests | – |
| `.env` listed the backups of `.env.production` | Two such files | Backups are matched by exact name, and by the way the server is reached | core tests | – |
| Files not in UTF-8 could not be edited | Windows-1252, GB18030, Shift JIS, UTF-16 files | Opened and saved in their own encoding; a character that does not fit is refused before writing | core tests | The encoding is a guess where several fit; it can be chosen by hand |

### Transfers, sync, copies between servers

| Problem before | Evidence | Now | Tests | Still open |
|---|---|---|---|---|
| Cancelling an upload over a file left a mix of both, while the app said it had been cleaned up | Reproduced | The upload goes to a temporary name; the old file stays whole until the new one is complete | `transfer_faults` (6), `sshd` | Without a shell on the server it is written directly; the app says so |
| Sync wrote and deleted through links, and deleted excluded files with their folder without a backup | Reproduced | Links are not followed; only files that were shown are deleted, each backed up and in the change history | `sshd` | – |
| Copies between servers turned 0600 into 0644 | Reproduced | Permissions kept, contents compared by checksum, replaced files backed up | `sshd` | Links are left out, and named |

### Terminal

| Problem before | Evidence | Now | Tests | Still open |
|---|---|---|---|---|
| Endless output froze the window, up to 1.8 GB of memory | `yes` for 5 s: Ctrl+C not answered in 30 s | A time budget per frame, a bounded queue and SSH flow control: 0.09 s, 156 MB | app tests | – |
| Escape in Find froze the app | Reproduced (a lock taken twice) | Fixed, and the same pattern looked for elsewhere | app test | – |
| Making the window narrower cut lines; the scrollback jumped with new output | Reproduced | New engine (`alacritty_terminal`): lines wrap anew, the place is kept | app tests | – |
| A paste could contain keys that end the paste and run commands | Reproduced | Control characters are left out | app tests | – |
| Reconnecting threw the output away | Reproduced | Kept; Enter starts a new shell below | app tests | – |

### Working with files, connections and windows

- A path of a file typed in the path box opens it. A wrong one stays, to be corrected.
- Move, copy and duplicate on the server; Ctrl+Enter copies to the other pane.
- Several connections can be selected, moved, changed and deleted together.
- A refused login says what was offered and what the server takes. A port that
  does not speak SSH is named as such after a time limit.
- Files over 1.5 MB open in a light view; Find takes regular expressions.
- Small windows, and phones on their side, give the space to the work.
- The command search (Ctrl+Shift+P) knows other words for things ("tunnel",
  "diff", "tmux") and has compare, backups and lasting terminals.

### Privacy

| Problem before | Now | Tests |
|---|---|---|
| Deleting a connection left its proxy and RDP passwords in the keychain | All of its secrets are deleted | `nothing_of_a_deleted_connection_is_left` |
| Crash reports could quote text from memory | Quoted text is removed; readable only by the user | `private_tests` |
| Debug output of sign-in answers and WireGuard settings held secrets | It does not | `keys_do_not_show_in_logs` |
| New private files were created with default permissions | Created as 0600 | `private_tests` |
| Old backups were kept for ever, unseen | Settings shows their size and deletes those over 90 days, keeping each file's newest | `old_backups_leave_each_files_newest` |

## Measurements

One Linux VM with 4 cores and software rendering, client and servers together.
Only the comparison means something, not the absolute numbers.

| | Before | After |
|---|---|---|
| Endless output for 5 s: Ctrl+C answered | not within 30 s | 0.09 s |
| Same: most memory | 1327–1857 MB | 156 MB |
| Opening 1 / 3 / 9 MB files: CPU | 2.1 / 4.2 / 7.9 s | 2.1 / 1.2 / 1.0 s |
| Memory after the 9 MB file | 619 MB | 197 MB |
| A frame with 1,000 files, all selected | 5 ms | 0.23 ms |
| A frame with 10,000 files, all selected | 266–331 ms | 0.79 ms |
| A frame with 100,000 files, none / all selected | 28–31 ms / 36 s | 5.8 / 7.0 ms |
| Opening a folder with 100,000 files | 5.0 s | 4.0 s |
| Start to window | 0.16 s | 0.16 s |
| 25 / 50 connections reopened | 0.38 / 0.64 s | 0.46 / 0.68 s |
| Same: memory | 129 / 133 MB | 138 / 146 MB |
| Idle with 25 / 50 connections, share of a core | 3.4 / 3.2 % | 3.2 / 2.8 % |
| 2,000 files of 2 KiB: upload / over existing / download | 4.2 / 4.4 / 4.4 s | 5.3 / **12.7** / 5.5 s |
| One 200 MiB file: upload / over existing / download | 2.2 / 2.3 / 2.1 s | 2.4 / 2.9 / 2.5 s |
| 100 connections made and closed: open files | 11 → 11 | 11 → 11 |

**Slower than before:** uploading over many small existing files. Each is
checked, copied into place and checked again on the server, which starts a few
programs per file. That is the price of never leaving a file half replaced.
Reopening many connections also takes a little longer.

Repeat them with the ignored tests `throughput_and_leaks`
(`crates/malasdoh-core/tests/sshd.rs`) and `frame_times`
(`crates/malasdoh/src/browser.rs`), in a release build, with nothing else
running.

Not measured: slow or lossy networks, runs of many hours, power use.

## Ten jobs from start to end

Done in the running app with keyboard and mouse scripts.

| Job | Result |
|---|---|
| Reach a new server and look at a configuration file | Works; typing `user@host:port` of a saved server opens that one |
| Terminal → file → edit → check → terminal | Works; Escape did not leave Find (fixed) |
| Compare staging with production | Works; could not be found in the command search (fixed) |
| Bring back an earlier version | Works; same (fixed) |
| Continue an interrupted upload (1.5 GB, cut at 19 %) | Continued by itself after reconnecting; compared byte by byte |
| Go back into tmux after a lost connection | Works |
| Look into a failed service | Works; the found word was hard to read, Find files needed a click first (fixed) |
| One change on several servers | Preview for each server, then save; now starts with the open file |
| Urgent fix in the phone layout | Works; the path in the save dialog lost its end (fixed) |
| Go on after the app was killed | "Reopen last session", and the unsaved edit is offered |
