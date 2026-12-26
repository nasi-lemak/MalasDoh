//! One connection tab: its SSH connection, terminals, file browser and open
//! files. UI methods never block; every network operation runs as a task and
//! reports back as a [`SessionMsg`].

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
    },
    LogEnded {
        id: u64,
        why: String,
    },
    FindDone {
        result: Result<Vec<String>, String>,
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

    /// A new terminal: a lasting one if the connection asks for them.
    pub fn open_terminal(&mut self, shared: &Shared, settings: &Settings) {
        if self.profile.lasting_terminals {
            self.open_lasting_terminal(None, shared, settings);
        } else {
            self.open_ordinary_terminal(shared, settings);
        }
    }

    /// A terminal that ends with the connection.
    pub fn open_ordinary_terminal(&mut self, shared: &Shared, settings: &Settings) {
        self.add_terminal(None, true, shared, settings);
    }

    /// A terminal whose shell runs in tmux (or screen) on the server, so
    /// what runs in it survives a dropped connection. `attach` names one
    /// that is already there; otherwise a new one is started. Where the
    /// server has neither, a new one is an ordinary terminal (said once).
    pub fn open_lasting_terminal(&mut self, attach: Option<String>, shared: &Shared, settings: &Settings) {
        match self.multiplexer {
            None => {
                self.queued_lasting.push(attach);
                self.check_multiplexer(shared);
            }
            Some(Multiplexer::Missing) => {
                if attach.is_none() {
                    self.add_terminal(None, true, shared, settings);
                }
            }
            Some(_) => {
                let fresh = attach.is_none();
                let name =
                    attach.unwrap_or_else(|| format!("malasdoh-{}", &uuid::Uuid::new_v4().simple().to_string()[..6]));
                self.add_terminal(Some(name), fresh, shared, settings);
            }
        }
    }

    /// Terminals asked for and not open yet (waiting to know about tmux).
    pub fn terminals_coming(&self) -> usize {
        self.queued_lasting.len()
    }

    /// Ask the server whether it has tmux or screen, once.
    fn check_multiplexer(&mut self, shared: &Shared) {
        if self.multiplexer_asked {
            return;
        }
        let Some(conn) = self.conn.clone() else { return };
        self.multiplexer_asked = true;
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            // A server that runs no commands (a restricted shell, some
            // appliances) gets ordinary terminals.
            let found = match conn.exec(MULTIPLEXER_CHECK, None).await {
                Ok(o) => match String::from_utf8_lossy(&o.stdout).trim() {
                    "tmux" => Multiplexer::Tmux,
                    "screen" => Multiplexer::Screen,
                    _ => Multiplexer::Missing,
                },
                Err(_) => Multiplexer::Missing,
            };
            events.session(id, SessionMsg::Multiplexer(found));
        });
    }

    /// `fresh`: a new shell (or new lasting session), where the folder hook
    /// and the startup command are typed; not when going back into one.
    fn add_terminal(&mut self, lasting: Option<String>, fresh: bool, shared: &Shared, settings: &Settings) {
        let id = self.next();
        let dir = if fresh { self.start_dir.take() } else { None };
        let Some(tx) = self.start_shell(id, lasting.as_deref(), fresh, dir, shared) else { return };
        let mut term = Terminal::new(settings.terminal_font_size);
        term.take_focus = true;
        let number = (1..).find(|n| self.terms.iter().all(|t| t.number != *n)).unwrap_or(1);
        self.terms.push(TermPane { id, term, tx: Some(tx), lasting, ended: false, used: false, number, name: None });
        self.active = Some(Pane::Term(id));
    }

    /// Another shell in terminal `id`, below what the last one left.
    fn shell_again(&mut self, id: u64, shared: &Shared) {
        let tx = self.start_shell(id, None, true, None, shared);
        let Some(t) = self.terms.iter_mut().find(|t| t.id == id) else { return };
        let (rows, cols) = t.term.size();
        if let Some(tx) = &tx {
            let _ = tx.send(ShellCmd::Resize(cols, rows));
        }
        t.tx = tx;
        t.term.go_on("a new shell");
    }

    /// Open a shell for terminal `id`, or go back into its lasting session.
    fn start_shell(
        &self,
        id: u64,
        lasting: Option<&str>,
        fresh: bool,
        dir: Option<String>,
        shared: &Shared,
    ) -> Option<mpsc::UnboundedSender<ShellCmd>> {
        let conn = self.conn.clone()?;
        let (tx, mut rx) = mpsc::unbounded_channel();
        // Queued before the shell is open; the shell reads them as typed-ahead
        // input (in a new lasting terminal, the shell inside tmux does). The
        // folder hook goes first, so a startup command like `sudo -i` cannot
        // swallow it as a password. Going back into a lasting terminal, they
        // already ran there.
        if let Some(name) = lasting {
            let _ = tx.send(ShellCmd::Input(lasting_command(name).into_bytes()));
        }
        if fresh {
            if self.profile.follow_terminal {
                let _ = tx.send(ShellCmd::Input(FOLLOW_HOOK.as_bytes().to_vec()));
            }
            if let Some(dir) = dir {
                let _ = tx.send(ShellCmd::Input(format!(" cd {}\r", ssh::shell_quote(&dir)).into_bytes()));
            }
            let startup = self.profile.startup_command.trim();
            if !startup.is_empty() {
                let _ = tx.send(ShellCmd::Input(format!("{startup}\r").into_bytes()));
            }
        }
        let events = shared.events.clone();
        let session = self.id;
        shared.rt.spawn(async move {
            let repaint = events.clone();
            let mut shell = match conn.open_shell(80, 24, Arc::new(move || repaint.repaint())).await {
                Ok(s) => s,
                Err(e) => {
                    events.session(session, SessionMsg::ShellFailed { term: id, error: format!("{e:#}") });
                    return;
                }
            };
            // What was read and waits for room, and since when.
            let room = Arc::new(tokio::sync::Semaphore::new(OUTPUT_WAITING));
            let mut waiting: Option<(Vec<u8>, tokio::time::Instant)> = None;
            // Nothing is drawn (a phone app in the background): do not hold
            // up the connection for that.
            let mut unwatched = false;
            loop {
                let size = waiting.as_ref().map_or(0, |(d, _)| d.len().min(OUTPUT_WAITING)) as u32;
                let until = waiting.as_ref().map(|(_, since)| {
                    if unwatched { *since } else { *since + std::time::Duration::from_secs(2) }
                });
                let output = |data, room| events.session(session, SessionMsg::ShellOutput { term: id, data, room });
                tokio::select! {
                    biased;
                    cmd = rx.recv() => match cmd {
                        Some(ShellCmd::Input(b)) => { let _ = shell.send(&b).await; }
                        Some(ShellCmd::Resize(c, r)) => { let _ = shell.resize(c as u32, r as u32).await; }
                        None => { let _ = shell.writer().close().await; return; }
                    },
                    permit = room.clone().acquire_many_owned(size), if waiting.is_some() => {
                        unwatched = false;
                        if let Some((data, _)) = waiting.take() {
                            output(data, permit.ok());
                        }
                    }
                    _ = tokio::time::sleep_until(until.unwrap_or_else(tokio::time::Instant::now)), if until.is_some() => {
                        unwatched = true;
                        if let Some((data, _)) = waiting.take() {
                            output(data, None);
                        }
                    }
                    ev = shell.events.recv(), if waiting.is_none() => match ev {
                        Some(ShellEvent::Output(data)) => waiting = Some((data, tokio::time::Instant::now())),
                        Some(ShellEvent::Exited(status)) => {
                            events.session(session, SessionMsg::ShellExited { term: id, status });
                            return;
                        }
                        None => {
                            events.session(session, SessionMsg::ShellExited { term: id, status: None });
                            return;
                        }
                    },
                }
            }
        });
        Some(tx)
    }

    /// End lasting terminal `name` on the server (tmux kill-session), and
    /// close its tab if one is open.
    pub fn end_lasting(&mut self, name: &str, shared: &Shared) {
        if !is_lasting_name(name) {
            return;
        }
        let Some(conn) = self.conn.clone() else { return };
        self.terms.retain(|t| t.lasting.as_deref() != Some(name));
        if matches!(self.active, Some(Pane::Term(id)) if !self.terms.iter().any(|t| t.id == id)) {
            self.active = self.terms.first().map(|t| Pane::Term(t.id));
        }
        if let Some(list) = &mut self.lasting_list {
            list.retain(|(n, _)| n != name);
        }
        let (events, id) = (shared.events.clone(), self.id);
        // `=`: exactly this session, not one whose name starts the same.
        let cmd = format!("tmux kill-session -t ={name} 2>&1 || screen -S {name} -X quit 2>&1");
        let name = name.to_string();
        shared.rt.spawn(async move {
            let failed = match conn.exec(&cmd, None).await {
                Ok(o) if o.status == Some(0) => None,
                Ok(o) => Some(String::from_utf8_lossy(&o.stdout).trim().to_string()),
                Err(e) => Some(format!("{e:#}")),
            };
            if let Some(why) = failed {
                events.session(id, SessionMsg::Notice(format!("Could not end {name}: {why}"), true));
            }
        });
    }

    /// Ask the server which lasting terminals (tmux sessions) it has.
    pub fn list_lasting(&mut self, shared: &Shared) {
        let Some(conn) = self.conn.clone() else { return };
        self.lasting_list = None;
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let out = conn.exec("tmux ls -F '#{session_name} #{session_attached}' 2>/dev/null", None).await;
            let list = out
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .filter_map(|l| {
                            let (name, attached) = l.split_once(' ')?;
                            is_lasting_name(name).then(|| (name.to_string(), attached.trim() != "0"))
                        })
                        .collect()
                })
                .unwrap_or_default();
            events.session(id, SessionMsg::LastingList(list));
        });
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

    /// Typing from another server's terminal ("type into several"): goes to
    /// this session's current terminal, without switching panes.
    pub fn echo_input(&self, bytes: &[u8]) {
        let target = match self.active {
            Some(Pane::Term(id)) => Some(id),
            _ => self.terms.iter().find(|t| t.is_live()).map(|t| t.id),
        };
        if let Some(tx) = self.terms.iter().find(|t| Some(t.id) == target).and_then(|t| t.tx.as_ref()) {
            let _ = tx.send(ShellCmd::Input(bytes.to_vec()));
        }
    }

    pub fn send_to_terminal(&mut self, bytes: Vec<u8>) {
        let target = match self.active {
            Some(Pane::Term(id)) => Some(id),
            _ => self.terms.first().map(|t| t.id),
        };
        if let Some(t) = self.terms.iter().find(|t| Some(t.id) == target)
            && let Some(tx) = &t.tx
        {
            let _ = tx.send(ShellCmd::Input(bytes));
            self.active = Some(Pane::Term(t.id));
        }
    }

    pub fn handle(&mut self, msg: SessionMsg, shared: &Shared, settings: &Settings) {
        match msg {
            SessionMsg::LogData { id, data } => {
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
                    self.browser.set_listing(path, result);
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
                                ed.access = a;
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

    pub fn navigate(&mut self, path: String, shared: &Shared) {
        self.moving = path != self.browser.path;
        self.list(path, shared);
    }

    fn list(&mut self, path: String, shared: &Shared) {
        let Some(fs) = self.fs.clone() else {
            self.moving = false;
            return;
        };
        self.browser.loading = true;
        self.listing += 1;
        let seq = self.listing;
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = async {
                let path = fs.canonicalize(&path).await?;
                let entries = fs.list(&path).await?;
                anyhow::Ok((path, entries))
            }
            .await;
            if result.is_err() {
                // A file's path, typed or pasted: that file is wanted.
                match fs.stat(&path).await {
                    Ok(m) if !m.is_dir() => return events.session(id, SessionMsg::NotAFolder { seq, path }),
                    Err(_) if matches!(fs.exists(&path).await, Ok(false)) => {
                        let result = Err(format!("There is no {path} on this server."));
                        return events.session(id, SessionMsg::Listing { seq, path, result });
                    }
                    _ => {}
                }
            }
            let msg = match result {
                Ok((path, entries)) => SessionMsg::Listing { seq, path, result: Ok(entries) },
                Err(e) => SessionMsg::Listing { seq, path, result: Err(format!("{e:#}")) },
            };
            events.session(id, msg);
        });
    }

    /// Show `path` in the file list, selected.
    pub fn reveal(&mut self, path: &str, shared: &Shared) {
        self.browser.reveal = Some(path.to_string());
        self.navigate(sftp::parent(path), shared);
    }

    fn refresh(&mut self, shared: &Shared) {
        // Not while going elsewhere: that would bring the old folder back.
        if !self.browser.path.is_empty() && !self.moving {
            self.list(self.browser.path.clone(), shared);
        }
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

    /// Run a shell command for a file operation, report how it went, and
    /// refresh the listing.
    /// `what` completes "Could not …" when it fails.
    fn run_op(&mut self, cmd: String, what: &'static str, done: String, sudo: bool, shared: &Shared) {
        let Some(access) = self.access_for(sudo, AfterSudo::Run { cmd: cmd.clone(), what, done: done.clone() }, shared)
        else {
            return;
        };
        let Some(io) = self.io(access) else { return self.notify("Not connected", true) };
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = match io.run(&cmd).await {
                Ok(out) if out.success() => Ok(done),
                Ok(out) => {
                    let why = out.stderr_text();
                    let why = if why.is_empty() { format!("exit status {:?}", out.status) } else { why };
                    Err(format!("Could not {what}: {why}"))
                }
                Err(e) => Err(format!("Could not {what}: {e:#}")),
            };
            events.session(id, SessionMsg::OpDone { result });
        });
    }

    fn run_find(&mut self, cmd: String, sudo: bool, shared: &Shared) {
        let Some(access) = self.access_for(sudo, AfterSudo::Find(cmd.clone()), shared) else { return };
        let Some(io) = self.io(access) else {
            return self.find.done(Err("Not connected".into()));
        };
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = match io.run(&cmd).await {
                Ok(out) => Ok(String::from_utf8_lossy(&out.stdout).lines().map(String::from).collect()),
                Err(e) => Err(format!("{e:#}")),
            };
            events.session(id, SessionMsg::FindDone { result });
        });
    }

    /// Open a pane following `path` as it grows.
    pub fn follow(&mut self, path: String, sudo: bool, shared: &Shared) {
        let Some(access) = self.access_for(sudo, AfterSudo::Follow(path.clone()), shared) else { return };
        let Some(conn) = self.conn.clone() else { return self.notify("Not connected", true) };
        let tail = commands::follow(&path, 500);
        let (cmd, stdin) = match &access {
            Access::Sftp => (tail, None),
            Access::Sudo { password } => (
                format!("sudo -S -p '' -- sh -c {}", ssh::shell_quote(&tail)),
                password.as_ref().map(|p| format!("{p}\n").into_bytes()),
            ),
        };
        let id = self.next();
        let (stop, mut stopped) = oneshot::channel::<()>();
        self.logs.push(LogView::new(id, path, access.is_sudo(), stop));
        self.active = Some(Pane::Log(id));
        let (events, session) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let mut stream = match conn.exec_stream(&cmd, stdin).await {
                Ok(s) => s,
                Err(e) => return events.session(session, SessionMsg::LogEnded { id, why: format!("{e:#}") }),
            };
            let mut stderr = Vec::new();
            loop {
                tokio::select! {
                    ev = stream.events.recv() => match ev {
                        Some(ssh::StreamEvent::Stdout(data)) => events.session(session, SessionMsg::LogData { id, data }),
                        Some(ssh::StreamEvent::Stderr(e)) => stderr.extend_from_slice(&e),
                        ev @ (Some(ssh::StreamEvent::Exited(_)) | None) => {
                            let status = match ev { Some(ssh::StreamEvent::Exited(s)) => s, _ => None };
                            let err = String::from_utf8_lossy(&stderr).trim().to_string();
                            let why = match status {
                                _ if !err.is_empty() => err,
                                Some(s) => format!("Stopped (exit status {s})"),
                                None => "Stopped".into(),
                            };
                            events.session(session, SessionMsg::LogEnded { id, why });
                            break;
                        }
                    },
                    // The pane was closed: dropping the stream stops tail.
                    _ = &mut stopped => break,
                }
            }
        });
    }

    pub fn close_log(&mut self, id: u64) {
        self.leave(Pane::Log(id));
        self.logs.retain(|l| l.id != id);
    }

    fn fs_op<F, Fut>(&self, shared: &Shared, done: String, f: F)
    where
        F: FnOnce(RemoteFs) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<()>> + Send,
    {
        let Some(fs) = self.fs.clone() else { return };
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = f(fs).await.map(|_| done).map_err(|e| format!("{e:#}"));
            events.session(id, SessionMsg::OpDone { result });
        });
    }

    fn open_file(&mut self, path: String, sudo: bool, shared: &Shared, settings: &Settings) {
        self.open_file_as(path, sudo, Encoding::Utf8, shared, settings);
    }

    fn open_file_as(&mut self, path: String, sudo: bool, enc: Encoding, shared: &Shared, settings: &Settings) {
        if let Some(ed) = self.editors.iter().find(|e| e.session.path == path && e.access.is_sudo() == sudo) {
            self.active = Some(Pane::Editor(ed.id));
            return;
        }
        // With edits left from last time, the file opens with them: a new
        // draft would take the place of the old one.
        if let Some(i) = self.found_drafts.iter().position(|d| d.session.path == path && d.sudo == sudo) {
            let d = self.found_drafts.remove(i);
            return self.restore_draft(d, shared, settings);
        }
        if sudo && self.sudo.is_none() {
            self.ensure_sudo(AfterSudo::Open(path, enc), shared);
            return;
        }
        let access = if sudo { self.sudo.clone().unwrap() } else { Access::Sftp };
        let Some(io) = self.io(access.clone()) else { return };
        if !self.opening.insert((path.clone(), sudo)) {
            return;
        }
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = io.open_as(&path, enc).await.map(|s| (s, access));
            events.session(id, SessionMsg::Opened { path, sudo, result, reload: None, restore: None });
        });
    }

    /// Open `path` with a backup's contents in the editor, ready to review and save.
    pub fn restore_backup(&mut self, path: String, backup: PathBuf, shared: &Shared) {
        if self.found_drafts.iter().any(|d| d.session.path == path) {
            let name = sftp::file_name(&path);
            let msg = format!("There are unsaved edits of {name} from last time. Restore or discard those first.");
            return self.notify(msg, true);
        }
        let bytes = match std::fs::read(&backup) {
            Ok(b) => b,
            Err(e) => return self.notify(format!("Cannot read {}: {e}", backup.display()), true),
        };
        // As root when the file is open as root, or while browsing as root.
        let open = self.editors.iter().find(|e| e.session.path == path).map(|e| e.access.clone());
        let sudo = open.map_or(self.browser.root, |a| a.is_sudo());
        let enc =
            self.editors.iter().find(|e| e.session.path == path).map_or(Encoding::Utf8, |e| e.session.format.encoding);
        let then = AfterSudo::RestoreBackup { path: path.clone(), backup: backup.clone() };
        let Some(access) = self.access_for(sudo, then, shared) else { return };
        let Some(io) = self.io(access.clone()) else { return self.notify("Not connected", true) };
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = async {
                let mut enc = enc;
                // The file itself says how the backup is to be read.
                let session = match io.open_as(&path, enc).await {
                    Err(e) if enc == Encoding::Utf8 && e.is::<NotText>() => {
                        enc = Encoding::Windows1252;
                        io.open_as(&path, enc).await?
                    }
                    r => r?,
                };
                let text = session.decode(&bytes).map_err(|e| anyhow::anyhow!("{}: {e}", backup.display()))?.0;
                anyhow::Ok((session, text))
            }
            .await;
            let (result, restore) = match result {
                Ok((s, text)) => (Ok((s, access)), text),
                Err(e) => (Err(e), String::new()),
            };
            events.session(id, SessionMsg::Opened { path, sudo, result, reload: None, restore: Some(restore) });
        });
    }

    fn reload_editor(&mut self, editor: u64, enc: Option<Encoding>, shared: &Shared) {
        let Some(ed) = self.editors.iter().find(|e| e.id == editor) else { return };
        let enc = enc.unwrap_or(ed.session.format.encoding);
        let (path, sudo) = (ed.session.path.clone(), ed.access.is_sudo());
        let Some(access) = self.access_for(sudo, AfterSudo::Reload(editor, enc), shared) else { return };
        let Some(io) = self.io(access.clone()) else { return self.editor_offline(editor) };
        self.editor_busy(editor, "Loading again…");
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = io.open_as(&path, enc).await.map(|s| (s, access));
            events.session(id, SessionMsg::Opened { path, sudo, result, reload: Some(editor), restore: None });
        });
    }

    fn editor_busy(&mut self, editor: u64, what: &str) {
        if let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) {
            ed.state = EditorState::Busy(what.into());
        }
    }

    /// Something needed the server, and it is not connected.
    fn editor_offline(&mut self, editor: u64) {
        if let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) {
            ed.state = EditorState::Ready;
            ed.message = Some(("Not connected. Reconnect, then try again. Your edits are kept here.".into(), true));
        }
    }

    /// Find out which version an unconfirmed save left on the server.
    fn look_again(&mut self, editor: u64, shared: &Shared) {
        let Some(ed) = self.editors.iter().find(|e| e.id == editor) else { return };
        let mut session = ed.session.clone();
        let text = ed.trouble.as_ref().map_or_else(|| ed.text.clone(), |t| t.text.clone());
        let sudo = ed.access.is_sudo();
        let Some(access) = self.access_for(sudo, AfterSudo::LookAgain(editor), shared) else { return };
        let Some(io) = self.io(access) else { return self.editor_offline(editor) };
        self.editor_busy(editor, "Looking at the server…");
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let found = io.settle(&mut session, &text).await;
            let result = found.map(|f| (session, f)).map_err(|e| format!("{e:#}"));
            events.session(id, SessionMsg::Settled { editor, result });
        });
    }

    /// Put the version from before a failed save back.
    fn put_back(&mut self, editor: u64, shared: &Shared) {
        let Some(ed) = self.editors.iter().find(|e| e.id == editor) else { return };
        let Some(backup) = ed.trouble.as_ref().and_then(|t| t.backup.clone()) else { return };
        let mut session = ed.session.clone();
        let sudo = ed.access.is_sudo();
        let Some(access) = self.access_for(sudo, AfterSudo::PutBack(editor), shared) else { return };
        let Some(io) = self.io(access) else { return self.editor_offline(editor) };
        self.editor_busy(editor, "Putting the original back…");
        let root = edit::host_backup_dir(&shared.paths.backups_dir(), &self.profile.host, self.profile.port);
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = async {
                let original = std::fs::read(&backup).map_err(|e| anyhow::anyhow!("{}: {e}", backup.display()))?;
                io.put_back(&mut session, &original, &root).await
            }
            .await;
            let result = result.map(|kept| (session, kept)).map_err(|e| format!("{e:#}"));
            events.session(id, SessionMsg::PutBack { editor, result });
        });
    }

    /// A journal entry naming this connection and `path`, to be filled in.
    pub(crate) fn journal_entry(profile: &Profile, path: &str, sudo: bool) -> journal::Entry {
        journal::Entry {
            time: 0,
            connection: profile.display_name(),
            user: profile.user.clone(),
            host: profile.host.clone(),
            port: profile.port,
            path: path.to_string(),
            outcome: journal::Outcome::Saved,
            sudo,
            added: 0,
            removed: 0,
            check: None,
            local_backup: None,
            remote_backup: None,
            patch: String::new(),
            truncated: false,
        }
    }

    fn save_editor(&mut self, editor: u64, over: Over, check: bool, shared: &Shared, _settings: &Settings) {
        let backup_root = edit::host_backup_dir(&shared.paths.backups_dir(), &self.profile.host, self.profile.port);
        let remote_backup = self.profile.remote_backup;
        let Some(sudo) = self.editors.iter().find(|e| e.id == editor).map(|e| e.access.is_sudo()) else { return };
        if self.conn.is_none() || self.fs.is_none() {
            return self.editor_offline(editor);
        }
        // The password is forgotten on disconnecting: asked again here.
        let Some(access) = self.access_for(sudo, AfterSudo::Save { editor, over: over.clone(), check }, shared) else {
            return self.editor_busy(editor, "Checking sudo…");
        };
        let Some(io) = self.io(access.clone()) else { return self.editor_offline(editor) };
        let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) else { return };
        ed.access = access;
        ed.state = EditorState::Busy(format!("Saving to {}…", self.profile.display_name()));
        let mut session = ed.session.clone();
        let text = ed.text.clone();
        let validation = if check && ed.check_enabled { ed.check.clone() } else { None };
        let opts = SaveOptions { local_backup_dir: Some(backup_root), remote_backup, over, validation };
        let (events, id) = (shared.events.clone(), self.id);
        let journal = Journal::new(shared.paths.journal_file());
        let entry = Self::journal_entry(&self.profile, &session.path, ed.access.is_sudo());
        ed.saving = true;
        // On disk that a save is under way, should MalasDoh not see its end.
        self.autosave_drafts(shared);
        shared.rt.spawn(async move {
            let saved = io.save(&mut session, &text, &opts).await;
            // Record what happened to the server's file, then report.
            if let Some(r) = journal::entry_for(entry, &saved, &session.base_text, &text)
                && let Err(e) = journal.append(&r)
            {
                tracing::warn!("could not write the change journal: {e:#}");
                let msg = format!(
                    "The change journal could not be written ({e:#}); the save itself is reported in the editor."
                );
                events.session(id, SessionMsg::OpDone { result: Err(msg) });
            }
            let result = match saved {
                Ok(report) => Ok((session, report)),
                Err(e) => Err(match e.downcast_ref::<SaveError>() {
                    Some(SaveError::Conflict { current }) => SaveFailure::Conflict(current.clone()),
                    Some(SaveError::ValidationFailed { rule, output, rolled_back }) => SaveFailure::Check {
                        rule: rule.clone(),
                        output: output.clone(),
                        rolled_back: *rolled_back,
                        session: Box::new(session.clone()),
                    },
                    Some(SaveError::Deleted) => SaveFailure::Deleted,
                    Some(SaveError::RollbackFailed { rule, error, backup }) => SaveFailure::Trouble(Trouble {
                        kind: TroubleKind::RollbackFailed { rule: rule.clone() },
                        error: error.clone(),
                        backup: backup.clone(),
                        text: text.clone(),
                    }),
                    Some(SaveError::VerifyFailed { backup }) => SaveFailure::Trouble(Trouble {
                        kind: TroubleKind::VerifyFailed,
                        error: String::new(),
                        backup: backup.clone(),
                        text: text.clone(),
                    }),
                    Some(SaveError::Unconfirmed { stage, error, backup }) => SaveFailure::Trouble(Trouble {
                        kind: TroubleKind::Unconfirmed(*stage),
                        error: error.clone(),
                        backup: backup.clone(),
                        text: text.clone(),
                    }),
                    None => {
                        let msg = format!("{e:#}");
                        if msg.to_lowercase().contains("permission denied") {
                            SaveFailure::PermissionDenied(msg)
                        } else {
                            SaveFailure::Other(msg)
                        }
                    }
                }),
            };
            events.session(id, SessionMsg::Saved { editor, result });
        });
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

    /// Download into a local folder; files it would replace are reviewed
    /// first.
    pub fn download_to(&mut self, paths: Vec<String>, dir: PathBuf, shared: &Shared) {
        self.start_download(paths, dir, shared);
    }

    /// Queue an upload of `files` (files or folders) into `dir`. Once the
    /// files are known, those already on the server are reviewed first.
    fn start_upload(&mut self, files: Vec<PathBuf>, dir: String, shared: &Shared) {
        let Some(fs) = self.fs.clone() else { return };
        if files.is_empty() {
            return;
        }
        let what = match files.as_slice() {
            [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            many => format!("{} items", many.len()),
        };
        let id = self.browser.transfers.add(format!("Upload {what} to {}:{dir}", self.profile.display_name()), None);
        let opts = shared.transfer.read().unwrap().clone();
        let (events, sid) = (shared.events.clone(), self.id);
        let checker = self.conn.clone().map(|c| transfer::Checker::new(c, self.checker_sudo()));
        let place = format!("{dir} on {}", self.profile.display_name());
        shared.rt.spawn(async move {
            let planned = {
                let dir = dir.clone();
                tokio::task::spawn_blocking(move || transfer::plan_upload(&files, &dir, &opts)).await
            };
            let job = match planned {
                Ok(j) => j.map_err(|e| format!("{e:#}")),
                Err(e) => Err(e.to_string()),
            };
            let replaced = match &job {
                Ok(j) => malasdoh_core::replace::find(&fs, j, &dir, checker.as_ref()).await,
                Err(_) => Vec::new(),
            };
            let job = job.map(|mut j| {
                j.set_replaces(&replaced);
                j
            });
            events.session(sid, SessionMsg::JobPlanned { id, job, replaced, place });
        });
    }

    /// Queue a download of `paths` (files or folders) into `dir`.
    fn start_download(&mut self, paths: Vec<String>, dir: PathBuf, shared: &Shared) {
        let Some(fs) = self.fs.clone() else { return };
        if paths.is_empty() {
            return;
        }
        let what = match paths.as_slice() {
            [one] => sftp::file_name(one).to_string(),
            many => format!("{} items", many.len()),
        };
        let id = self
            .browser
            .transfers
            .add(format!("Download {what} from {} to {}", self.profile.display_name(), dir.display()), None);
        let opts = shared.transfer.read().unwrap().clone();
        let (events, sid) = (shared.events.clone(), self.id);
        let checker = self.conn.clone().map(|c| transfer::Checker::new(c, self.checker_sudo()));
        let place = dir.display().to_string();
        shared.rt.spawn(async move {
            let job = transfer::plan_download(&fs, &paths, &dir, &opts).await.map_err(|e| format!("{e:#}"));
            let replaced = match &job {
                Ok(j) => malasdoh_core::replace::find(&fs, j, &dir.to_string_lossy(), checker.as_ref()).await,
                Err(_) => Vec::new(),
            };
            let job = job.map(|mut j| {
                j.set_replaces(&replaced);
                j
            });
            events.session(sid, SessionMsg::JobPlanned { id, job, replaced, place });
        });
    }

    /// The limit on files copied at once, shared by this connection's transfers.
    pub fn transfer_limit(&mut self, parallel: usize) -> Arc<tokio::sync::Semaphore> {
        let n = parallel.clamp(1, 16);
        match &self.transfer_limit {
            Some((have, sem)) if *have == n => sem.clone(),
            _ => {
                let sem = Arc::new(tokio::sync::Semaphore::new(n));
                self.transfer_limit = Some((n, sem.clone()));
                sem
            }
        }
    }

    /// Start (or continue) a queued transfer.
    fn run_job(&mut self, id: u64, shared: &Shared) {
        let (Some(fs), Some(conn)) = (self.fs.clone(), self.conn.clone()) else {
            if let Some(t) = self.browser.transfers.get_mut(id) {
                t.state = crate::queue::State::Interrupted;
            }
            return;
        };
        let opts = shared.transfer.read().unwrap().clone();
        let limit = self.transfer_limit(opts.parallel);
        let Some((progress, mut job)) = self.browser.transfers.started(id) else { return };
        let sudo = self.checker_sudo();
        let (events, sid) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let checker = transfer::Checker::new(conn, sudo);
            let ended = transfer::run(&fs, &mut job, &opts, &progress, limit, Some(&checker))
                .await
                .map_err(|e| format!("{e:#}"));
            events.session(sid, SessionMsg::JobRan { id, job, ended });
        });
    }

    /// Checksums are computed as root while browsing as root, so the files
    /// can be read.
    pub fn checker_sudo(&self) -> Option<Option<String>> {
        match (&self.sudo, self.browser.root) {
            (Some(Access::Sudo { password }), true) => Some(password.clone()),
            _ => None,
        }
    }

    fn queue_control(&mut self, c: crate::queue::Control, shared: &Shared) {
        use crate::queue::{Control, State};
        match c {
            Control::Resume(id) => self.run_job(id, shared),
            Control::Pause(id) => {
                if let Some(t) = self.browser.transfers.get_mut(id) {
                    t.progress.pause.store(true, Ordering::Relaxed);
                    t.progress.cancel.store(true, Ordering::Relaxed);
                    t.state = State::Stopping;
                }
            }
            Control::Cancel(id) => {
                let fs = self.fs.clone();
                let Some(t) = self.browser.transfers.get_mut(id) else { return };
                if t.is_active() {
                    t.progress.pause.store(false, Ordering::Relaxed);
                    t.progress.cancel.store(true, Ordering::Relaxed);
                    t.state = State::Stopping;
                    return;
                }
                // Paused or waiting: remove what it left behind.
                let Some(mut job) = t.job.take() else { return };
                t.state = State::Stopping;
                let (events, sid) = (shared.events.clone(), self.id);
                shared.rt.spawn(async move {
                    if let Some(fs) = fs {
                        transfer::discard_partials(&fs, &mut job).await;
                    } else if job.way == transfer::Way::Down {
                        // Local partials can go even while disconnected.
                        for f in &job.files {
                            let _ = std::fs::remove_file(format!("{}{}", f.local.display(), transfer::PART));
                        }
                    }
                    events.session(sid, SessionMsg::JobRan { id, job, ended: Ok(Ended::Cancelled) });
                });
            }
        }
    }

    /// Compares files by checksum on this server, as root when browsing so.
    pub fn checker(&self) -> Option<Arc<transfer::Checker>> {
        self.conn.clone().map(|c| Arc::new(transfer::Checker::new(c, self.checker_sudo())))
    }

    pub fn connection(&self) -> Option<Arc<Connection>> {
        self.conn.clone()
    }

    pub fn fs(&self) -> Option<RemoteFs> {
        self.fs.clone()
    }

    /// A transfer run by someone else (a copy between servers), shown in this
    /// session's list; finish it with `SessionMsg::TransferDone { id, .. }`.
    pub fn add_transfer(&mut self, label: String) -> (u64, Arc<Progress>) {
        self.browser.transfers.add_external(label)
    }

    /// Show the local pane's actions in this session.
    /// The server's files.
    pub fn files_ui(&mut self, ui: &mut egui::Ui, shared: &Shared, settings: &Settings) {
        self.browser.terminal_dir = match self.active {
            Some(Pane::Term(id)) => self.terms.iter().find(|t| t.id == id),
            _ => self.terms.first(),
        }
        .and_then(|t| t.term.cwd.clone());
        let who = Who::of(&self.profile);
        self.browser.local_dir = self.local.as_ref().map(|l| l.path.display().to_string());
        for a in self.browser.ui(ui, &who, settings.confirm_delete) {
            self.browser_action(a, shared, settings);
        }
    }

    pub fn local_ui(&mut self, ui: &mut egui::Ui, shared: &Shared, settings: &Settings) {
        let Some(local) = &mut self.local else { return };
        for a in local.ui(ui, self.id) {
            match a {
                LocalAction::Upload(paths) => self.browser_action(browser::Action::Upload(paths), shared, settings),
                LocalAction::Download { paths, dir } => self.download_to(paths, dir, shared),
            }
        }
    }

    pub fn browser_action(&mut self, action: browser::Action, shared: &Shared, settings: &Settings) {
        use browser::Action as A;
        match action {
            A::Navigate(p) => self.navigate(p, shared),
            A::Refresh => self.refresh(shared),
            A::OpenSync => {
                let here = self.local.as_ref().map(|l| l.path.display().to_string());
                self.sync.show_for(&self.browser.path, here.as_deref());
            }
            A::Edit { path, sudo } => self.open_file(path, sudo, shared, settings),
            A::ExternalEdit(path) => {
                // As root while browsing as root, so checks also run as root.
                let access = if self.browser.root { self.sudo.clone().unwrap_or(Access::Sftp) } else { Access::Sftp };
                let ext_access = access.clone();
                let Some(io) = self.io(access) else { return };
                let dir = shared.paths.edit_cache_dir().join(uuid::Uuid::new_v4().simple().to_string());
                let (events, id) = (shared.events.clone(), self.id);
                shared.rt.spawn(async move {
                    let result = async {
                        let session = io.open(&path).await?;
                        malasdoh_core::paths::create_private_dir(&dir)?;
                        let local = dir.join(sftp::local_name(sftp::file_name(&path))?);
                        malasdoh_core::paths::write_private(&local, &session.encode(&session.base_text)?)?;
                        anyhow::Ok((session, local))
                    }
                    .await;
                    match result {
                        Ok((session, local)) => {
                            events.session(id, SessionMsg::ExternalReady { session, local, access: ext_access })
                        }
                        Err(e) => events
                            .session(id, SessionMsg::OpDone { result: Err(format!("Could not open {path}: {e:#}")) }),
                    }
                });
            }
            A::CopyToServer(paths) => self.cross_copy = Some(paths),
            A::Compare(paths) => {
                self.compare = Some(match paths.as_slice() {
                    [a, b] => CompareRequest::Pair(Side::remote(self, a), Side::remote(self, b)),
                    _ => CompareRequest::Pick { path: paths.into_iter().next().unwrap_or_default() },
                })
            }
            A::History(path) => self.history = Some(path),
            A::EditMany(path) => self.edit_many = Some((path, self.browser.root)),
            A::Chown { paths, owner, recursive, sudo } => match commands::chown(&paths, &owner, recursive) {
                Ok(cmd) => self.run_op(cmd, "change the owner", format!("Owner set to {owner}"), sudo, shared),
                Err(e) => self.notify(format!("{e:#}"), true),
            },
            A::Symlink { target, link } => match commands::symlink(&target, &link) {
                Ok(cmd) => self.run_op(cmd, "create the link", format!("Created {link} -> {target}"), false, shared),
                Err(e) => self.notify(format!("{e:#}"), true),
            },
            A::Extract(path) => match commands::extract(&path) {
                Ok((cmd, dest)) => self.run_op(cmd, "unpack", format!("Unpacked to {dest}"), false, shared),
                Err(e) => self.notify(format!("{e:#}"), true),
            },
            A::Compress { names, out, kind } => match commands::create(&self.browser.path, &names, &out, kind) {
                Ok(cmd) => self.run_op(cmd, "compress", format!("Created {out}"), false, shared),
                Err(e) => self.notify(format!("{e:#}"), true),
            },
            A::Follow { path, sudo } => self.follow(path, sudo, shared),
            A::OpenFind => self.find.show(&self.browser.path.clone()),
            A::Queue(c) => self.queue_control(c, shared),
            A::ToggleRoot => self.toggle_root(shared),
            A::OpenPatch => {
                let (dir, root) = (self.browser.path.clone(), self.browser.root);
                self.patch.show(&dir, root);
            }
            A::ToggleBookmark(dir) => {
                let b = &mut self.profile.bookmarks;
                if let Some(i) = b.iter().position(|x| *x == dir) {
                    b.remove(i);
                } else {
                    b.push(dir);
                    b.sort();
                }
                self.browser.bookmarks = b.clone();
                self.bookmarks_changed = true;
            }
            A::Download(paths) => {
                // With the local pane open, download into its folder.
                let dir = match &self.local {
                    Some(l) => l.path.clone(),
                    None => match crate::dialogs::FileDialog::new()
                        .id("download-to")
                        .set_title("Download to folder")
                        .pick_folder()
                    {
                        Some(d) => d,
                        None => return,
                    },
                };
                self.download_to(paths, dir, shared);
            }
            A::UploadPick => {
                if let Some(files) =
                    crate::dialogs::FileDialog::new().id(UPLOAD_ID).set_title("Upload files").pick_files()
                {
                    self.browser_action(A::Upload(files), shared, settings);
                }
            }
            A::Upload(files) => {
                let dir = self.browser.path.clone();
                self.start_upload(files, dir, shared);
            }
            A::UploadInto(files, dir) => self.start_upload(files, dir, shared),
            A::Relocate { paths, to, copy } => {
                let (what, did) = if copy { ("copy", "Copied") } else { ("move", "Moved") };
                let done = format!("{did} {} to {to}", count(paths.len(), "item"));
                match commands::relocate(&paths, &to, copy) {
                    Ok(cmd) => self.run_op(cmd, what, done, self.browser.root, shared),
                    Err(e) => self.notify(format!("{e:#}"), true),
                }
            }
            A::Duplicate(path) => match commands::duplicate(&path) {
                Ok(cmd) => {
                    let done = format!("Copied {}", sftp::file_name(&path));
                    self.run_op(cmd, "copy", done, self.browser.root, shared)
                }
                Err(e) => self.notify(format!("{e:#}"), true),
            },
            A::Mkdir(p) => self.fs_op(shared, format!("Created {p}"), move |fs| async move { fs.mkdir(&p).await }),
            A::NewFile(p) => {
                self.fs_op(shared, format!("Created {p}"), move |fs| async move { fs.create_new(&p, b"", None).await })
            }
            A::Rename { from, to } => {
                self.fs_op(shared, format!("Renamed to {to}"), move |fs| async move { fs.rename(&from, &to).await })
            }
            A::Delete(paths) => {
                let Some(fs) = self.fs.clone() else { return self.notify("Not connected", true) };
                let (events, id) = (shared.events.clone(), self.id);
                let server = self.profile.display_name();
                shared.rt.spawn(async move {
                    let mut failed = Vec::new();
                    for p in &paths {
                        if let Err(e) = fs.remove(p).await {
                            failed.push(format!("{p}: {e:#}"));
                        }
                    }
                    let (n, bad) = (paths.len(), failed.len());
                    let result = if bad == 0 {
                        Ok(format!("Deleted {} from {server}", count(n, "item")))
                    } else {
                        // A folder that failed may have lost some of its files.
                        Err(format!(
                            "Deleted {} of {} from {server}. Not deleted, or only in part:\n{}",
                            n - bad,
                            count(n, "item"),
                            failed.join("\n")
                        ))
                    };
                    events.session(id, SessionMsg::OpDone { result });
                });
            }
            A::Chmod { path, mode } => {
                self.fs_op(shared, format!("Permissions of {path} set to {mode:o}"), move |fs| async move {
                    fs.chmod(&path, mode).await
                })
            }
            A::TerminalHere(dir) => {
                self.start_dir = Some(dir);
                self.open_terminal(shared, settings);
                self.compact_view = CompactView::Panes;
            }
            A::TerminalFolder(dir) => self.navigate(dir, shared),
            A::CdInTerminal(dir) => self.send_to_terminal(format!("cd {}\r", ssh::shell_quote(&dir)).into_bytes()),
            A::ShowBackups(path) => {
                let root = edit::host_backup_dir(&shared.paths.backups_dir(), &self.profile.host, self.profile.port);
                let list = edit::list_local_backups(&root, &path);
                self.backups_view = Some((path, list));
            }
        }
    }

    pub fn editor_action(&mut self, editor: u64, action: EditorAction, shared: &Shared, settings: &Settings) {
        match action {
            EditorAction::Save { over, check } => self.save_editor(editor, over, check, shared, settings),
            EditorAction::Reload => self.reload_editor(editor, None, shared),
            EditorAction::ReadAs(e) => self.reload_editor(editor, Some(e), shared),
            EditorAction::TypeInTerminal(cmd) => self.type_in_terminal(&cmd, shared, settings),
            EditorAction::LookAgain => self.look_again(editor, shared),
            EditorAction::PutBack => self.put_back(editor, shared),
            EditorAction::Reveal | EditorAction::Backups | EditorAction::History | EditorAction::Compare => {
                let Some(ed) = self.editors.iter().find(|e| e.id == editor) else { return };
                let path = ed.session.path.clone();
                match action {
                    EditorAction::Reveal => {
                        self.compact_view = CompactView::Files;
                        self.reveal(&path, shared);
                    }
                    EditorAction::Backups => self.browser_action(browser::Action::ShowBackups(path), shared, settings),
                    EditorAction::History => self.browser_action(browser::Action::History(path), shared, settings),
                    _ => self.browser_action(browser::Action::Compare(vec![path]), shared, settings),
                }
            }
            EditorAction::RetryWithSudo => {
                if let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) {
                    ed.state = EditorState::Busy("Checking sudo…".into());
                }
                match self.sudo.clone() {
                    Some(access) => {
                        if let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) {
                            ed.access = access;
                        }
                        self.save_editor(editor, Over::Nothing, true, shared, settings);
                    }
                    None => self.ensure_sudo(AfterSudo::Save { editor, over: Over::Nothing, check: true }, shared),
                }
            }
        }
    }

    /// Notice saves made in an external editor (checked about once a second).
    /// Put a command at a shell's prompt, for the user to read and run: in a
    /// terminal shown lately, or a new one where that runs a program.
    fn type_in_terminal(&mut self, cmd: &str, shared: &Shared, settings: &Settings) {
        let free = |t: &&TermPane| t.tx.is_some() && t.term.at_a_shell();
        let id = match self.terms.iter().rev().find(free) {
            Some(t) => t.id,
            None => {
                self.open_ordinary_terminal(shared, settings);
                let Some(t) = self.terms.last() else { return };
                t.id
            }
        };
        let Some(t) = self.terms.iter_mut().find(|t| t.id == id) else { return };
        if let Some(tx) = &t.tx {
            let _ = tx.send(ShellCmd::Input(cmd.as_bytes().to_vec()));
        }
        t.term.take_focus = true;
        self.active = Some(Pane::Term(id));
        self.compact_view = CompactView::Panes;
    }

    /// Files open in an external editor that were saved there. `shown`: this
    /// server's tab is in front. Returns what to say when it is not.
    pub fn poll_external(&mut self, shown: bool, shared: &Shared, settings: &Settings) -> Option<String> {
        if self.last_external_check.elapsed().as_millis() < 500 || self.externals.is_empty() {
            return None;
        }
        self.last_external_check = Instant::now();
        let mut changed = Vec::new();
        for x in &mut self.externals {
            let now = stamp_of(&x.local);
            let settled = std::mem::replace(&mut x.seen, now) == now;
            if now.is_some() && settled && now != x.taken {
                x.taken = now;
                changed.push((x.local.clone(), x.session.clone(), x.access.clone(), x.moved));
            }
        }
        let mut say = None;
        for (local, session, access, moved) in changed {
            let path = session.path.clone();
            let text = match std::fs::read(&local).map_err(anyhow::Error::from).and_then(|b| Ok(session.decode(&b)?.0))
            {
                Ok(t) => t,
                Err(e) => {
                    self.notify(format!("{path}, as saved in the external editor, was not taken: {e:#}"), true);
                    continue;
                }
            };
            let id = match self.editors.iter().position(|e| e.external.as_ref() == Some(&local)) {
                Some(i) => self.editors[i].id,
                None if !session.is_modified(&text) => continue,
                None => {
                    let id = self.next();
                    let check = find_rule(&settings.validation_rules, &path).cloned();
                    let mut ed = Editor::new(id, session, access, check);
                    ed.external = Some(local.clone());
                    ed.moved = moved;
                    self.editors.push(ed);
                    id
                }
            };
            let ed = self.editors.iter_mut().find(|e| e.id == id).unwrap();
            if ed.text == text {
                continue;
            }
            // Typed here since the last version from there: that is kept (the
            // editor offers it back), and nothing is saved without a look.
            let typed_here = ed.is_modified() && ed.external_text.as_ref() != Some(&ed.text);
            let busy = matches!(ed.state, EditorState::Busy(_));
            ed.external_text = Some(text.clone());
            ed.replace_text(text);
            ed.message = Some(if typed_here {
                ("Replaced by what was saved in the external editor.".into(), true)
            } else {
                ("Changed in the external editor.".into(), false)
            });
            if shown {
                self.active = Some(Pane::Editor(id));
            } else {
                say = Some(format!("{path} was changed in the external editor: its tab has the changes."));
            }
            // With review on this shows the diff first, as for any save.
            if !busy && !typed_here && ed.request_save(settings.review_before_save).is_some() {
                self.save_editor(id, Over::Nothing, true, shared, settings);
            }
        }
        say
    }

    /// Read every file the patch touches and try it in memory.
    fn patch_check(&mut self, text: String, base: String, strip: usize, sudo: bool, shared: &Shared) {
        use crate::patch_ui::{FileCheck, Status, remote_path};
        use malasdoh_core::patch::{self, Applied};
        let then = AfterSudo::PatchCheck { text: text.clone(), base: base.clone(), strip };
        let Some(access) = self.access_for(sudo, then, shared) else { return };
        let Some(io) = self.io(access) else {
            self.patch.busy = false;
            return self.notify("Not connected", true);
        };
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = async {
                let files = patch::parse(&text)?;
                let mut out = Vec::new();
                for fp in files {
                    let remote = remote_path(&base, fp.path(), strip);
                    let status = if fp.is_deletion() {
                        Status::Skipped("deletes the file; not done here (delete it in the browser)".into())
                    } else {
                        match io.read_bytes(&remote).await {
                            Err(e) => Status::Failed(format!("{e:#}")),
                            Ok(None) if fp.is_new_file() => match patch::apply("", &fp) {
                                Ok(Applied::Changed(t)) => Status::New { text: t },
                                Ok(Applied::AlreadyApplied) => Status::Already,
                                Err(e) => Status::Failed(e.to_string()),
                            },
                            Ok(None) => Status::Failed("does not exist".into()),
                            // A new file that is already there with the same text: done.
                            Ok(Some(have)) if fp.is_new_file() => match patch::apply("", &fp) {
                                Ok(Applied::Changed(t)) if text::decode(&have).is_ok_and(|(h, _)| h == t) => {
                                    Status::Already
                                }
                                _ => Status::Failed("should be new, but already exists".into()),
                            },
                            Ok(Some(_)) => match io.open(&remote).await {
                                Err(e) => Status::Failed(format!("{e:#}")),
                                Ok(session) => match patch::apply(&session.base_text, &fp) {
                                    Ok(Applied::Changed(new_text)) => {
                                        let (added, removed) = fp.counts();
                                        Status::Ready { session: Box::new(session), new_text, added, removed }
                                    }
                                    Ok(Applied::AlreadyApplied) => Status::Already,
                                    Err(e) => Status::Failed(e.to_string()),
                                },
                            },
                        }
                    };
                    out.push(FileCheck { patch_path: fp.path().to_string(), remote, status });
                }
                anyhow::Ok(out)
            }
            .await
            .map_err(|e| format!("{e:#}"));
            events.session(id, SessionMsg::PatchChecked(result));
        });
    }

    /// Save the checked files one by one, stopping at the first failure.
    fn patch_apply(&mut self, shared: &Shared, settings: &Settings) {
        use crate::patch_ui::Status;
        let Some(Ok(files)) = &self.patch.checked else { return };
        let sudo = self.patch.sudo;
        let jobs: Vec<(String, Option<EditSession>, String)> = files
            .iter()
            .filter_map(|f| match &f.status {
                Status::Ready { session, new_text, .. } => {
                    Some((f.remote.clone(), Some((**session).clone()), new_text.clone()))
                }
                Status::New { text } => Some((f.remote.clone(), None, text.clone())),
                _ => None,
            })
            .collect();
        let Some(access) = self.access_for(sudo, AfterSudo::PatchApply, shared) else { return };
        let Some(io) = self.io(access) else {
            self.patch.busy = false;
            return self.notify("Not connected", true);
        };
        let rules = settings.validation_rules.clone();
        let backup_root = edit::host_backup_dir(&shared.paths.backups_dir(), &self.profile.host, self.profile.port);
        let remote_backup = self.profile.remote_backup;
        let journal = Journal::new(shared.paths.journal_file());
        let entries: Vec<journal::Entry> =
            jobs.iter().map(|(p, _, _)| Self::journal_entry(&self.profile, p, sudo)).collect();
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let mut results = Vec::new();
            for ((path, session, text), entry) in jobs.into_iter().zip(entries) {
                let server = entry.connection.clone();
                let outcome = match session {
                    Some(mut session) => {
                        let opts = SaveOptions {
                            local_backup_dir: Some(backup_root.clone()),
                            remote_backup,
                            over: Over::Nothing,
                            validation: find_rule(&rules, &path).cloned(),
                        };
                        let saved = io.save(&mut session, &text, &opts).await;
                        if let Some(r) = journal::entry_for(entry, &saved, &session.base_text, &text) {
                            let _ = journal.append(&r);
                        }
                        saved.map(|rep| SaveNote::new(rep, &server))
                    }
                    None => {
                        let bytes = text.as_bytes();
                        let made = io.create_new(&path, bytes, 0o644).await;
                        if made.is_ok() {
                            let e = journal::Entry { time: journal::now(), ..entry }.with_change("", &text);
                            let _ = journal.append(&e);
                        }
                        made.map(|_| SaveNote::created())
                    }
                };
                let failed = outcome.is_err();
                results.push((path, outcome.map_err(|e| format!("{e:#}"))));
                if failed {
                    break;
                }
            }
            events.session(id, SessionMsg::PatchApplied(results));
        });
    }

    /// Switch the browser to root (SFTP through sudo, set up first if
    /// needed) or back to your own user.
    pub fn toggle_root(&mut self, shared: &Shared) {
        if self.browser.root {
            if let Some(fs) = self.fs_user.take() {
                self.fs = Some(fs);
            }
            self.browser.root = false;
            self.notify("Back to your own user.", false);
            return self.refresh(shared);
        }
        let Some(access) = self.access_for(true, AfterSudo::RootBrowse, shared) else {
            self.browser.root_pending = true;
            return;
        };
        let (Some(conn), Access::Sudo { password }) = (self.conn.clone(), access) else { return };
        self.browser.root_pending = true;
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = conn.open_sftp_sudo(password.as_deref()).await.map_err(|e| format!("{e:#}"));
            events.session(id, SessionMsg::RootFs(result));
        });
    }

    /// Write a draft of every modified file whose text changed since the
    /// last one, and remove drafts of files that are no longer modified.
    pub fn autosave_drafts(&mut self, shared: &Shared) {
        use std::hash::{Hash, Hasher};
        let profile = self.profile.id;
        for ed in &mut self.editors {
            if ed.is_modified() {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                let saving = ed.outcome_unknown();
                (&ed.text, saving).hash(&mut h);
                let h = h.finish();
                if ed.draft_saved != Some(h) {
                    let d = Draft {
                        profile,
                        sudo: ed.access.is_sudo(),
                        session: ed.session.clone(),
                        text: ed.text.clone(),
                        saved: journal::now(),
                        saving,
                    };
                    match shared.drafts.save(&d) {
                        Ok(()) => ed.draft_saved = Some(h),
                        Err(e) => tracing::warn!("{e:#}"),
                    }
                }
            } else if ed.draft_saved.take().is_some() {
                shared.drafts.remove(profile, &ed.session.path, ed.access.is_sudo());
            }
        }
    }

    /// Throw away the unsaved edits of every open file (closing on purpose).
    pub fn discard_drafts(&mut self, shared: &Shared) {
        for ed in &mut self.editors {
            if ed.draft_saved.take().is_some() || ed.is_modified() {
                shared.drafts.remove(self.profile.id, &ed.session.path, ed.access.is_sudo());
            }
        }
    }

    /// Reopen a draft: the editor gets the version it was based on, so a
    /// save notices if the server's copy changed and offers the merge.
    pub fn restore_draft(&mut self, d: Draft, shared: &Shared, settings: &Settings) {
        let access = if d.sudo {
            match &self.sudo {
                Some(a) => a.clone(),
                None => return self.ensure_sudo(AfterSudo::Restore(Box::new(d)), shared),
            }
        } else {
            Access::Sftp
        };
        let id = self.next();
        let check = find_rule(&settings.validation_rules, &d.session.path).cloned();
        let mut ed = Editor::new(id, d.session, access, check);
        ed.text = d.text;
        let when = journal::format_time(d.saved);
        if d.saving {
            let root = edit::host_backup_dir(&shared.paths.backups_dir(), &self.profile.host, self.profile.port);
            ed.trouble = Some(Trouble {
                kind: TroubleKind::Unconfirmed(Stage::Writing),
                error: format!("MalasDoh closed while this was being saved, {when}"),
                backup: edit::list_local_backups(&root, &ed.session.path).into_iter().next(),
                text: ed.text.clone(),
            });
        } else {
            ed.message = Some((
                format!("With your unsaved edits from {when}. Load again (⟳) gives the server's version."),
                false,
            ));
        }
        // In place of the file as it was reopened, unless that was edited too.
        self.editors.retain(|e| {
            e.is_modified() || e.session.path != ed.session.path || e.access.is_sudo() != ed.access.is_sudo()
        });
        self.editors.push(ed);
        self.active = Some(Pane::Editor(id));
        if d.saving {
            self.look_again(id, shared);
        }
    }

    /// Close a file, asking first if it has unsaved changes.
    pub fn close_file(&mut self, id: u64) {
        if self.editors.iter().any(|e| e.id == id && e.is_modified()) {
            self.active = Some(Pane::Editor(id));
            self.close_ask = Some(id);
        } else {
            self.close_editor(id);
        }
    }

    fn close_editor(&mut self, id: u64) {
        self.leave(Pane::Editor(id));
        self.editors.retain(|e| e.id != id);
    }

    /// `pane` is about to close: if it is the one shown, the tab after it
    /// (or before, for the last one) is shown instead.
    fn leave(&mut self, pane: Pane) {
        if self.active != Some(pane) {
            return;
        }
        let tabs: Vec<Pane> = self.panes().into_iter().map(|(p, _)| p).collect();
        self.active = next_shown(&tabs, pane);
        if self.active == self.split {
            self.split = None;
        }
    }

    /// "Save the changes?" for a file asked to close.
    fn close_ask_ui(&mut self, ctx: &egui::Context, shared: &Shared, settings: &Settings) {
        // A save that was called off (or failed) does not close it later.
        if let Some(id) = self.close_after_save
            && !self.editors.iter().any(|e| e.id == id && !matches!(e.state, EditorState::Ready))
        {
            self.close_after_save = None;
        }
        let Some(id) = self.close_ask else { return };
        let Some(ed) = self.editors.iter_mut().find(|e| e.id == id) else {
            self.close_ask = None;
            return;
        };
        enum Answer {
            Save,
            Discard,
            Cancel,
        }
        let connected = self.state == ConnState::Connected;
        let who = Who::of(&self.profile);
        let mut answer = None;
        crate::dlg::modal(ctx, egui::Id::new(("close-file", self.id)), |ui| {
            ui.heading(format!("Save {} before closing it?", sftp::file_name(&ed.session.path)));
            who.line(ui);
            ui.monospace(&ed.session.path);
            ui.label(if connected {
                "Your changes are only in the editor, not on the server."
            } else {
                "Your changes are only in the editor. The server is not connected: reconnect to save them."
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let save = ui.add_enabled(connected, crate::look::primary(ui, "Save and close"));
                if save.clicked() || (connected && crate::dlg::enter(ui, false)) {
                    answer = Some(Answer::Save);
                }
                if ui.button("Keep editing").on_hover_text("Esc").clicked() || crate::dlg::escape(ui) {
                    answer = Some(Answer::Cancel);
                }
                ui.separator();
                if ui
                    .add(crate::look::danger(ui, "Discard changes"))
                    .on_hover_text("The changes are gone for good")
                    .clicked()
                {
                    answer = Some(Answer::Discard);
                }
            });
        });
        let Some(answer) = answer else { return };
        self.close_ask = None;
        match answer {
            Answer::Cancel => self.focus_active(),
            Answer::Discard => {
                shared.drafts.remove(self.profile.id, &ed.session.path, ed.access.is_sudo());
                self.close_editor(id);
                self.focus_active();
            }
            Answer::Save => {
                let action = ed.request_save(settings.review_before_save);
                self.close_after_save = Some(id);
                if let Some(a) = action {
                    self.editor_action(id, a, shared, settings);
                }
            }
        }
    }

    /// The terminal shown has the keyboard (on a phone, the rest makes room).
    /// In a terminal, or in a file.
    pub fn typing_in_pane(&self) -> bool {
        self.typing_in_terminal()
            || matches!(self.active, Some(Pane::Editor(id)) if self.editors.iter().any(|e| e.id == id && e.typing))
    }

    pub fn typing_in_terminal(&self) -> bool {
        matches!(self.active, Some(Pane::Term(id)) if self.terms.iter().any(|t| t.id == id && t.term.had_focus))
    }

    pub fn close_terminal(&mut self, id: u64) {
        if let Some(name) = self.terms.iter().find(|t| t.id == id && t.is_live()).and_then(|t| t.lasting.clone()) {
            self.notify(
                format!(
                    "{name} keeps running on the server. Go back to it, or end it, from the terminal menu \
                     (⏷ next to + Terminal; … on a phone), or type exit in it to end it."
                ),
                false,
            );
        }
        self.leave(Pane::Term(id));
        self.terms.retain(|t| t.id != id);
    }

    /// Give a file just opened the keyboard, unless that is in use.
    fn focus_opened(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.focus_if_idle)
            && !crate::shortcut::typing(ctx)
            && !crate::shortcut::blocked(ctx)
            && !crate::look::is_touch(ctx)
        {
            self.focus_active();
        }
    }

    /// The file list that has the keyboard, for after a window or a dialog.
    pub fn focused_list(&self) -> Option<List> {
        if self.browser.has_keyboard() {
            Some(List::Server)
        } else {
            self.local.as_ref().filter(|l| l.has_keyboard()).map(|_| List::Local)
        }
    }

    /// The keyboard goes from the terminal or file to the server's files, to
    /// this computer's if shown, and back.
    pub fn next_list(&mut self, ctx: &egui::Context) {
        let next = match self.focused_list() {
            None => Some(List::Server),
            Some(List::Server) => self.local.is_some().then_some(List::Local),
            Some(List::Local) => None,
        };
        if !next.is_some_and(|l| self.focus_list(ctx, l)) {
            self.focus_active();
        }
    }

    /// Give the keyboard to a file list, if it is still shown.
    pub fn focus_list(&mut self, ctx: &egui::Context, list: List) -> bool {
        // From the terminal or a text box, which would keep it.
        ctx.memory_mut(|m| m.focused().map(|id| m.surrender_focus(id)));
        self.browser.drop_keyboard();
        if let Some(l) = &mut self.local {
            l.drop_keyboard();
        }
        match (list, &mut self.local) {
            (List::Server, _) => self.browser.take_keyboard(),
            (List::Local, Some(l)) => l.take_keyboard(),
            (List::Local, None) => return false,
        }
        true
    }

    /// Give the keyboard to the pane shown (after switching to it).
    pub fn focus_active(&mut self) {
        match self.active {
            Some(Pane::Term(id)) => {
                if let Some(t) = self.terms.iter_mut().find(|t| t.id == id) {
                    t.term.take_focus = true;
                }
            }
            Some(Pane::Editor(id)) => {
                if let Some(e) = self.editors.iter_mut().find(|e| e.id == id) {
                    e.focus();
                }
            }
            _ => {}
        }
    }

    /// The next (or previous, with `step` -1) pane in tab order.
    pub fn cycle_pane(&mut self, step: isize) {
        let panes: Vec<Pane> = self.panes().into_iter().map(|(p, _)| p).collect();
        if panes.is_empty() {
            return;
        }
        let here = self.active.and_then(|a| panes.iter().position(|p| *p == a)).unwrap_or(0) as isize;
        let to = panes[(here + step).rem_euclid(panes.len() as isize) as usize];
        if self.split == Some(to) {
            self.split = self.active;
        }
        self.active = Some(to);
        self.focus_active();
    }

    /// Close the pane shown, as [`Self::close_pane`].
    pub fn close_active(&mut self) {
        if let Some(p) = self.active {
            self.close_pane(p);
        }
    }

    /// Close a terminal, a followed log, or a file (asking about unsaved
    /// changes). If it was shown, the keyboard goes to what is shown next.
    pub fn close_pane(&mut self, pane: Pane) {
        let shown = self.active == Some(pane);
        match pane {
            Pane::Term(id) => self.close_terminal(id),
            Pane::Log(id) => self.close_log(id),
            Pane::Editor(id) => self.close_file(id),
        }
        if shown {
            self.focus_active();
        }
    }

    /// Every pane, with its label, in tab order. Files of the same name say
    /// which folder they are in.
    pub fn panes(&self) -> Vec<(Pane, String)> {
        let mut v: Vec<(Pane, String)> = self.terms.iter().map(|t| (Pane::Term(t.id), t.title())).collect();
        v.extend(self.logs.iter().map(|l| (Pane::Log(l.id), l.title())));
        let name = |p: &str| malasdoh_core::sftp::file_name(p).to_string();
        v.extend(self.editors.iter().map(|e| {
            let path = &e.session.path;
            let twin = self.editors.iter().any(|o| o.id != e.id && name(&o.session.path) == name(path));
            let folder = name(&malasdoh_core::sftp::parent(path));
            let title = if twin && !folder.is_empty() { format!("{folder}/{}", e.title()) } else { e.title() };
            (Pane::Editor(e.id), title)
        }));
        v
    }

    /// What a pane's tab says when pointed at.
    pub fn pane_hint(&self, pane: Pane) -> String {
        match pane {
            Pane::Term(id) => match self.terms.iter().find(|t| t.id == id) {
                Some(t) => {
                    let mut s = t.term.cwd.clone().map(|d| format!("In {d}\n")).unwrap_or_default();
                    s.push_str(&match &t.lasting {
                        Some(name) => format!(
                            "Lasting ({name}): it keeps running on the server if the connection drops, and comes back \
                             on reconnect. In tmux, scroll back with Ctrl+B then [ (q to leave)."
                        ),
                        None => "Ends if the connection drops.".into(),
                    });
                    s
                }
                None => String::new(),
            },
            Pane::Log(id) => self.logs.iter().find(|l| l.id == id).map(|l| l.path.clone()).unwrap_or_default(),
            Pane::Editor(id) => {
                self.editors.iter().find(|e| e.id == id).map(|e| e.session.path.clone()).unwrap_or_default()
            }
        }
    }

    /// Show `pane` in front. One already shown on the split side trades places.
    pub fn show_pane(&mut self, pane: Pane) {
        if self.split == Some(pane) {
            self.split = self.active;
        }
        self.active = Some(pane);
        self.compact_view = CompactView::Panes;
        self.focus_active();
    }

    /// Move the tab at `from` to `to`, among those of `kind`.
    pub fn move_pane(&mut self, kind: Pane, from: usize, to: usize) {
        fn shift<T>(v: &mut Vec<T>, from: usize, to: usize) {
            if from < v.len() && to < v.len() {
                let x = v.remove(from);
                v.insert(to, x);
            }
        }
        match kind {
            Pane::Term(_) => shift(&mut self.terms, from, to),
            Pane::Log(_) => shift(&mut self.logs, from, to),
            Pane::Editor(_) => shift(&mut self.editors, from, to),
        }
    }

    /// Show a second pane beside the active one, or stop. With only one pane,
    /// a new terminal is opened for the other side.
    pub fn toggle_split(&mut self, shared: &Shared, settings: &Settings) {
        if self.split.take().is_some() {
            return;
        }
        let active = self.active;
        let other = self.panes().into_iter().map(|(p, _)| p).find(|p| Some(*p) != active);
        match other {
            Some(p) => self.split = Some(p),
            None if self.state == ConnState::Connected => {
                self.open_terminal(shared, settings);
                self.split = self.active;
                self.active = active;
            }
            None => {}
        }
    }

    /// A file did not open, and there is another way.
    fn not_opened_ui(&mut self, ctx: &egui::Context, shared: &Shared, settings: &Settings) {
        let Some(n) = &self.not_opened else { return };
        let name = sftp::file_name(&n.path);
        let mut again = None;
        let mut close = false;
        let r = crate::dlg::modal(ctx, egui::Id::new(("not-opened", self.id)), |ui| {
            ui.set_max_width(crate::dlg::at_most(ui, 420.0));
            match &n.why {
                OpenWhy::Denied => {
                    ui.heading(format!("{name} is not readable by {}", self.profile.user));
                    ui.label("It can be opened as root, through sudo. Saving it is then done as root too.");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.add(crate::look::primary(ui, "Open as root")).clicked() {
                            again = Some((true, Encoding::Utf8));
                        }
                        close |= ui.button("Cancel").clicked();
                    });
                }
                OpenWhy::Encoding(e) => {
                    ui.heading(format!("What is {name} written in?"));
                    ui.label("It is not Unicode text, and nothing in it says what it is. Pick one; if the characters look wrong, pick another in the line above the text. Nothing is changed by looking.")
                        .on_hover_text(e);
                    ui.add_space(6.0);
                    if let Some(e) = crate::editor::pick_encoding(ui, None) {
                        again = Some((n.sudo, e));
                    }
                    ui.add_space(8.0);
                    close |= ui.button("Cancel").clicked();
                }
            }
            close |= crate::dlg::escape(ui);
        });
        if let Some((sudo, enc)) = again {
            let path = n.path.clone();
            self.not_opened = None;
            self.open_file_as(path, sudo, enc, shared, settings);
        } else if close || r.should_close() {
            self.not_opened = None;
        }
    }

    fn drafts_ui(&mut self, ui: &mut egui::Ui, shared: &Shared, settings: &Settings) {
        // The one whose "Discard" was clicked once: there is no undo.
        let key = egui::Id::new(("draft-discard", self.id));
        let asked: Option<String> = ui.data(|d| d.get_temp(key));
        let mut ask = None;
        if self.found_drafts.is_empty() {
            return;
        }
        let mut restore = None;
        let mut discard = None;
        egui::Frame::group(ui.style()).fill(ui.visuals().faint_bg_color).show(ui, |ui| {
            ui.label(RichText::new("Unsaved edits from last time").strong());
            for (i, d) in self.found_drafts.iter().enumerate() {
                // The path is cut to leave room for the buttons.
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let this = format!("{}{}", d.session.path, d.sudo);
                        if asked.as_ref() == Some(&this) {
                            if ui.button("Keep").clicked() {
                                ask = Some(None);
                            }
                            if ui.add(crate::look::danger(ui, "Discard for good")).clicked() {
                                discard = Some(i);
                            }
                        } else if ui.button("Discard…").on_hover_text("Delete these edits for good").clicked() {
                            ask = Some(Some(this));
                        }
                        if ui.button("Restore").on_hover_text("Open the file with these edits, not saved yet").clicked()
                        {
                            restore = Some(i);
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let root = if d.sudo { " as root" } else { "" };
                            let when = journal::format_time(d.saved);
                            let name = sftp::file_name(&d.session.path);
                            ui.add(egui::Label::new(format!("{name}{root}, {when}")).truncate())
                                .on_hover_text(&d.session.path);
                        });
                    });
                });
            }
        });
        if ask.is_some() || discard.is_some() {
            ui.data_mut(|m| match ask.flatten() {
                Some(this) => {
                    m.insert_temp(key, this);
                }
                None => m.remove::<String>(key),
            });
        }
        if let Some(i) = restore {
            let d = self.found_drafts.remove(i);
            self.restore_draft(d, shared, settings);
        } else if let Some(i) = discard {
            let d = self.found_drafts.remove(i);
            shared.drafts.remove(d.profile, &d.session.path, d.sudo);
        }
    }

    /// After a drop that ended ordinary terminals: offer lasting ones.
    fn offer_lasting_ui(&mut self, ui: &mut egui::Ui, shared: &Shared, settings: &Settings) {
        if !self.offer_lasting {
            return;
        }
        let mut answer = None;
        egui::Frame::group(ui.style()).fill(ui.visuals().faint_bg_color).show(ui, |ui| {
            let kept = self.terms.iter().any(|t| t.lasting.is_some());
            let what = if kept { "the terminals that do not last" } else { "its terminals" };
            ui.label(RichText::new(format!("The connection dropped, and {what} ended with it")).strong());
            ui.label(
                "Terminals that last run in tmux on the server: what runs in them keeps going while the \
                 connection is down, and they come back when it reconnects.",
            );
            ui.horizontal_wrapped(|ui| {
                if ui.add(crate::look::primary(ui, "Make terminals here last")).clicked() {
                    answer = Some(true);
                }
                if ui.button("Not now").on_hover_text("Connection settings can change this later").clicked() {
                    answer = Some(false);
                }
            });
        });
        let Some(yes) = answer else { return };
        self.offer_lasting = false;
        self.profile.lasting_offered = true;
        self.profile.lasting_terminals = yes;
        self.lasting_choice_changed = true;
        if yes {
            // The terminal opened in place of the lost ones, if not typed in
            // yet, becomes a lasting one.
            let unused: Vec<u64> = self.terms.iter().filter(|t| t.lasting.is_none() && !t.used).map(|t| t.id).collect();
            self.terms.retain(|t| !unused.contains(&t.id));
            if matches!(self.active, Some(Pane::Term(id)) if unused.contains(&id)) {
                self.active = self.terms.first().map(|t| Pane::Term(t.id));
            }
            self.open_lasting_terminal(None, shared, settings);
        }
    }

    pub fn pane_ui(&mut self, ui: &mut egui::Ui, shared: &Shared, settings: &Settings) {
        self.focus_opened(ui.ctx());
        self.offer_lasting_ui(ui, shared, settings);
        self.drafts_ui(ui, shared, settings);
        let panes = self.panes();
        // A split side that closed, or became the active pane, goes away.
        if self.split.is_some_and(|s| Some(s) == self.active || !panes.iter().any(|(p, _)| *p == s)) {
            self.split = None;
        }
        match (self.active, self.split) {
            (Some(left), Some(right)) => {
                let mut pick = None;
                let mut close = false;
                let half = ui.available_width() / 2.0;
                egui::Panel::right(egui::Id::new("split-side"))
                    .resizable(true)
                    .default_size(half)
                    .size_range(160.0..=(2.0 * half - 160.0).max(161.0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let name = panes.iter().find(|(p, _)| *p == right).map(|(_, n)| n.clone());
                            egui::ComboBox::from_id_salt(("split-pick", self.id))
                                .selected_text(name.unwrap_or_default())
                                .show_ui(ui, |ui| {
                                    for (p, n) in panes.iter().filter(|(p, _)| *p != left) {
                                        if ui.selectable_label(*p == right, n).clicked() {
                                            pick = Some(*p);
                                        }
                                    }
                                });
                            if ui.small_button("✖").on_hover_text("Back to one pane").clicked() {
                                close = true;
                            }
                        });
                        self.render_pane(Some(right), ui, shared, settings);
                    });
                // A header on this side too, so the two line up.
                let name = panes.iter().find(|(p, _)| *p == left).map(|(_, n)| n.clone()).unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.set_min_height(ui.spacing().interact_size.y);
                    ui.label(RichText::new(name).weak());
                });
                self.render_pane(Some(left), ui, shared, settings);
                if pick.is_some() {
                    self.split = pick;
                } else if close {
                    self.split = None;
                }
            }
            (active, _) => self.render_pane(active, ui, shared, settings),
        }
        self.dialogs_ui(ui, shared, settings);
    }

    fn render_pane(&mut self, pane: Option<Pane>, ui: &mut egui::Ui, shared: &Shared, settings: &Settings) {
        match pane {
            Some(Pane::Term(id)) => {
                let Some(t) = self.terms.iter_mut().find(|t| t.id == id) else { return };
                t.term.set_font_size(settings.terminal_font_size);
                let opts = crate::terminal::TermOptions {
                    theme: crate::look::terminal_theme(ui.ctx()),
                    copy_on_select: settings.copy_on_select,
                    ctrl_v_pastes: settings.ctrl_v_pastes,
                    alt_is_meta: settings.alt_is_meta,
                    confirm_paste: settings.confirm_paste,
                    right_click_menu: settings.right_click_menu,
                    touch: crate::look::is_touch(ui.ctx()),
                    // A hardware keyboard has the keys the row would add; but
                    // an on-screen keyboard showing is typed on.
                    on_screen_keys: crate::look::is_touch(ui.ctx())
                        && (!crate::look::hardware_keyboard(ui.ctx()) || crate::look::keyboard_up(ui.ctx())),
                    compact: crate::dlg::narrow(ui.ctx()),
                    tools: self.split.is_some() && !crate::dlg::narrow(ui.ctx()),
                };
                let out = t.term.ui(ui, &opts);
                if out.again {
                    t.ended = false;
                    if self.state == ConnState::Connected {
                        self.shell_again(id, shared);
                    } else if self.state == ConnState::Disconnected {
                        self.reconnect = true;
                    }
                    return;
                }
                if out.start_log {
                    let host = edit::host_backup_dir(
                        &shared.paths.data_dir.join("logs"),
                        &self.profile.host,
                        self.profile.port,
                    );
                    let stamp = time::OffsetDateTime::now_utc()
                        .format(&time::macros::format_description!("[year][month][day]-[hour][minute][second]Z"))
                        .unwrap_or_default();
                    let path = host.join(format!("{stamp}-terminal{id}.log"));
                    match t.term.start_log(path.clone()) {
                        Ok(()) => self.toast = Some((format!("Logging to {}", path.display()), false, Instant::now())),
                        Err(e) => self.toast = Some((format!("Could not start the log: {e}"), true, Instant::now())),
                    }
                }
                if let Some(tx) = &t.tx {
                    if let Some((c, r)) = out.resize {
                        let _ = tx.send(ShellCmd::Resize(c, r));
                    }
                    if !out.send.is_empty() {
                        t.used = true;
                        // Kept for "type into several terminals".
                        self.typed.push((id, out.send.clone()));
                        let _ = tx.send(ShellCmd::Input(out.send));
                    }
                }
            }
            Some(Pane::Editor(id)) => {
                let Some(ed) = self.editors.iter_mut().find(|e| e.id == id) else { return };
                let place = Place {
                    who: &Who::of(&self.profile),
                    connected: self.state == ConnState::Connected && self.fs.is_some(),
                    font_size: settings.editor_font_size,
                    review: settings.review_before_save,
                };
                if let Some(action) = ed.ui(ui, &place) {
                    self.editor_action(id, action, shared, settings);
                }
            }
            Some(Pane::Log(id)) => {
                let Some(l) = self.logs.iter_mut().find(|l| l.id == id) else { return };
                if let Some(LogAction::Restart) = l.ui(ui) {
                    let (path, sudo) = (l.path.clone(), l.sudo);
                    self.close_log(id);
                    self.follow(path, sudo, shared);
                }
            }
            None => {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.3);
                    ui.label(RichText::new("Nothing open").strong());
                    ui.label("Double-click a file in the list to edit it, or work in a terminal.");
                    ui.add_space(6.0);
                    if self.state == ConnState::Connected
                        && ui.add(crate::look::primary(ui, "New terminal")).on_hover_text("Ctrl+Shift+T").clicked()
                    {
                        self.open_terminal(shared, settings);
                    }
                });
            }
        }
    }

    fn dialogs_ui(&mut self, ui: &mut egui::Ui, shared: &Shared, settings: &Settings) {
        let checker = self.conn.clone().map(|c| (c, self.checker_sudo()));
        let backups = shared
            .transfer
            .read()
            .unwrap()
            .backup
            .then(|| edit::host_backup_dir(&shared.paths.backups_dir(), &self.profile.host, self.profile.port));
        self.sync.ui(ui.ctx(), &Who::of(&self.profile), self.fs.as_ref(), checker, backups, shared, self.id);
        if let Some((path, backup)) = self.backups_ui(ui.ctx()) {
            self.restore_backup(path, backup, shared);
        }
        self.reviews_ui(ui.ctx(), shared);
        self.close_ask_ui(ui.ctx(), shared, settings);
        self.not_opened_ui(ui.ctx(), shared, settings);
        match self.patch.ui(ui.ctx(), &Who::of(&self.profile), self.id) {
            Some(crate::patch_ui::PatchAction::Check { text, base, strip, sudo }) => {
                self.patch_check(text, base, strip, sudo, shared)
            }
            Some(crate::patch_ui::PatchAction::Apply) => self.patch_apply(shared, settings),
            None => {}
        }
        match self.find.ui(ui.ctx(), self.id) {
            Some(FindAction::Search { dir, name, contains, depth, sudo }) => {
                match commands::find(&dir, &name, &contains, depth, crate::find_ui::LIMIT) {
                    Ok(cmd) => self.run_find(cmd, sudo, shared),
                    Err(e) => self.find.done(Err(format!("{e:#}"))),
                }
            }
            Some(FindAction::Reveal(p)) => {
                self.reveal(&p, shared);
            }
            Some(FindAction::Open(p)) => self.open_file(p, false, shared, settings),
            None => {}
        }
    }

    /// "Replace files?" for the first transfer waiting for it.
    fn reviews_ui(&mut self, ctx: &egui::Context, shared: &Shared) {
        use crate::replace_ui::ReviewAction;
        let who = Who::of(&self.profile);
        let Some(r) = self.reviews.first_mut() else { return };
        let Some(action) = r.ui(ctx, &who, egui::Id::new(("replace-files", self.id, r.id))) else { return };
        match action {
            ReviewAction::Load(i, slot) => {
                let Some(fs) = self.fs.clone() else {
                    *slot.lock().unwrap() = Some(Err("not connected".into()));
                    return;
                };
                let (way, file) = (r.job.way, r.job.files[r.replaced[i].index].clone());
                let ctx = ctx.clone();
                shared.rt.spawn(async move {
                    let got = malasdoh_core::replace::texts(&fs, way, &file)
                        .await
                        .map(|t| {
                            let d = malasdoh_core::diff::diff(&t.old, &t.new, 3);
                            (t, d)
                        })
                        .map_err(|e| format!("{e:#}"));
                    *slot.lock().unwrap() = Some(got);
                    ctx.request_repaint();
                });
            }
            ReviewAction::Cancel => {
                let r = self.reviews.remove(0);
                self.browser.transfers.dropped(r.id);
            }
            ReviewAction::Go => {
                let r = self.reviews.remove(0);
                let (keep, drop) = r.choice();
                let (id, mut job) = (r.id, r.job);
                let fs = self.fs.clone();
                match fs {
                    Some(fs) if r.backup && !keep.is_empty() => {
                        let host_dir =
                            edit::host_backup_dir(&shared.paths.backups_dir(), &self.profile.host, self.profile.port);
                        let (events, sid) = (shared.events.clone(), self.id);
                        shared.rt.spawn(async move {
                            let b = malasdoh_core::replace::back_up(&fs, &job, &keep, &host_dir).await;
                            let mut drop = drop;
                            for (i, e) in &b.failed {
                                drop.push((
                                    *i,
                                    format!(
                                        "kept as it was: its copy on the server could not be backed up first ({e})"
                                    ),
                                ));
                            }
                            let saved = b
                                .saved
                                .iter()
                                .map(|(i, p)| (job.files[*i].remote.clone(), job.files[*i].local.clone(), p.clone()))
                                .collect();
                            malasdoh_core::replace::leave_out(&mut job, &drop);
                            let (too_big, failed) = (b.too_big.len(), b.failed.len());
                            events.session(sid, SessionMsg::JobReady { id, job, saved, too_big, failed });
                        });
                    }
                    _ => {
                        malasdoh_core::replace::leave_out(&mut job, &drop);
                        self.browser.transfers.planned(id, Ok(job));
                        self.run_job(id, shared);
                    }
                }
            }
        }
    }

    /// Server files a folder sync replaced (and backed up first) go into
    /// the change journal, like uploads.
    fn journal_synced(
        &self,
        report: &malasdoh_core::sync::SyncReport,
        local: &std::path::Path,
        remote: &str,
        shared: &Shared,
    ) {
        let failed: std::collections::HashSet<&str> = report.failed.iter().map(|(r, _)| r.as_str()).collect();
        let bases: Vec<_> = report
            .backups
            .iter()
            .filter(|(rel, ..)| !failed.contains(rel.as_str()))
            .map(|(rel, backup, upload)| {
                let path = sftp::join(remote, rel);
                let local = rel.split('/').fold(local.to_path_buf(), |p, c| p.join(c));
                let base = Self::journal_entry(&self.profile, &path, self.browser.root);
                (base, upload.then_some(local), backup.clone())
            })
            .collect();
        if bases.is_empty() {
            return;
        }
        let journal = Journal::new(shared.paths.journal_file());
        shared.rt.spawn_blocking(move || {
            for (base, local, backup) in bases {
                let entry = match local {
                    Some(local) => malasdoh_core::replace::journal_entry(base, &backup, &local),
                    None => malasdoh_core::replace::journal_deleted(base, &backup),
                };
                if let Err(e) = journal.append(&entry) {
                    tracing::warn!("could not write the change journal: {e:#}");
                }
            }
        });
    }

    /// Replaced server files that were backed up go into the change
    /// journal once their upload is done, with what changed for text.
    fn journal_uploads(&mut self, id: u64, job: &Job, ended: &Result<Ended, String>, shared: &Shared) {
        let Some(list) = self.upload_backups.remove(&id) else { return };
        if matches!(ended, Ok(Ended::Cancelled)) {
            return;
        }
        let done: std::collections::HashSet<&str> =
            job.files.iter().filter(|f| f.status == transfer::Status::Done).map(|f| f.remote.as_str()).collect();
        let (now, later): (Vec<_>, Vec<_>) = list.into_iter().partition(|(remote, ..)| done.contains(remote.as_str()));
        if !later.is_empty() {
            self.upload_backups.insert(id, later);
        }
        if now.is_empty() {
            return;
        }
        let journal = Journal::new(shared.paths.journal_file());
        let bases: Vec<_> = now
            .into_iter()
            .map(|(remote, local, backup)| {
                (Self::journal_entry(&self.profile, &remote, self.browser.root), local, backup)
            })
            .collect();
        shared.rt.spawn_blocking(move || {
            for (base, local, backup) in bases {
                let entry = malasdoh_core::replace::journal_entry(base, &backup, &local);
                if let Err(e) = journal.append(&entry) {
                    tracing::warn!("could not write the change journal: {e:#}");
                }
            }
        });
    }

    fn backups_ui(&mut self, ctx: &egui::Context) -> Option<(String, PathBuf)> {
        let (path, list) = self.backups_view.as_ref()?;
        let who = Who::of(&self.profile);
        let mut close = false;
        let mut restore = None;
        let mut compare = None;
        crate::dlg::modal(ctx, egui::Id::new(("backups", self.id)), |ui| {
            ui.set_max_width(crate::dlg::at_most(ui, 620.0));
            ui.heading(format!("Backups of {}", sftp::file_name(path)));
            who.line(ui);
            ui.monospace(path);
            ui.label(
                RichText::new(
                    "Kept on this computer each time MalasDoh saves the file: how it was just before. Restoring one \
                     opens it in the editor; nothing is written until you save.",
                )
                .weak(),
            );
            if list.is_empty() {
                ui.label("None yet.");
            }
            egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                egui::Grid::new("backup-list").num_columns(4).striped(true).show(ui, |ui| {
                    for b in list {
                        let when = edit::backup_time(b);
                        let age = when.map_or_else(
                            || b.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                            crate::dlg::ago,
                        );
                        ui.label(RichText::new(age).strong()).on_hover_text(b.display().to_string());
                        ui.label(RichText::new(when.map(journal::format_time).unwrap_or_default()).weak());
                        let size = std::fs::metadata(b).map(|m| sftp::human_size(m.len())).unwrap_or_default();
                        ui.label(RichText::new(size).weak());
                        ui.horizontal(|ui| {
                            if ui.small_button("Compare").on_hover_text("With the file on the server now").clicked() {
                                compare = Some(b.clone());
                            }
                            if ui
                                .small_button("Restore…")
                                .on_hover_text("Open it in the editor and review before saving")
                                .clicked()
                            {
                                restore = Some((path.clone(), b.clone()));
                            }
                            if ui.small_button("Copy path").clicked() {
                                ui.ctx().copy_text(b.display().to_string());
                            }
                        });
                        ui.end_row();
                    }
                });
            });
            if ui.button("Close").clicked() || crate::dlg::escape(ui) {
                close = true;
            }
        });
        if let Some(b) = compare {
            let current = Side::remote(self, path);
            self.compare = Some(CompareRequest::Pair(Side::Local(b), current));
            close = true;
        }
        if close || restore.is_some() {
            self.backups_view = None;
        }
        restore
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
