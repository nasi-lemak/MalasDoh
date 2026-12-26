//! One connection tab: its SSH connection, terminals, file browser and open
//! files. UI methods never block; every network operation runs as a task and
//! reports back as a [`SessionMsg`].

mod edits;
mod files;
mod panes;
mod terminals;
mod transfers;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Instant, SystemTime};

use egui::RichText;
use malasdoh_core::AppPaths;
use malasdoh_core::drafts::Draft;
use malasdoh_core::edit::{self, Access, EditSession, Over, RemoteIo, SaveError, SaveOptions, SaveReport, Stage};
use malasdoh_core::journal::{self, Journal};
use malasdoh_core::known_hosts::KnownHosts;
use malasdoh_core::profile::Profile;
use malasdoh_core::secrets::SecretStore;
use malasdoh_core::sftp::{self, Progress, RemoteEntry, RemoteFs};
use malasdoh_core::ssh::{self, ConnectContext, Connection, HostKeyError, ShellEvent};
use malasdoh_core::text::{self, Encoding, NotText};
use malasdoh_core::transfer::{self, Ended, Job};
use malasdoh_core::validate::find_rule;
use tokio::sync::{mpsc, oneshot};

use crate::bridge::{Events, SessionId, UiPrompter};
use crate::browser::{self, Browser};
use crate::compare::{CompareRequest, Side};
use crate::dlg::count;
use crate::editor::{Editor, EditorAction, Place, SaveNote, Saved, State as EditorState, Trouble, TroubleKind};
use crate::find_ui::{FindAction, FindWindow};
use crate::forwards::{ForwardMsg, Forwards};
use crate::identity::Who;
use crate::local::{LocalAction, LocalBrowser};
use crate::logview::{LogAction, LogView};
use crate::settings::Settings;
use crate::sync_ui::{SyncMsg, SyncWindow};
use crate::terminal::Terminal;
use malasdoh_core::commands;

/// What every session needs from the app.
#[derive(Clone)]
pub struct Shared {
    pub drafts: malasdoh_core::drafts::Drafts,
    pub rt: tokio::runtime::Handle,
    pub events: Events,
    pub secrets: Arc<dyn SecretStore>,
    pub known_hosts: KnownHosts,
    pub paths: AppPaths,
    /// WireGuard configurations (no keys), kept current by the app.
    pub wireguard: malasdoh_core::wireguard::Configs,
    /// Keys pasted into Tools → SSH keys, kept current by the app.
    pub stored_keys: malasdoh_core::stored_keys::StoredKeys,
    /// Settings → Transfers, kept current by the app.
    pub transfer: Arc<std::sync::RwLock<malasdoh_core::transfer::TransferOptions>>,
}

/// Typed into a new terminal when "follow the terminal" is on: bash and zsh
/// then report their folder (OSC 7) at each prompt. Inside tmux the report
/// is wrapped so tmux passes it on (lasting terminals allow that). The
/// screen is cleared so the typed line does not stay; the leading space
/// keeps it out of history where the shell ignores such lines.
const FOLLOW_HOOK: &str = concat!(
    r#" if [ -n "$TMUX" ]; then _malasdoh_o='\033Ptmux;\033\033]7;'; _malasdoh_c='\007\033\\';"#,
    r#" else _malasdoh_o='\033]7;'; _malasdoh_c='\007'; fi;"#,
    r#" if [ -n "$ZSH_VERSION" ]; then _malasdoh_cwd() { printf "${_malasdoh_o}file://%s%s${_malasdoh_c}" "$HOST" "$PWD"; };"#,
    // `eval`: POSIX sh cannot even parse zsh's array syntax.
    r#" eval 'precmd_functions+=(_malasdoh_cwd)'; elif [ -n "$BASH_VERSION" ]; then"#,
    r#" PROMPT_COMMAND='printf "${_malasdoh_o}file://%s%s${_malasdoh_c}" "$HOSTNAME" "$PWD"'"${PROMPT_COMMAND:+;$PROMPT_COMMAND}"; fi; clear"#,
    "\r"
);

/// Typed into a new shell to start or rejoin lasting terminal `name`. `exec`,
/// so leaving tmux ends the SSH channel too; the leading space keeps it out
/// of history where the shell ignores such lines.
///
/// In this tmux session only (the user's own tmux settings are left alone):
/// the mouse is on, so a swipe or the wheel scrolls tmux's history (the
/// terminal's own has nothing: tmux redraws the screen), and passthrough is
/// allowed, for the folder reports "follow the terminal" uses. `-q`: older
/// tmux without them just goes without.
fn lasting_command(name: &str) -> String {
    format!(
        " if command -v tmux >/dev/null 2>&1; then exec tmux new-session -A -s {name} \\; \
         set-option -q mouse on \\; set-option -wq allow-passthrough on; \
         elif command -v screen >/dev/null 2>&1; then exec screen -D -RR -S {name}; \
         else echo 'MalasDoh: a lasting terminal needs tmux or screen on the server (e.g. apt install tmux).'; fi\r"
    )
}

/// What the server has for lasting terminals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Multiplexer {
    Tmux,
    Screen,
    /// Neither: terminals there are ordinary ones.
    Missing,
}

/// Prints which of tmux and screen the server has, tmux first.
const MULTIPLEXER_CHECK: &str = "if command -v tmux >/dev/null 2>&1; then echo tmux; \
     elif command -v screen >/dev/null 2>&1; then echo screen; else echo none; fi";

/// Names MalasDoh gives lasting terminals (and so trusts in a command line).
fn is_lasting_name(name: &str) -> bool {
    name.strip_prefix("malasdoh-")
        .is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

pub enum SessionMsg {
    /// Connecting needs a Teleport login for this cluster first.
    TeleportLogin(malasdoh_core::teleport::ClusterId),
    /// Lasting terminals on the server: name, and whether something is attached.
    LastingList(Vec<(String, bool)>),
    /// Whether the server has tmux or screen.
    Multiplexer(Multiplexer),
    /// Something to tell the user (an error?).
    Notice(String, bool),
    RootFs(Result<RemoteFs, String>),
    PatchChecked(Result<Vec<crate::patch_ui::FileCheck>, String>),
    PatchApplied(Vec<(String, Result<SaveNote, String>)>),
    LogData {
        id: u64,
        data: Vec<u8>,
        /// As for a terminal's output.
        room: Option<tokio::sync::OwnedSemaphorePermit>,
    },
    LogEnded {
        id: u64,
        why: String,
    },
    /// The paths, and why some may be missing.
    FindDone {
        result: Result<(Vec<String>, Option<String>), String>,
    },
    Forward(ForwardMsg),
    Sync(SyncMsg),
    Connected {
        conn: Arc<Connection>,
        fs: Result<(RemoteFs, String), String>,
    },
    Failed {
        error: String,
        forgettable_key: bool,
    },
    ShellOutput {
        term: u64,
        data: Vec<u8>,
        /// Room for more in the terminal's share of what may wait for the
        /// screen: given back when this is dropped.
        room: Option<tokio::sync::OwnedSemaphorePermit>,
    },
    ShellExited {
        term: u64,
        status: Option<u32>,
    },
    ShellFailed {
        term: u64,
        error: String,
    },
    Listing {
        /// Which request this answers.
        seq: u64,
        path: String,
        result: Result<Vec<RemoteEntry>, String>,
    },
    /// The folder asked for is a file.
    NotAFolder {
        seq: u64,
        path: String,
    },
    OpDone {
        result: Result<String, String>,
    },
    /// `restore`: replace the editor text with this (a backup) and review the save.
    Opened {
        path: String,
        sudo: bool,
        result: anyhow::Result<(EditSession, Access)>,
        reload: Option<u64>,
        restore: Option<String>,
    },
    Saved {
        editor: u64,
        result: Result<(EditSession, SaveReport), SaveFailure>,
    },
    /// What an unconfirmed save left on the server.
    Settled {
        editor: u64,
        result: Result<(EditSession, edit::Settled), String>,
    },
    /// The version from before a failed save is back, or could not be put
    /// back. With it, where the version it replaced is kept.
    PutBack {
        editor: u64,
        result: Result<(EditSession, Option<PathBuf>), String>,
    },
    /// A transfer run elsewhere (a copy between servers) finished.
    TransferDone {
        id: u64,
        result: Result<String, String>,
    },
    /// The files of a queued transfer are known, and which of them are
    /// already at the destination (`place` names it).
    JobPlanned {
        id: u64,
        job: Result<Job, String>,
        replaced: Vec<malasdoh_core::replace::Replaced>,
        place: String,
    },
    /// A reviewed upload backed up what it replaces and can start.
    JobReady {
        id: u64,
        job: Job,
        saved: Vec<(String, PathBuf, PathBuf)>,
        too_big: usize,
        failed: usize,
    },
    /// A run of a queued transfer ended.
    JobRan {
        id: u64,
        job: Job,
        ended: Result<Ended, String>,
    },
    ExternalReady {
        session: EditSession,
        local: PathBuf,
        access: Access,
    },
    SudoReady {
        password: Result<Option<String>, String>,
        warning: Option<String>,
        then: AfterSudo,
    },
}

pub enum SaveFailure {
    Conflict(Vec<u8>),
    /// `session` is the editor's base afterwards (after a rollback, the
    /// server holds the original again).
    Check {
        rule: String,
        output: String,
        rolled_back: bool,
        session: Box<EditSession>,
    },
    PermissionDenied(String),
    Deleted,
    /// The server may have something other than the original.
    Trouble(Trouble),
    /// Nothing was written.
    Other(String),
}

struct NotOpened {
    path: String,
    sudo: bool,
    why: OpenWhy,
}

enum OpenWhy {
    /// Not Unicode, or not what it was opened as.
    Encoding(String),
    /// Not readable by this user.
    Denied,
}

#[derive(Clone)]
pub enum AfterSudo {
    Open(String, Encoding),
    Save {
        editor: u64,
        over: Over,
        check: bool,
    },
    Reload(u64, Encoding),
    LookAgain(u64),
    PutBack(u64),
    RestoreBackup {
        path: String,
        backup: PathBuf,
    },
    /// A file operation command, and what to say when it worked.
    Run {
        cmd: String,
        what: &'static str,
        done: String,
    },
    Follow(String),
    Find(String),
    Restore(Box<Draft>),
    RootBrowse,
    PatchCheck {
        text: String,
        base: String,
        strip: usize,
    },
    PatchApply,
}

impl AfterSudo {
    /// The open file it is for.
    fn editor(&self) -> Option<u64> {
        match self {
            Self::Save { editor: id, .. } | Self::Reload(id, _) | Self::LookAgain(id) | Self::PutBack(id) => Some(*id),
            _ => None,
        }
    }
}

/// Where a connection leads: the servers on the way and how the first is
/// reached. Two with the same address can be different servers behind
/// different jump hosts.
fn destination(chain: &[Profile]) -> Vec<(&str, u16, &str, &malasdoh_core::proxy::Proxy)> {
    chain.iter().map(|p| (p.host.as_str(), p.port, p.user.as_str(), &p.proxy)).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConnState {
    Connecting(String),
    Connected,
    Failed { error: String, forgettable_key: bool },
    Disconnected,
}

enum ShellCmd {
    Input(Vec<u8>),
    Resize(u16, u16),
}

pub struct TermPane {
    pub id: u64,
    pub term: Terminal,
    tx: Option<mpsc::UnboundedSender<ShellCmd>>,
    /// The tmux (or screen) session this terminal runs in, for a "lasting"
    /// terminal: it keeps running on the server when the connection drops,
    /// and the tab goes back to it on reconnect.
    pub lasting: Option<String>,
    /// The shell itself ended (`exit`), not the connection.
    ended: bool,
    /// Typed into since it opened.
    pub used: bool,
    /// "Terminal 2": stays the same when others close.
    number: usize,
    /// A name given by hand.
    pub name: Option<String>,
}

impl TermPane {
    /// Connected to a running shell.
    pub fn is_live(&self) -> bool {
        self.tx.is_some()
    }

    /// Its name, or its number and the folder it is in.
    pub fn title(&self) -> String {
        if let Some(n) = &self.name {
            return n.clone();
        }
        let folder = self.term.cwd.as_deref().map(|d| match malasdoh_core::sftp::file_name(d) {
            "" => "/",
            name => name,
        });
        match folder {
            Some(f) => format!("Terminal {} · {f}", self.number),
            None => format!("Terminal {}", self.number),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Pane {
    Term(u64),
    Editor(u64),
    Log(u64),
}

/// A file opened in the user's own editor, watched for saves.
struct ExternalEdit {
    local: PathBuf,
    session: EditSession,
    access: Access,
    /// Size and time of the version last taken, and of the one last seen: an
    /// editor may still be writing it.
    taken: Option<(u64, SystemTime)>,
    seen: Option<(u64, SystemTime)>,
    /// The connection goes to another server since.
    moved: bool,
}

/// On a narrow screen (a phone), the parts shown side by side on a wide one
/// take turns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompactView {
    /// Terminals and open files.
    #[default]
    Panes,
    /// The server's files.
    Files,
    /// This device's files.
    Local,
}

/// How much of a terminal's output may wait to be shown, in bytes; the program
/// waits after that. Little enough for Ctrl+C to be seen to work.
const OUTPUT_WAITING: usize = 512 * 1024;

/// The upload's file dialog, whose answer may come later (phones).
pub const UPLOAD_ID: &str = "upload";

/// The file lists of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum List {
    Server,
    Local,
}

pub struct Session {
    pub id: SessionId,
    pub profile: Profile,
    chain: Vec<Profile>,
    pub state: ConnState,
    conn: Option<Arc<Connection>>,
    fs: Option<RemoteFs>,
    pub terms: Vec<TermPane>,
    /// The server's lasting terminals, for "Reattach"; `None` while asking.
    pub lasting_list: Option<Vec<(String, bool)>>,
    /// Whether the server has tmux or screen; `None`: not known yet.
    multiplexer: Option<Multiplexer>,
    /// Asking the server which it has.
    multiplexer_asked: bool,
    /// Lasting terminals to open once that is known: names to go back to,
    /// or `None` for a new one.
    queued_lasting: Vec<Option<String>>,
    /// Connecting again after a drop (not a disconnect on purpose).
    after_drop: bool,
    /// Asked for in a terminal: the app connects again.
    pub reconnect: bool,
    /// Offer lasting terminals: ordinary ones just ended with a drop.
    pub offer_lasting: bool,
    /// The lasting-terminal choices changed; the app saves them to the
    /// connection.
    pub lasting_choice_changed: bool,
    pub editors: Vec<Editor>,
    pub active: Option<Pane>,
    pub browser: Browser,
    pub questions: VecDeque<crate::bridge::Asked>,
    /// sudo access once it has been checked; kept in memory only.
    sudo: Option<Access>,
    /// Files copied at once by this connection's transfers.
    transfer_limit: Option<(usize, Arc<tokio::sync::Semaphore>)>,
    externals: Vec<ExternalEdit>,
    last_external_check: Instant,
    next_id: u64,
    pub toast: Option<(String, bool, Instant)>,
    backups_view: Option<(String, Vec<PathBuf>)>,
    pub forwards: Forwards,
    pub sync: SyncWindow,
    /// The local file pane, when shown.
    pub local: Option<LocalBrowser>,
    /// Paths the user asked to copy to another server; the app picks it up.
    pub cross_copy: Option<Vec<String>>,
    /// Transfers waiting for "Replace files?", first shown first.
    reviews: Vec<crate::replace_ui::Review>,
    /// Backups of server files that queued uploads replace, by queue row:
    /// (remote path, local file, backup), for the change journal.
    upload_backups: std::collections::HashMap<u64, Vec<(String, PathBuf, PathBuf)>>,
    /// A comparison to open; the app picks it up.
    pub compare: Option<CompareRequest>,
    /// A path whose change history to show; the app picks it up.
    pub history: Option<String>,
    /// "Edit on many servers" asked for this file (as root?).
    pub edit_many: Option<(String, bool)>,
    /// What to reopen once connected (from the last run).
    pub restore: Option<crate::restore::Tab>,
    pub logs: Vec<LogView>,
    pub find: FindWindow,
    /// The bookmarks changed; the app saves them to the connection.
    pub bookmarks_changed: bool,
    /// The pane shown beside the active one.
    pub split: Option<Pane>,
    /// The split side had the keyboard last: commands are for that one.
    split_last: bool,
    /// Disconnected on purpose (not dropped): not reconnected by itself.
    pub disconnected_by_user: bool,
    /// On a narrow screen, which one of the side-by-side parts is shown.
    pub compact_view: CompactView,
    /// The active pane last frame: a file that opens is shown.
    pub compact_seen: Option<Pane>,
    /// What was typed into terminals this frame (terminal id, bytes), for
    /// sending to other servers too.
    pub typed: Vec<(u64, Vec<u8>)>,
    /// Files being opened (and whether as root): asking twice opens one.
    opening: std::collections::HashSet<(String, bool)>,
    /// A file that could be opened another way.
    not_opened: Option<NotOpened>,
    /// The next attempt to connect asks about a changed host key.
    pub ask_changed_key: bool,
    /// Unsaved edits from an earlier run, offered once connected.
    pub found_drafts: Vec<Draft>,
    /// Typed in the search box and not in the connection list (yet).
    pub quick: bool,
    /// The connection just came up; the app takes note.
    pub just_connected: bool,
    /// The attempt to connect, to stop it.
    connecting: Option<tokio::task::AbortHandle>,
    /// A changed file asked to close: save it first?
    close_ask: Option<u64>,
    /// A terminal asked to close, where something runs.
    end_ask: Option<u64>,
    /// Close this file once its save is done.
    close_after_save: Option<u64>,
    /// Your own file access, kept while browsing as root.
    fs_user: Option<RemoteFs>,
    pub patch: crate::patch_ui::PatchWindow,
    /// A file was opened: it takes the keyboard, unless that is in use.
    focus_if_idle: bool,
    /// The terminal being given a name, and the name so far.
    pub renaming: Option<(Pane, String)>,
    /// The folder the next new terminal starts in.
    start_dir: Option<String>,
    /// Folder listings asked for so far: only the last one's answer counts,
    /// or a slow one would take the list back to where it was.
    listing: u64,
    /// The list is on its way to another folder.
    moving: bool,
}

impl Session {
    pub fn new(id: SessionId, chain: Vec<Profile>) -> Self {
        let profile = chain.last().cloned().expect("chain has a target");
        let forwards = Forwards::new(&profile.forwards);
        let bookmarks = profile.bookmarks.clone();
        Self {
            id,
            profile,
            chain,
            state: ConnState::Connecting("Starting…".into()),
            conn: None,
            fs: None,
            terms: Vec::new(),
            lasting_list: None,
            multiplexer: None,
            multiplexer_asked: false,
            queued_lasting: Vec::new(),
            after_drop: false,
            reconnect: false,
            offer_lasting: false,
            lasting_choice_changed: false,
            editors: Vec::new(),
            active: None,
            browser: {
                let mut b = Browser::new(id);
                b.bookmarks = bookmarks;
                b
            },
            questions: VecDeque::new(),
            sudo: None,
            transfer_limit: None,
            externals: Vec::new(),
            last_external_check: Instant::now(),
            next_id: 1,
            toast: None,
            backups_view: None,
            forwards,
            sync: SyncWindow::default(),
            local: None,
            cross_copy: None,
            reviews: Vec::new(),
            upload_backups: Default::default(),
            compare: None,
            history: None,
            edit_many: None,
            restore: None,
            logs: Vec::new(),
            find: FindWindow::default(),
            bookmarks_changed: false,
            split: None,
            split_last: false,
            disconnected_by_user: false,
            compact_view: CompactView::default(),
            compact_seen: None,
            typed: Vec::new(),
            opening: Default::default(),
            not_opened: None,
            ask_changed_key: false,
            found_drafts: Vec::new(),
            quick: false,
            just_connected: false,
            connecting: None,
            close_ask: None,
            end_ask: None,
            close_after_save: None,
            fs_user: None,
            patch: Default::default(),
            focus_if_idle: false,
            renaming: None,
            start_dir: None,
            listing: 0,
            moving: false,
        }
    }

    fn next(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// The mark for its state: a different shape and colour for each.
    pub fn status_mark(&self, ctx: &egui::Context) -> (&'static str, egui::Color32) {
        let sem = crate::look::sem(ctx);
        match self.state {
            ConnState::Connected => ("●", sem.online),
            ConnState::Connecting(_) => ("◌", sem.warn),
            ConnState::Failed { .. } => ("✖", sem.bad),
            ConnState::Disconnected => ("○", sem.bad),
        }
    }

    /// What is between this computer and the server: the first hop's proxy,
    /// then the jump hosts. `None`: nothing.
    pub fn route(&self) -> Option<String> {
        let (_, hops) = self.chain.split_last()?;
        let proxy = &self.chain[0].proxy;
        let mut way: Vec<String> = Vec::new();
        if !proxy.is_none() {
            way.push(match proxy {
                malasdoh_core::proxy::Proxy::Command { .. } => "a proxy command".into(),
                p => p.label(),
            });
        }
        way.extend(hops.iter().map(|p| p.display_name()));
        (!way.is_empty()).then(|| way.join(", then "))
    }

    /// What closing the connection now would stop, in words.
    pub fn work(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .browser
            .transfers
            .items
            .iter()
            .filter(|t| t.is_unfinished())
            .map(|t| if t.is_active() { t.label.clone() } else { format!("{} (waiting)", t.label) })
            .collect();
        if self.sync.running() {
            v.push("Syncing folders".into());
        }
        if self.patch.busy {
            v.push("Applying a patch".into());
        }
        v.extend(self.editors.iter().filter_map(|e| match &e.state {
            crate::editor::State::Busy(what) => {
                Some(format!("{}: {what}", malasdoh_core::sftp::file_name(&e.session.path)))
            }
            _ => None,
        }));
        v
    }

    /// Terminals where a program runs that closing them ends.
    pub fn programs(&self) -> Vec<String> {
        let ends = |t: &&TermPane| t.is_live() && t.lasting.is_none() && t.term.running();
        self.terms.iter().filter(ends).map(|t| format!("What runs in \u{201c}{}\u{201d}", t.title())).collect()
    }

    /// Open files with changes that are not on the server.
    pub fn unsaved(&self) -> Vec<String> {
        let here = self.editors.iter().filter(|e| e.is_modified()).map(|e| &e.session.path);
        // Saved in an external editor this moment, and not taken yet.
        let there = self.externals.iter().filter(|x| stamp_of(&x.local).is_some_and(|s| Some(s) != x.taken));
        let mut all: Vec<String> = here.chain(there.map(|x| &x.session.path)).cloned().collect();
        all.dedup();
        all
    }

    pub fn has_unsaved(&self) -> bool {
        self.editors.iter().any(|e| e.is_modified())
    }

    fn notify(&mut self, msg: impl Into<String>, error: bool) {
        self.toast = Some((msg.into(), error, Instant::now()));
    }

    /// Nothing is open in it.
    pub fn is_blank(&self) -> bool {
        self.terms.is_empty() && self.editors.is_empty() && self.logs.is_empty()
    }

    /// Use the connection as it is set up now (it was edited) from the next
    /// connect on.
    pub fn set_chain(&mut self, chain: Vec<Profile>) {
        let Some(profile) = chain.last().cloned() else { return };
        if profile.forwards != self.profile.forwards {
            self.forwards = Forwards::new(&profile.forwards);
        }
        self.browser.bookmarks = profile.bookmarks.clone();
        let was = std::mem::replace(&mut self.profile, profile);
        let old = std::mem::replace(&mut self.chain, chain);
        if destination(&old) != destination(&self.chain) {
            self.leave_server(&was);
        }
    }

    /// The connection goes to another server than before: nothing that was
    /// for the old one (its root password, transfers, checked plans) may
    /// reach the new one. Open files stay, and say where they are from.
    fn leave_server(&mut self, was: &Profile) {
        self.forget_sudo();
        self.browser.transfers.abandon();
        self.reviews.clear();
        self.upload_backups.clear();
        self.backups_view = None;
        self.sync = SyncWindow::default();
        self.patch = Default::default();
        self.find = Default::default();
        self.multiplexer = None;
        self.multiplexer_asked = false;
        self.lasting_list = None;
        for x in &mut self.externals {
            x.moved = true;
        }
        let (was, now) = (crate::identity::Who::of(was).address, crate::identity::Who::of(&self.profile).address);
        for ed in &mut self.editors {
            // Which version the old server was left with is not to be
            // settled, or put right, on this one.
            ed.trouble = None;
            ed.saved = None;
            ed.moved = true;
            if !matches!(ed.state, EditorState::Busy(_)) {
                ed.state = EditorState::Ready;
            }
            ed.message = Some((
                format!(
                    "Opened from {was}, and this connection now goes to {now}. Saving writes to {now}, after a review."
                ),
                true,
            ));
        }
    }

    /// Ask for the sudo password again when it is next needed.
    fn forget_sudo(&mut self) {
        self.sudo = None;
        let editors = self.editors.iter_mut().map(|e| &mut e.access);
        for a in editors.chain(self.externals.iter_mut().map(|x| &mut x.access)) {
            if let Access::Sudo { password } = a {
                *password = None;
            }
        }
    }

    pub fn connect(&mut self, shared: &Shared) {
        self.stop_connecting();
        self.after_drop = !self.disconnected_by_user && !self.terms.is_empty();
        self.disconnected_by_user = false;
        self.state = ConnState::Connecting("Connecting…".into());
        let chain = self.chain.clone();
        let shared2 = shared.clone();
        let id = self.id;
        let ask_changed_key = std::mem::take(&mut self.ask_changed_key);
        let start_dir = self.profile.start_dir.clone();
        let current_dir = self.browser.path.clone();
        let task = shared.rt.spawn(async move {
            let prompter = Arc::new(UiPrompter::new(shared2.events.clone(), id));
            let mut ctx = ConnectContext::new(shared2.known_hosts.clone(), shared2.secrets.clone(), prompter);
            ctx.wireguard = shared2.wireguard.clone();
            ctx.stored_keys = shared2.stored_keys.clone();
            ctx.ask_changed_key = ask_changed_key;
            let msg = match ssh::connect(chain, &ctx).await {
                Ok(conn) => {
                    let conn = Arc::new(conn);
                    let fs = async {
                        let fs = conn.open_fs().await?;
                        // After a reconnect, stay where the user was.
                        let dir = if !current_dir.is_empty() {
                            current_dir
                        } else if start_dir.trim().is_empty() {
                            fs.home().await?
                        } else {
                            fs.canonicalize(start_dir.trim()).await?
                        };
                        anyhow::Ok((fs, dir))
                    }
                    .await
                    .map_err(|e| format!("{e:#}"));
                    SessionMsg::Connected { conn, fs }
                }
                Err(e) => {
                    let forgettable_key = matches!(
                        e.downcast_ref::<HostKeyError>(),
                        Some(HostKeyError::Changed { file, .. }) if file == shared2.known_hosts.app_file()
                    );
                    if let Some(l) = e.downcast_ref::<malasdoh_core::teleport::LoginNeeded>() {
                        shared2.events.session(id, SessionMsg::TeleportLogin(l.cluster));
                    }
                    SessionMsg::Failed { error: format!("{e:#}"), forgettable_key }
                }
            };
            shared2.events.session(id, msg);
        });
        self.connecting = Some(task.abort_handle());
    }

    /// Give up on connecting, if it is; its questions go too.
    fn stop_connecting(&mut self) {
        if let Some(t) = self.connecting.take() {
            t.abort();
        }
        if matches!(self.state, ConnState::Connecting(_)) {
            self.questions.clear();
        }
    }

    pub fn disconnect(&mut self, shared: &Shared) {
        self.stop_connecting();
        if let Some(conn) = self.conn.take() {
            shared.rt.spawn(async move { conn.disconnect().await });
        }
        self.fs = None;
        self.fs_user = None;
        self.browser.root = false;
        self.forget_sudo();
        for t in &mut self.terms {
            t.tx = None;
            t.term.exited.get_or_insert_with(|| "Disconnected. Enter connects again.".into());
        }
        self.forwards.on_disconnected();
        self.state = ConnState::Disconnected;
        self.disconnected_by_user = true;
    }

    /// What to reopen next time.
    pub fn snapshot(&self) -> crate::restore::Tab {
        crate::restore::Tab {
            profile: self.profile.id,
            dir: self.browser.path.clone(),
            files: self
                .editors
                .iter()
                .map(|e| crate::restore::OpenFile { path: e.session.path.clone(), sudo: e.access.is_sudo() })
                .collect(),
            terminals: self.terms.len().max(1),
            lasting: self.terms.iter().filter_map(|t| t.lasting.clone()).collect(),
            local_dir: self.local.as_ref().map(|l| l.path.clone()),
        }
    }

    pub fn handle(&mut self, msg: SessionMsg, shared: &Shared, settings: &Settings) {
        match msg {
            SessionMsg::LogData { id, data, room: _room } => {
                if let Some(l) = self.logs.iter_mut().find(|l| l.id == id) {
                    l.push(&data);
                }
            }
            SessionMsg::LogEnded { id, why } => {
                if let Some(l) = self.logs.iter_mut().find(|l| l.id == id) {
                    l.end(why);
                }
            }
            SessionMsg::FindDone { result } => self.find.done(result),
            SessionMsg::PatchChecked(result) => {
                self.patch.busy = false;
                self.patch.checked = Some(result);
            }
            SessionMsg::PatchApplied(results) => {
                self.patch.busy = false;
                let n = results.iter().filter(|(_, r)| r.is_ok()).count();
                self.notify(format!("Patch applied to {n} of {}", count(results.len(), "file")), n < results.len());
                self.patch.applied = results;
                self.refresh(shared);
            }
            SessionMsg::RootFs(result) => {
                self.browser.root_pending = false;
                match result {
                    Ok(fs) => {
                        self.fs_user = self.fs.replace(fs);
                        self.browser.root = true;
                        self.notify("Browsing as root. Changes here are made as root.", false);
                        self.refresh(shared);
                    }
                    Err(e) => self.notify(format!("Could not browse as root: {e}"), true),
                }
            }
            SessionMsg::Forward(m) => self.forwards.handle(m),
            SessionMsg::Sync(m) => {
                if let SyncMsg::Done(Ok(report), local, remote) = &m {
                    self.journal_synced(report, local, remote, shared);
                }
                self.sync.handle(m);
                self.refresh(shared);
            }
            SessionMsg::Connected { conn, fs } => {
                // It came up just as it was cancelled.
                if !matches!(self.state, ConnState::Connecting(_)) {
                    shared.rt.spawn(async move { conn.disconnect().await });
                    return;
                }
                self.connecting = None;
                self.just_connected = true;
                // A new connection starts as your own user.
                self.fs_user = None;
                self.browser.root = false;
                self.forwards.on_connected(&conn, shared, self.id);
                self.conn = Some(conn);
                self.state = ConnState::Connected;
                match fs {
                    Ok((fs, dir)) => {
                        self.browser.note = fs
                            .is_shell()
                            .then(|| "No SFTP on this server: files go through shell commands.".to_string());
                        self.fs = Some(fs);
                        // Transfers the lost connection interrupted carry on.
                        for id in self.browser.transfers.interrupted() {
                            self.run_job(id, shared);
                        }
                        let dir = match &self.restore {
                            Some(r) if !r.dir.is_empty() => r.dir.clone(),
                            _ => dir,
                        };
                        self.navigate(dir, shared);
                    }
                    Err(e) => self.browser.error = Some(format!("SFTP is not available: {e}")),
                }
                // Lasting terminals go back into their session on the server;
                // in the others a new shell starts below what is there. Those
                // that had ended by themselves are gone.
                let ended: Vec<u64> = self.terms.iter().filter(|t| t.tx.is_none() && t.ended).map(|t| t.id).collect();
                self.terms.retain(|t| !ended.contains(&t.id));
                let back: Vec<(u64, Option<String>)> =
                    self.terms.iter().filter(|t| t.tx.is_none()).map(|t| (t.id, t.lasting.clone())).collect();
                let anew = back.iter().any(|(_, lasting)| lasting.is_none());
                let clock = time::OffsetDateTime::now_utc()
                    .format(&time::macros::format_description!("[hour]:[minute] UTC"))
                    .unwrap_or_default();
                for (id, lasting) in back {
                    let tx = self.start_shell(id, lasting.as_deref(), lasting.is_none(), None, shared);
                    if let Some(t) = self.terms.iter_mut().find(|t| t.id == id) {
                        // The new shell starts at 80x24; the tab keeps its
                        // size, so tell it (tmux then redraws to fit).
                        let (rows, cols) = t.term.size();
                        if let Some(tx) = &tx {
                            let _ = tx.send(ShellCmd::Resize(cols, rows));
                        }
                        t.tx = tx;
                        match lasting {
                            Some(_) => t.term.exited = None,
                            None => t.term.go_on(&format!("connected again at {clock}, in a new shell")),
                        }
                    }
                }
                // Ordinary terminals just ended with a dropped connection:
                // offer lasting ones, once per connection.
                if std::mem::take(&mut self.after_drop)
                    && anew
                    && !self.profile.lasting_terminals
                    && !self.profile.lasting_offered
                    && self.multiplexer != Some(Multiplexer::Missing)
                {
                    self.offer_lasting = true;
                }
                // Reopening lasting terminals counts as having one.
                let lasting_to_restore = self.restore.as_ref().is_some_and(|r| !r.lasting.is_empty());
                if self.terms.is_empty() && !lasting_to_restore {
                    // Reconnecting while editing: the file stays in front.
                    let editing = self.active.filter(|p| !matches!(p, Pane::Term(_)));
                    self.open_terminal(shared, settings);
                    if editing.is_some() {
                        self.active = editing;
                        for t in &mut self.terms {
                            t.term.take_focus = false;
                        }
                    }
                }
                if self.active.is_none() || matches!(self.active, Some(Pane::Term(id)) if ended.contains(&id)) {
                    self.active = self.terms.first().map(|t| Pane::Term(t.id));
                }
                // Saves the lost connection cut short: see what the server has.
                let cut: Vec<u64> = self
                    .editors
                    .iter()
                    .filter(|e| e.trouble.as_ref().is_some_and(|t| matches!(t.kind, TroubleKind::Unconfirmed(_))))
                    .map(|e| e.id)
                    .collect();
                for id in cut {
                    self.look_again(id, shared);
                }
                // Unsaved edits left from a crash or a quit, not already open.
                let open: Vec<(String, bool)> =
                    self.editors.iter().map(|e| (e.session.path.clone(), e.access.is_sudo())).collect();
                self.found_drafts = shared
                    .drafts
                    .for_profile(self.profile.id)
                    .into_iter()
                    .filter(|d| !open.contains(&(d.session.path.clone(), d.sudo)))
                    .collect();
                if let Some(r) = self.restore.take() {
                    for name in r.lasting.iter().filter(|n| is_lasting_name(n)).take(8) {
                        if !self.terms.iter().any(|t| t.lasting.as_deref() == Some(name.as_str())) {
                            self.open_lasting_terminal(Some(name.clone()), shared, settings);
                        }
                    }
                    while self.terms.len() + self.terminals_coming() < r.terminals.min(8) {
                        self.open_terminal(shared, settings);
                    }
                    if let Some(d) = r.local_dir {
                        self.local = Some(LocalBrowser::new(Some(d)));
                    }
                    for f in r.files {
                        self.open_file(f.path, f.sudo, shared, settings);
                    }
                    self.active = self.terms.first().map(|t| Pane::Term(t.id));
                }
            }
            SessionMsg::Failed { error, forgettable_key } => {
                if !matches!(self.state, ConnState::Connecting(_)) {
                    return;
                }
                self.state = ConnState::Failed { error, forgettable_key };
            }
            SessionMsg::ShellOutput { term, data, room: _room } => {
                let mut follow = None;
                if let Some(t) = self.terms.iter_mut().find(|t| t.id == term) {
                    let before = t.term.cwd.clone();
                    let reply = t.term.feed(&data);
                    // The first report is where the shell started; follow
                    // changes after that, so a start folder is kept.
                    if self.profile.follow_terminal && t.term.cwd_reports > 1 && t.term.cwd != before {
                        follow = t.term.cwd.clone();
                    }
                    if !reply.is_empty()
                        && let Some(tx) = &t.tx
                    {
                        let _ = tx.send(ShellCmd::Input(reply));
                    }
                }
                if let Some(dir) = follow
                    && dir != self.browser.path
                {
                    self.navigate(dir, shared);
                }
            }
            SessionMsg::LastingList(list) => self.lasting_list = Some(list),
            SessionMsg::Notice(msg, error) => self.notify(msg, error),
            SessionMsg::Multiplexer(found) => {
                self.multiplexer = Some(found);
                let queued = std::mem::take(&mut self.queued_lasting);
                if found == Multiplexer::Missing && queued.iter().any(Option::is_none) {
                    self.notify(
                        "This server has neither tmux nor screen, so its terminals are ordinary ones: they end if \
                         the connection drops. Install tmux there (e.g. sudo apt install tmux) to keep them running.",
                        false,
                    );
                }
                for attach in queued {
                    self.open_lasting_terminal(attach, shared, settings);
                }
            }
            // The app takes these before they get here.
            SessionMsg::TeleportLogin(_) => {}
            SessionMsg::ShellExited { term, status } => {
                if let Some(t) = self.terms.iter_mut().find(|t| t.id == term) {
                    t.tx = None;
                    // Ended or detached on purpose (not a dropped connection):
                    // nothing to go back to.
                    if status.is_some() {
                        t.lasting = None;
                        t.ended = true;
                    }
                    t.term.exited = Some(match (status, &t.lasting) {
                        (Some(0), _) => "The shell has ended. Enter starts another.".into(),
                        (Some(s), _) => format!("The shell has ended (status {s}). Enter starts another."),
                        (None, _) => lost(t.lasting.is_some()).into(),
                    });
                }
                if self.conn.as_ref().is_some_and(|c| c.is_closed()) {
                    self.state = ConnState::Disconnected;
                }
            }
            SessionMsg::ShellFailed { term, error } => {
                if let Some(t) = self.terms.iter_mut().find(|t| t.id == term) {
                    t.tx = None;
                    t.term.exited = Some(format!("Could not open a shell: {error}"));
                }
            }
            SessionMsg::Listing { seq, path, result } => {
                if seq == self.listing {
                    self.moving = false;
                    // Without a connection, the line above says why.
                    if result.is_ok() || self.state == ConnState::Connected {
                        self.browser.set_listing(path, result);
                    } else {
                        self.browser.loading = false;
                    }
                }
            }
            SessionMsg::NotAFolder { seq, path } => {
                if seq == self.listing {
                    self.reveal(&path, shared);
                    let sudo = self.browser.root;
                    self.open_file(path, sudo, shared, settings);
                }
            }
            SessionMsg::OpDone { result } => {
                match result {
                    Ok(msg) => self.notify(msg, false),
                    Err(e) => self.notify(e, true),
                }
                self.refresh(shared);
            }
            SessionMsg::Opened { path, sudo, result, reload, restore } => match result {
                // A backup goes into the file's own tab, if it is open.
                Ok((session, access)) if restore.is_some() => {
                    let open = self
                        .editors
                        .iter()
                        .find(|e| e.session.path == session.path && e.access.is_sudo() == access.is_sudo())
                        .map(|e| e.id);
                    let id = open.unwrap_or_else(|| {
                        let id = self.next();
                        let check = find_rule(&settings.validation_rules, &session.path).cloned();
                        self.editors.push(Editor::new(id, session.clone(), access.clone(), check));
                        id
                    });
                    self.active = Some(Pane::Editor(id));
                    let Some(ed) = self.editors.iter_mut().find(|e| e.id == id) else { return };
                    // Against the version just read, not the one it was opened with.
                    ed.replace(session, restore.unwrap_or_default());
                    ed.access = access;
                    // Review is forced here: restoring is exactly when you want to see what changes.
                    if ed.is_modified() {
                        ed.message = Some(("The backup is in the editor. Save it to restore the file.".into(), false));
                        ed.request_save(true);
                    } else {
                        ed.message = Some(("The backup is the same as the file on the server.".into(), false));
                    }
                }
                Ok((session, access)) => {
                    if let Some(editor) = reload.and_then(|id| self.editors.iter_mut().find(|e| e.id == id)) {
                        let text = session.base_text.clone();
                        editor.replace(session, text);
                        editor.moved = false;
                        editor.access = access;
                        editor.state = EditorState::Ready;
                        editor.saved = None;
                        editor.trouble = None;
                        editor.message = Some(("Loaded again from the server.".into(), false));
                    } else if self.opening.remove(&(path.clone(), sudo)) {
                        let id = self.next();
                        let check = find_rule(&settings.validation_rules, &session.path).cloned();
                        self.editors.push(Editor::new(id, session, access, check));
                        self.active = Some(Pane::Editor(id));
                        self.focus_if_idle = true;
                    }
                }
                Err(e) => {
                    if let Some(editor) = reload.and_then(|id| self.editors.iter_mut().find(|e| e.id == id)) {
                        editor.state = EditorState::Ready;
                        editor.message = Some((format!("Not loaded again: {e:#}"), true));
                        return;
                    }
                    self.opening.remove(&(path.clone(), sudo));
                    let odd =
                        e.downcast_ref::<NotText>().is_some_and(|n| matches!(n, NotText::NotUtf8(_) | NotText::Not(_)));
                    let denied = format!("{e:#}").to_lowercase().contains("permission denied");
                    if restore.is_none() && (odd || (denied && !sudo && self.profile.user != "root")) {
                        let why = if odd { OpenWhy::Encoding(format!("{e:#}")) } else { OpenWhy::Denied };
                        self.not_opened = Some(NotOpened { path, sudo, why });
                    } else {
                        self.notify(format!("Could not open {path}: {e:#}"), true);
                    }
                }
            },
            SessionMsg::Saved { editor, result } => {
                let server = self.profile.display_name();
                if let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) {
                    ed.saving = false;
                }
                let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) else {
                    // Closed meanwhile: what went wrong must still be said.
                    if let Err(SaveFailure::Trouble(t)) = &result {
                        self.notify(format!("{server}: {}. See Tools > Change history.", t.title()), true);
                    }
                    return;
                };
                match result {
                    Ok((session, report)) => {
                        ed.session = session;
                        ed.state = EditorState::Ready;
                        if ed.draft_saved.take().is_some() {
                            shared.drafts.remove(self.profile.id, &ed.session.path, ed.access.is_sudo());
                        }
                        ed.trouble = None;
                        ed.moved = false;
                        ed.message = None;
                        let told = report.check.as_ref().is_some_and(|c| c.reload.is_some());
                        let root = self.profile.user == "root";
                        let saved = Saved::new(report, &server).applying(&ed.session.path, told, root);
                        // Stays open if there is something to read about it.
                        let close =
                            self.close_after_save == Some(editor) && !ed.is_modified() && saved.warning.is_none();
                        let msg = format!("{}: {}.", sftp::file_name(&ed.session.path), saved.steps.join(", "));
                        ed.saved = Some(saved);
                        ed.merging = false;
                        let refresh = sftp::parent(&ed.session.path) == self.browser.path;
                        // Keep a watched external file in step with what was saved.
                        if let Some(x) = self.externals.iter_mut().find(|x| Some(&x.local) == ed.external.as_ref()) {
                            x.session = ed.session.clone();
                        }
                        if refresh {
                            self.refresh(shared);
                        }
                        if close {
                            self.close_after_save = None;
                            self.close_editor(editor);
                            self.focus_active();
                            self.notify(msg, false);
                        }
                    }
                    Err(SaveFailure::Conflict(current)) => {
                        let theirs = ed
                            .session
                            .decode(&current)
                            .map(|(t, _)| t)
                            .unwrap_or_else(|_| String::from_utf8_lossy(&current).into_owned());
                        let diff = malasdoh_core::diff::diff(&theirs, &ed.text, 3);
                        let merged = malasdoh_core::diff::merge3(&ed.session.base_text, &ed.text, &theirs);
                        ed.state = {
                            let own = ed
                                .trouble
                                .as_ref()
                                .is_some_and(|t| ed.session.encode(&t.text).is_ok_and(|b| b == current));
                            EditorState::Conflict { diff, theirs: current, merged, own }
                        };
                    }
                    Err(SaveFailure::Check { rule, output, rolled_back, session }) => {
                        ed.session = *session;
                        ed.state = EditorState::CheckFailed { rule, output, rolled_back };
                    }
                    Err(SaveFailure::PermissionDenied(e)) if !ed.access.is_sudo() => {
                        ed.state = EditorState::NeedsSudo(e)
                    }
                    Err(SaveFailure::Deleted) => ed.state = EditorState::Deleted,
                    Err(SaveFailure::Trouble(t)) => {
                        ed.state = EditorState::Ready;
                        ed.saved = None;
                        ed.message = None;
                        ed.trouble = Some(t);
                        ed.trouble_seen = false;
                        self.active = Some(Pane::Editor(editor));
                    }
                    Err(SaveFailure::PermissionDenied(e)) | Err(SaveFailure::Other(e)) => {
                        ed.state = EditorState::Ready;
                        ed.message = Some((
                            format!("Not saved; the file on {server} was not changed. Your edits are here. ({e})"),
                            true,
                        ));
                    }
                }
            }
            SessionMsg::Settled { editor, result } => {
                let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) else { return };
                ed.state = EditorState::Ready;
                match result {
                    Ok((session, found)) => {
                        ed.session = session;
                        ed.settle(found);
                    }
                    Err(e) => ed.message = Some((format!("Could not look at the file on the server: {e}"), true)),
                }
            }
            SessionMsg::PutBack { editor, result } => {
                let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) else { return };
                ed.state = EditorState::Ready;
                match result {
                    Ok((session, kept)) => {
                        ed.session = session;
                        ed.trouble = None;
                        let mut msg = "The original is back on the server, and was read back to verify. Your edits \
                                       are still here, not saved."
                            .to_string();
                        if let Some(k) = kept {
                            msg.push_str(&format!(" What it replaced: {}", k.display()));
                        }
                        ed.message = Some((msg, false));
                        self.refresh(shared);
                    }
                    Err(e) => {
                        ed.message = Some((format!("The original could not be put back: {e}"), true));
                        ed.trouble_seen = false;
                    }
                }
            }
            SessionMsg::TransferDone { id, result } => {
                self.browser.transfers.finish_external(id, result);
                if let Some(l) = &mut self.local {
                    l.refresh();
                }
                self.refresh(shared);
            }
            SessionMsg::JobPlanned { id, job, replaced, place } => match job {
                // Everything it would replace is identical: nothing to ask.
                Ok(mut job) if !replaced.is_empty() && replaced.iter().all(|r| r.same == Some(true)) => {
                    let same = crate::queue::SAME.trim_matches(['(', ')']);
                    let drop: Vec<(usize, String)> = replaced.iter().map(|r| (r.index, same.to_string())).collect();
                    malasdoh_core::replace::leave_out(&mut job, &drop);
                    self.browser.transfers.planned(id, Ok(job));
                    self.run_job(id, shared);
                }
                Ok(job) if !replaced.is_empty() => {
                    let backup = job.way == transfer::Way::Up && shared.transfer.read().unwrap().backup;
                    self.browser.transfers.reviewing(id);
                    self.reviews.push(crate::replace_ui::Review::new(id, job, place, replaced, backup));
                }
                job => {
                    let ok = job.is_ok();
                    self.browser.transfers.planned(id, job);
                    if ok {
                        self.run_job(id, shared);
                    }
                }
            },
            SessionMsg::JobReady { id, job, saved, too_big, failed } => {
                let n = saved.len();
                if !saved.is_empty() {
                    self.upload_backups.insert(id, saved);
                }
                self.browser.transfers.planned(id, Ok(job));
                if failed > 0 {
                    self.notify(
                        format!(
                            "{failed} not replaced: the copy on the server could not be backed \
                             up first (Details in the transfer list)."
                        ),
                        true,
                    );
                } else if too_big > 0 {
                    self.notify(
                        format!(
                            "Backed up {n} before replacing them; {too_big} over {} replaced without a backup.",
                            sftp::human_size(malasdoh_core::replace::BACKUP_MAX)
                        ),
                        false,
                    );
                }
                self.run_job(id, shared);
            }
            SessionMsg::JobRan { id, job, ended } => {
                self.journal_uploads(id, &job, &ended, shared);
                let lost = self.state != ConnState::Connected || self.conn.as_ref().is_none_or(|c| c.is_closed());
                self.browser.transfers.ran(id, job, ended, lost);
                if let Some(l) = &mut self.local {
                    l.refresh();
                }
                self.refresh(shared);
            }
            SessionMsg::ExternalReady { session, local, access } => {
                let taken = stamp_of(&local);
                if let Err(e) = launch_editor(&settings.external_editor, &local) {
                    self.notify(format!("Could not start the external editor: {e}"), true);
                } else {
                    self.notify(
                        format!("Editing {} externally; saves there are uploaded after review.", session.path),
                        false,
                    );
                }
                self.externals.retain(|x| x.session.path != session.path);
                self.externals.push(ExternalEdit { local, session, access, taken, seen: taken, moved: false });
            }
            SessionMsg::SudoReady { password, warning, then } => match password {
                Ok(password) => {
                    if let Some(w) = warning {
                        self.notify(w, true);
                    }
                    self.sudo = Some(Access::Sudo { password });
                    match then {
                        AfterSudo::Open(path, enc) => self.open_file_as(path, true, enc, shared, settings),
                        AfterSudo::Run { cmd, what, done } => self.run_op(cmd, what, done, true, shared),
                        AfterSudo::Follow(path) => self.follow(path, true, shared),
                        AfterSudo::Find(cmd) => self.run_find(cmd, true, shared),
                        AfterSudo::Restore(d) => self.restore_draft(*d, shared, settings),
                        AfterSudo::RootBrowse => self.toggle_root(shared),
                        AfterSudo::PatchCheck { text, base, strip } => {
                            self.patch_check(text, base, strip, true, shared)
                        }
                        AfterSudo::PatchApply => self.patch_apply(shared, settings),
                        AfterSudo::Save { editor, over, check } => {
                            if let (Some(a), Some(ed)) =
                                (self.sudo.clone(), self.editors.iter_mut().find(|e| e.id == editor))
                            {
                                // The draft goes along: as the user's own it
                                // would be offered after the save.
                                let had = ed.draft_saved.take().filter(|_| !ed.access.is_sudo()).is_some();
                                ed.access = a;
                                let path = ed.session.path.clone();
                                self.autosave_drafts(shared);
                                if had {
                                    shared.drafts.remove(self.profile.id, &path, false);
                                }
                            }
                            self.save_editor(editor, over, check, shared, settings);
                        }
                        AfterSudo::Reload(id, enc) => self.reload_editor(id, Some(enc), shared),
                        AfterSudo::LookAgain(id) => self.look_again(id, shared),
                        AfterSudo::PutBack(id) => self.put_back(id, shared),
                        AfterSudo::RestoreBackup { path, backup } => self.restore_backup(path, backup, shared),
                    }
                }
                Err(e) => {
                    if let Some(id) = then.editor()
                        && let Some(ed) = self.editors.iter_mut().find(|e| e.id == id)
                    {
                        ed.state = EditorState::Ready;
                        ed.message = Some((format!("sudo: {e}"), true));
                    } else {
                        if matches!(then, AfterSudo::RootBrowse) {
                            self.browser.root_pending = false;
                        }
                        if matches!(then, AfterSudo::PatchCheck { .. } | AfterSudo::PatchApply) {
                            self.patch.busy = false;
                        }
                        if matches!(then, AfterSudo::Find(_)) {
                            self.find.done(Err(format!("sudo: {e}")));
                        }
                        self.notify(format!("sudo: {e}"), true);
                    }
                }
            },
        }
    }

    fn io(&self, access: Access) -> Option<RemoteIo> {
        Some(RemoteIo { fs: self.fs.clone()?, conn: self.conn.clone()?, access })
    }

    /// For reading files: plain access, and sudo if it was set up already.
    pub fn readers(&self) -> Option<(RemoteIo, Option<RemoteIo>)> {
        Some((self.io(Access::Sftp)?, self.sudo.clone().and_then(|a| self.io(a))))
    }

    /// Run a quick filesystem operation and report the result as a toast.
    /// The access to use: plain, or sudo once it is set up. When sudo is
    /// asked for but not ready, it is set up first and `then` runs after.
    fn access_for(&mut self, sudo: bool, then: AfterSudo, shared: &Shared) -> Option<Access> {
        if !sudo {
            return Some(Access::Sftp);
        }
        match &self.sudo {
            Some(a) => Some(a.clone()),
            None => {
                self.ensure_sudo(then, shared);
                None
            }
        }
    }

    /// Check sudo works, with a saved password or by asking if it needs one.
    fn ensure_sudo(&mut self, then: AfterSudo, shared: &Shared) {
        let Some(conn) = self.conn.clone() else {
            // Answered all the same: something may be waiting for it.
            let password = Err("not connected".to_string());
            return shared.events.session(self.id, SessionMsg::SudoReady { password, warning: None, then });
        };
        let (events, id, profile, secrets) =
            (shared.events.clone(), self.id, self.profile.clone(), shared.secrets.clone());
        shared.rt.spawn(async move {
            let (password, warning) = match crate::sudo::obtain(&conn, &profile, &secrets, &events, id).await {
                Ok(o) => (Ok(o.password), o.warning),
                Err(e) => (Err(e), None),
            };
            events.session(id, SessionMsg::SudoReady { password, warning, then });
        });
    }

    pub fn connection(&self) -> Option<Arc<Connection>> {
        self.conn.clone()
    }

    pub fn fs(&self) -> Option<RemoteFs> {
        self.fs.clone()
    }

    /// Notice a connection that dropped (network, server reboot).
    pub fn check_alive(&mut self) {
        if self.state == ConnState::Connected && self.conn.as_ref().is_some_and(|c| c.is_closed()) {
            self.state = ConnState::Disconnected;
            for t in &mut self.terms {
                t.tx = None;
                t.term.exited.get_or_insert_with(|| lost(t.lasting.is_some()).into());
            }
            self.forwards.on_disconnected();
        }
    }

    /// The forwards window. Returns the list to save to the profile, if the
    /// user changed what is saved.
    pub fn forwards_ui(
        &mut self,
        ctx: &egui::Context,
        shared: &Shared,
    ) -> Option<Vec<malasdoh_core::forward::ForwardSpec>> {
        let title = self.profile.display_name();
        let conn = self.conn.clone().filter(|_| self.state == ConnState::Connected);
        self.forwards.ui(ctx, &title, conn.as_ref(), shared, self.id).then(|| self.forwards.saved_specs())
    }
}

/// Which of `tabs` to show once `closing` is gone.
fn next_shown(tabs: &[Pane], closing: Pane) -> Option<Pane> {
    let i = tabs.iter().position(|p| *p == closing)?;
    tabs.get(i + 1).or_else(|| tabs[..i].last()).copied()
}

/// Start the user's editor on a local file without waiting for it.
/// What a terminal says when its connection went.
fn lost(lasting: bool) -> &'static str {
    if lasting {
        "Connection lost. This terminal still runs on the server: Enter connects again."
    } else {
        "Connection lost. Enter connects again."
    }
}

/// A file's size and time of change.
fn stamp_of(p: &std::path::Path) -> Option<(u64, SystemTime)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?))
}

fn launch_editor(command: &str, file: &std::path::Path) -> std::io::Result<()> {
    let command = command.trim();
    if !command.is_empty() {
        let file_s = file.display().to_string();
        let mut parts: Vec<String> = command.split_whitespace().map(str::to_string).collect();
        if parts.iter().any(|p| p.contains("{file}")) {
            for p in &mut parts {
                *p = p.replace("{file}", &file_s);
            }
        } else {
            parts.push(file_s);
        }
        std::process::Command::new(&parts[0]).args(&parts[1..]).spawn()?;
        return Ok(());
    }
    #[cfg(windows)]
    {
        std::process::Command::new("notepad.exe").arg(file).spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg("-t").arg(file).spawn()?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(file).spawn()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn closing_a_tab_shows_its_neighbour() {
        use super::{Pane, next_shown};
        let tabs = [Pane::Term(1), Pane::Editor(2), Pane::Editor(3)];
        assert_eq!(next_shown(&tabs, Pane::Editor(2)), Some(Pane::Editor(3)));
        assert_eq!(next_shown(&tabs, Pane::Editor(3)), Some(Pane::Editor(2)));
        assert_eq!(next_shown(&tabs[..1], Pane::Term(1)), None);
    }

    use super::*;

    #[test]
    fn in_a_split_view_each_side_stays_where_it_is() {
        let mut s = Session::new(1, vec![Profile::default()]);
        for id in 1..=3 {
            let file = EditSession::new(&format!("/x/{id}"), b"a\n").unwrap();
            s.editors.push(Editor::new(id, file, Access::Sftp, None));
        }
        let e = Pane::Editor;
        let sides = |s: &Session| (s.active, s.split, s.current());
        (s.active, s.split) = (Some(e(1)), Some(e(2)));
        // One that is shown only gets the keyboard.
        s.show_pane(e(2));
        assert_eq!(sides(&s), (Some(e(1)), Some(e(2)), Some(e(2))));
        s.show_pane(e(1));
        assert_eq!(sides(&s), (Some(e(1)), Some(e(2)), Some(e(1))));
        // Another comes where the keyboard is.
        s.show_pane(e(3));
        assert_eq!(sides(&s), (Some(e(3)), Some(e(2)), Some(e(3))));
        s.show_pane(e(2));
        s.show_pane(e(1));
        assert_eq!(sides(&s), (Some(e(3)), Some(e(1)), Some(e(1))));
        // The next one after the first is the second, on the same side.
        s.cycle_pane(1);
        assert_eq!(sides(&s), (Some(e(3)), Some(e(2)), Some(e(2))));
        s.cycle_pane(1);
        assert_eq!(sides(&s), (Some(e(3)), Some(e(2)), Some(e(3))));
    }

    #[test]
    fn only_our_tmux_names_reach_a_command_line() {
        assert!(is_lasting_name("malasdoh-2d0feb"));
        assert!(!is_lasting_name("malasdoh-"));
        assert!(!is_lasting_name("work"));
        assert!(!is_lasting_name("malasdoh-x;rm -rf ~"));
        let cmd = lasting_command("malasdoh-2d0feb");
        assert!(cmd.contains("exec tmux new-session -A -s malasdoh-2d0feb \\; set-option -q mouse on"));
        assert!(cmd.contains("exec screen -D -RR -S malasdoh-2d0feb;"));
    }
}
