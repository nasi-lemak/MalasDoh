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

| After a conflict on the same line, only "Overwrite" led out, however carefully one had merged | Reproduced | "Merge by hand" compares with the server's version from then on, and says so in the review | `a_conflict_can_be_merged_by_hand` | – |

### Transfers, sync, copies between servers

| Problem before | Evidence | Now | Tests | Still open |
|---|---|---|---|---|
| Cancelling an upload over a file left a mix of both, while the app said it had been cleaned up | Reproduced | The upload goes to a temporary name; the old file stays whole until the new one is complete | `transfer_faults` (6), `sshd` | Without a shell on the server it is written directly; the app says so |
| Sync wrote and deleted through links, and deleted excluded files with their folder without a backup | Reproduced | Links are not followed; only files that were shown are deleted, each backed up and in the change history | `sshd` | – |
| A replacing upload on a full disk cut the old file short | Found in the second review; repeated with a file size limit and an 8 MB disk | What makes the file longer goes first and is taken back if it does not fit; the old file is then as it was | core test | – |
| Another try could write into the upload the server was still copying, and mix versions | Found in the third review; repeated with a slow disk | The server first takes each upload under a name of its own, one command at a time; a try whose end is not known is settled by comparing checksums before anything is sent again | `an_upload_is_put_in_place_once_at_a_time`, `transfer_faults` | Where the server hides other users' processes, theirs count as gone |
| A later refusal took back the warning that a file is incomplete | Traced in the code | Only a try that went well does | – | – |
| Recursive permissions were called set although folders were refused | Reproduced with a protected folder | Any refusal is an error, with its reason | `permissions_of_a_whole_folder` | – |
| On macOS and BSD servers, setting permissions of files gave an error although they were set | CI on macOS | The command is in the order all of them take | `permissions_of_a_whole_folder` | – |
| On macOS servers, a folder that was closed to its owner could not be opened again with all in it | CI on macOS | Folders are walked one by one, each opened before it is looked into | The same test, there and on Linux as an ordinary user | One command for each folder: about 3 s for 2,000 |
| "Permissions…" on several files made all like the first | Reproduced: 600 became 644 | Where they differ, nothing is set until it is chosen | `different_permissions_are_not_made_the_same_unasked` | – |
| Sync did not say that it replaces a newer file | Reproduced | Said in the warning colour | – | – |
| A folder that cannot be read stopped the whole transfer | Reproduced | Left out and named; the result is "not all", not success | `a_folder_that_could_not_be_read_is_not_all_well` | – |
| Cancelled uploads and copies between servers were missing in the change history | Reproduced | They are in it | app tests | – |
| Editing on many servers called an unknown outcome "not saved" | Traced in the code | A third state: "not known, look at the server" | app test | – |
| Copies between servers turned 0600 into 0644 | Reproduced | Permissions kept, contents compared by checksum, replaced files backed up | `sshd` | Links are left out, and named |

### Terminal

| Problem before | Evidence | Now | Tests | Still open |
|---|---|---|---|---|
| Endless output froze the window, up to 1.8 GB of memory | `yes` for 5 s: Ctrl+C not answered in 30 s | A time budget per frame, a bounded queue and SSH flow control: 0.09 s, 156 MB | app tests | – |
| Escape in Find froze the app | Reproduced (a lock taken twice) | Fixed, and the same pattern looked for elsewhere | app test | – |
| Making the window narrower cut lines; the scrollback jumped with new output | Reproduced | New engine (`alacritty_terminal`): lines wrap anew, the place is kept | app tests | – |
| A paste could contain keys that end the paste and run commands | Reproduced | Control characters are left out | app tests | – |
| Pasting 1.4 MB into a program that reads nothing stopped the whole connection | Reproduced | Typing and pasting have a task of their own; 1.6 MB arrived byte for byte while files were browsed | `a_big_paste_does_not_hold_up_the_connection` | – |
| Ctrl+Q quit the app instead of going to the program | Reproduced in nano | It goes to the program | app test | On macOS ⌘Q quits, as usual there |
| In a split view, terminals changed sides, and shortcuts and snippets acted on the other one | Reproduced | Each side stays; the one used last is meant | `in_a_split_view_each_side_stays_where_it_is` | – |
| Closing a terminal with a running program did not ask | Reproduced | It asks, where a full-screen program or a busy shell can be told | app tests | Prompts of other programs (Python, psql, ssh inside ssh) look like the shell's, and it does not ask |
| Reconnecting threw the output away | Reproduced | Kept; Enter starts a new shell below | app tests | – |

### Working with files, connections and windows

- A path of a file typed in the path box opens it. A wrong one stays, to be corrected.
- Move, copy and duplicate on the server; Ctrl+Enter copies to the other pane.
- Several connections can be selected, moved, changed and deleted together.
- A refused login says what was offered and what the server takes. A port that
  does not speak SSH is named as such after a time limit.
- Files over 1.5 MB open in a light view; Find takes regular expressions.
- Permissions of several files, and of whole folders, with files and folders set apart.
- Dropping a file on a folder in the list moves or copies it there.
- Transfers are listed below the files, newest first, and no longer move them.
- The connection list marks the server in front. Tabs that do not fit go on a new row.
- PuTTY's tunnels are imported with its sessions.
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
| 2,000 files of 2 KiB: upload / over existing / download | 4.2 / 4.4 / 4.4 s | 4.6 / **11.6** / 5.0 s |
| One 200 MiB file: upload / over existing / download | 2.2 / 2.3 / 2.1 s | 2.4 / 2.3 / 2.1 s |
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

## Reviews

Three rounds. In the first two, seven roles looked at the app and its source,
each with its own servers:
Linux administrator, Windows administrator, desktop design, first-time user,
phone user, Rust engineer, data integrity.

In the third, two roles (data integrity, Linux administrator) looked only for
what the second round's fixes had broken or missed.

| | First round | Second round | Third round |
|---|---|---|---|
| Looked at | `e21b349` | `f3c79b4` | `0a427c1` |
| Worst findings (P0) | 11: a freeze on Escape in Find, uploads and sync that lost data, permissions lost between servers, two running copies overwriting each other's settings, … | 3: the full disk above (found by two roles), Ctrl+Q | 3: mixed versions after an overlapping try, a warning taken back too early, recursive permissions |
| Outcome | All P0 and P1 fixed; what was not is under "Still open" | All P0, P1 and P2 fixed or listed below | All P0 and P1 fixed; P2 fixed or listed below |

The second round also looked again at the first round's P0 and P1 findings. The
fixes of the third were checked by tests and in the running app, but no
reviewer has seen them.

## Tests

| | Before | Now |
|---|---|---|
| Core, unit | 98 | 120 |
| Core, mostly against real OpenSSH servers | 42 | 59 |
| App | 110 | 142 |

New suites: `save_faults` (a connection or server process lost at each stage
of a save) and `transfer_faults` (the same for transfers). All run on Linux in
CI; the unit tests on Windows and macOS too. The phone apps are built and
started in the Android emulator and the iOS simulator.

## Known defects and limits

- Without a shell on the server (SFTP only), a file is replaced by writing
  into it: a lost connection can leave it incomplete. The app says so, keeps
  the backup, and offers to finish.
- The time of files is shown in UTC, and the list does not follow changes by
  others until it is refreshed.
- A server that loses power in the middle of a save has what it had written.
  The backup is on this computer.
- The encoding of an old text file is a guess where several fit.
- Closing a terminal asks only where a running program can be told from the
  shell (see Terminal above).
- "Connection lost" covers the last lines of the terminal until it is
  reconnected.
- The menus at the top cannot be opened with F10 or Alt.
- Phones say "this computer" in some places where they mean the phone.
- Reopening 50 connections takes 0.04 s longer than before.

Limits of the interface library (egui):

- No screen reader support on phones, and only what AccessKit offers on
  computers.
- Phone text fields lack the system's own selection handles and magnifier.
- Right-to-left text is not laid out as such, on any platform.

## What only real hardware can show

- [ ] Windows: SmartScreen, the keychain, high-DPI screens and moving between
  two of them, AltGr layouts, PuTTY/WinSCP import from the real registry
  (docs/windows-testing.md)
- [ ] macOS: Gatekeeper, Option as Meta, ⌘ shortcuts, the keychain prompt,
  trackpad scrolling
- [ ] Linux: Wayland with fractional scaling, fcitx/ibus input, GNOME and KDE
  keyrings
- [ ] Android phone: Gboard, Samsung and SwiftKey keyboards, the foreground
  service through a night, battery optimisation, fingerprint
- [ ] iPhone and iPad: Face ID, the cover in the app switcher, hardware
  keyboard, Split View, reconnecting after minutes in the background
- [ ] HarmonyOS: everything; it is only compiled here
- [ ] Networks: 200 ms and more, packet loss, Wi-Fi to mobile, sleep and wake,
  a VPN that comes and goes
- [ ] A day of work: memory and connections after 8 hours
- [ ] Graphics cards: frame times and power use

## How mature each platform is

| Platform | State | Why |
|---|---|---|
| Linux | Ready for daily use | Tested throughout, though on X11 with software rendering only |
| Windows | Beta | Built and unit-tested in CI; nobody has gone through the checklist on a real one; not signed |
| macOS | Beta | The same; not signed |
| Android | Early beta | Starts and connects in the emulator; never on a phone |
| iOS and iPadOS | Early beta | Starts in the simulator; never on a device |
| HarmonyOS | Experimental | Compiles |

## Would a professional use it every day?

**On Linux, for terminals, files and careful editing of configuration: yes, by
what could be tested here.** The last reviewers did not go that far: one would
use it daily for terminals and editing but not for replacing large files or
recursive permissions, the other not as the main terminal because of the split
view. Those three things have been fixed since; whether that changes their
answer has not been asked.

Saving is where it is ahead of a terminal and an SFTP client side by side:
preview, conflicts, checks before and after, undo.

What would hold somebody back: no signed builds; nobody has yet used it for a
week on a real desktop; no plugins or scripting; no team-shared connections;
on Windows and macOS, the missing check on real computers. **On phones it is
a tool for an urgent fix, not a daily one.**
