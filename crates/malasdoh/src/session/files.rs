//! The server's file list: going places, and what is done with files there.

use super::*;

impl Session {
    pub fn navigate(&mut self, path: String, shared: &Shared) {
        self.moving = path != self.browser.path;
        self.list(path, shared);
    }

    pub(super) fn list(&mut self, path: String, shared: &Shared) {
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

    pub(super) fn refresh(&mut self, shared: &Shared) {
        // Not while going elsewhere: that would bring the old folder back.
        if !self.browser.path.is_empty() && !self.moving {
            self.list(self.browser.path.clone(), shared);
        }
    }

    /// Run a shell command for a file operation, report how it went, and
    /// refresh the listing.
    /// `what` completes "Could not …" when it fails.
    pub(super) fn run_op(&mut self, cmd: String, what: &'static str, done: String, sudo: bool, shared: &Shared) {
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

    pub(super) fn run_find(&mut self, cmd: String, sudo: bool, shared: &Shared) {
        let Some(access) = self.access_for(sudo, AfterSudo::Find(cmd.clone()), shared) else { return };
        let Some(io) = self.io(access) else {
            return self.find.done(Err("Not connected".into()));
        };
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = match io.run(&cmd).await {
                Ok(out) if out.success() => {
                    let found = String::from_utf8_lossy(&out.stdout).lines().map(String::from).collect();
                    Ok((found, commands::find_limits(&out.stderr_text())))
                }
                Ok(out) => Err(out.stderr_text()),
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
            // Read as it comes, and handed over as it is shown: a log that
            // grows faster loses its middle, not the app's memory.
            let room = Arc::new(tokio::sync::Semaphore::new(OUTPUT_WAITING));
            let mut waiting = crate::logview::Waiting::default();
            loop {
                let size = waiting.next_len(OUTPUT_WAITING) as u32;
                tokio::select! {
                    permit = room.clone().acquire_many_owned(size), if size > 0 => {
                        let data = waiting.take(size as usize);
                        events.session(session, SessionMsg::LogData { id, data, room: permit.ok() });
                    }
                    ev = stream.events.recv() => match ev {
                        Some(ssh::StreamEvent::Stdout(data)) => waiting.push(data),
                        Some(ssh::StreamEvent::Stderr(e)) => stderr.extend_from_slice(&e),
                        ev @ (Some(ssh::StreamEvent::Exited(_)) | None) => {
                            let status = match ev { Some(ssh::StreamEvent::Exited(s)) => s, _ => None };
                            let err = String::from_utf8_lossy(&stderr).trim().to_string();
                            let why = match status {
                                _ if !err.is_empty() => err,
                                Some(s) => format!("Stopped (exit status {s})"),
                                None => "Stopped".into(),
                            };
                            let data = waiting.take(usize::MAX);
                            events.session(session, SessionMsg::LogData { id, data, room: None });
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

    pub(super) fn fs_op<F, Fut>(&self, shared: &Shared, done: String, f: F)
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
            A::Chmod { files, dirs, modes, recursive } => {
                let what = match files.iter().chain(&dirs).collect::<Vec<_>>().as_slice() {
                    [one] => one.to_string(),
                    all => count(all.len(), "item"),
                };
                let said: Vec<String> = [("files", modes[0]), ("folders", modes[1])]
                    .into_iter()
                    .filter_map(|(of, m)| m.map(|m| format!("{m:03o} for {of}")))
                    .collect();
                if recursive {
                    let cmd = commands::chmod_all(&files, &dirs, modes);
                    let done = format!("Permissions of {what} and all inside set: {}", said.join(", "));
                    let sudo = self.browser.root;
                    return self.run_op(cmd, "Setting permissions", done, sudo, shared);
                }
                let done = format!("Permissions of {what} set: {}", said.join(", "));
                self.fs_op(shared, done, move |fs| async move {
                    let [f, d] = modes;
                    let each = files.into_iter().map(|p| (p, f)).chain(dirs.into_iter().map(|p| (p, d)));
                    let (mut failed, mut n) = (Vec::new(), 0);
                    for (path, mode) in each.filter_map(|(p, m)| Some((p, m?))) {
                        n += 1;
                        if let Err(e) = fs.chmod(&path, mode).await {
                            failed.push(format!("{path}: {e:#}"));
                        }
                    }
                    if !failed.is_empty() {
                        anyhow::bail!("Not set on {} of {n}:\n{}", failed.len(), failed.join("\n"));
                    }
                    Ok(())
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
                let root = self.profile.backup_dir(&shared.paths.backups_dir());
                let list = edit::list_local_backups(&root, &path);
                self.backups_view = Some((path, list));
            }
        }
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
}
