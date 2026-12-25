//! What the WireGuard window asks of the app: storing configurations, with
//! their private keys in the keychain.

use malasdoh_core::proxy::Proxy;
use malasdoh_core::secrets::SecretKey;

use malasdoh_core::wireguard::{self, Edited, TestStep, WgConfig};

use super::App;
use crate::wireguard_ui::{TestSlot, WgAction};

impl App {
    pub(super) fn wireguard_actions(&mut self, ctx: &egui::Context, actions: Vec<WgAction>) {
        if actions.is_empty() {
            return;
        }
        let mut changed_store = false;
        for a in actions {
            if !matches!(a, WgAction::Test(..)) {
                changed_store = true;
            }
            match a {
                WgAction::Add(mut entry, key, full) => {
                    let msg = match self.shared.secrets.set(&SecretKey::WireGuardKey(entry.id), &key) {
                        Ok(()) => format!(
                            "Imported \"{}\". Its private key is in the system keychain, not in MalasDoh's files.",
                            entry.name
                        ),
                        Err(e) => {
                            // No keychain (some Linux setups): keep the key with
                            // the configuration, in the owner-only settings file.
                            entry.config = full;
                            entry.key_in_file = true;
                            format!(
                                "Imported \"{}\". This computer has no keychain ({e}), so its private key is kept in \
                                 MalasDoh's settings file, readable only by you.",
                                entry.name
                            )
                        }
                    };
                    self.wg_win.tell(msg);
                    self.wg_win.imported(entry.id, entry.name.clone());
                    let id = entry.id;
                    self.wg_store.tunnels.push(entry);
                    // A bad configuration shows up before any connection uses it.
                    self.start_wg_test(ctx, id, None);
                }
                WgAction::Rename(id, name) => {
                    if let Some(t) = self.wg_store.tunnels.iter_mut().find(|t| t.id == id) {
                        t.name = name.clone();
                    }
                    // Connections show the tunnel's name.
                    let mut changed = false;
                    for p in &mut self.profiles.profiles {
                        if let Proxy::WireGuard { tunnel, name: n } = &mut p.proxy
                            && *tunnel == id
                        {
                            *n = name.clone();
                            changed = true;
                        }
                    }
                    if changed {
                        self.save_profiles();
                    }
                }
                WgAction::Edit(id, edited) => self.wireguard_edit(ctx, id, edited),
                WgAction::Test(id, target) => {
                    self.start_wg_test(ctx, id, target);
                    continue;
                }
                WgAction::Remove(id) => {
                    self.wg_store.tunnels.retain(|t| t.id != id);
                    self.shared.secrets.delete(&SecretKey::WireGuardKey(id));
                }
            }
        }
        if !changed_store {
            return;
        }
        if let Err(e) = self.wg_store.save() {
            self.notify(format!("Could not save the WireGuard configurations: {e:#}"), true);
        }
        *self.shared.wireguard.write().unwrap() = self.wg_store.configs();
    }
}

impl App {
    /// Tests a stored configuration in the background; the window shows
    /// the steps as they end.
    fn start_wg_test(&mut self, ctx: &egui::Context, id: uuid::Uuid, target: Option<(String, u16)>) {
        let Some(entry) = self.wg_store.tunnels.iter().find(|t| t.id == id) else { return };
        let text = entry.config.clone();
        let slot: TestSlot = Default::default();
        self.wg_win.testing(id, slot.clone());
        let secrets = self.shared.secrets.clone();
        let ctx = ctx.clone();
        self.shared.rt.spawn(async move {
            let key = if WgConfig::private_key_text(&text).is_some() {
                None
            } else {
                tokio::task::spawn_blocking(move || secrets.get(&SecretKey::WireGuardKey(id))).await.ok().flatten()
            };
            let steps = match WgConfig::from_stored(&text, key.as_deref()) {
                Ok(config) => wireguard::test(&config, target.as_ref().map(|(h, p)| (h.as_str(), *p))).await,
                Err(e) => vec![TestStep { what: "Configuration".into(), ok: Some(false), detail: format!("{e:#}") }],
            };
            *slot.lock().unwrap() = Some(steps);
            ctx.request_repaint();
        });
    }
}

impl App {
    /// Right-click on a group: every connection in it through a WireGuard
    /// tunnel, or (`Proxy::None`) those using WireGuard back to direct.
    /// Asks first when connections would lose the proxy they have.
    pub(super) fn set_group_proxy(&mut self, group: &str, proxy: Proxy) {
        let plan = plan_group(&self.profiles.profiles, group, &proxy);
        if plan.replaced.is_empty() {
            self.apply_group_proxy(proxy, plan);
        } else {
            self.group_proxy = Some((group.into(), proxy, plan));
        }
    }

    pub(super) fn group_proxy_ui(&mut self, ctx: &egui::Context) {
        let Some((group, proxy, plan)) = &self.group_proxy else { return };
        let mut answer = None;
        egui::Modal::new(egui::Id::new("group-proxy")).show(ctx, |ui| {
            crate::dlg::fit_modal(ui);
            ui.set_max_width(crate::dlg::at_most(ui, 480.0));
            ui.heading(format!("Use {} for all of {group}?", proxy.label()));
            ui.label(format!("{} will change.", crate::dlg::count(plan.change.len(), "connection")));
            ui.label("These lose the proxy they are set to use now:");
            for x in plan.replaced.iter().take(8) {
                ui.label(format!("  • {x}"));
            }
            if plan.replaced.len() > 8 {
                ui.label(format!("  and {} more", plan.replaced.len() - 8));
            }
            ui.horizontal(|ui| {
                if ui.button("Change them all").clicked() {
                    answer = Some(true);
                }
                if ui.button("Cancel").on_hover_text("Esc").clicked() || crate::dlg::escape(ui) {
                    answer = Some(false);
                }
            });
        });
        if let Some(yes) = answer
            && let Some((_, proxy, plan)) = self.group_proxy.take()
            && yes
        {
            self.apply_group_proxy(proxy, plan);
        }
    }

    fn apply_group_proxy(&mut self, proxy: Proxy, plan: GroupPlan) {
        for p in &mut self.profiles.profiles {
            if plan.change.contains(&p.id) {
                p.proxy = proxy.clone();
            }
        }
        let changed = crate::dlg::count(plan.change.len(), "connection");
        if !plan.change.is_empty() {
            self.save_profiles();
        }
        let mut msg = match &proxy {
            Proxy::None => format!("{changed} back to direct."),
            p => format!("{changed} set to use {}.", p.label()),
        };
        if !plan.skipped.is_empty() {
            msg.push_str(&format!(
                " Skipped (they start at a jump host or Teleport): {}.",
                crate::dlg::some_of(&plan.skipped, 8)
            ));
        }
        if !plan.change.is_empty() {
            msg.push_str(" Open ones change when they reconnect.");
        }
        self.notify(msg, false);
    }
}

/// What "for all" would do to a group.
#[derive(Debug, Default, PartialEq)]
pub(super) struct GroupPlan {
    change: Vec<malasdoh_core::profile::ProfileId>,
    /// "web-1 (SOCKS proxy …)": those that have another proxy now.
    replaced: Vec<String>,
    /// Connections that start with a jump host, or log in with Teleport,
    /// are left as they are: their first hop decides how they are reached.
    skipped: Vec<String>,
}

fn plan_group(profiles: &[malasdoh_core::profile::Profile], group: &str, proxy: &Proxy) -> GroupPlan {
    let mut plan = GroupPlan::default();
    for p in profiles.iter().filter(|p| p.group.trim() == group) {
        let wg = matches!(p.proxy, Proxy::WireGuard { .. });
        if proxy.is_none() && !wg {
            continue;
        }
        if p.jump.is_some() || p.teleport.is_some() || p.rdp.as_ref().is_some_and(|r| r.via.is_some()) {
            if !proxy.is_none() {
                plan.skipped.push(p.display_name());
            }
            continue;
        }
        if p.proxy != *proxy {
            if !wg && !p.proxy.is_none() {
                plan.replaced.push(format!("{} ({})", p.display_name(), p.proxy.label()));
            }
            plan.change.push(p.id);
        }
    }
    plan
}

impl App {
    /// Stores an edited configuration under the same id, so the
    /// connections using it keep using it, and tests it.
    fn wireguard_edit(&mut self, ctx: &egui::Context, id: uuid::Uuid, edited: Edited) {
        let Some(entry) = self.wg_store.tunnels.iter_mut().find(|t| t.id == id) else { return };
        let mut note = String::new();
        let stored = match edited.new_key {
            // The keychain still has it; or the old text did.
            None if !entry.key_in_file => Ok(edited.config),
            None => match WgConfig::private_key_text(&entry.config) {
                Some(k) => WgConfig::with_private_key(&edited.config, &k),
                None => Err(anyhow::anyhow!("its saved private key is missing; paste it on the PrivateKey line")),
            },
            Some(k) => match self.shared.secrets.set(&SecretKey::WireGuardKey(id), &k) {
                Ok(()) => {
                    note = " The new private key is in the system keychain.".into();
                    entry.key_in_file = false;
                    Ok(edited.config)
                }
                Err(e) => {
                    // An old key there must not outlive this one.
                    self.shared.secrets.delete(&SecretKey::WireGuardKey(id));
                    note = format!(" No keychain ({e}): the new private key is kept in MalasDoh's settings file.");
                    entry.key_in_file = true;
                    WgConfig::with_private_key(&edited.config, &k)
                }
            },
        };
        match stored {
            Ok(text) => {
                entry.config = text;
                let name = entry.name.clone();
                let open = wireguard::running().iter().any(|(t, _)| *t == id);
                self.wg_win.tell(format!(
                    "Saved \"{name}\".{note}{}",
                    if open { " Connections open through it keep the old settings until they reconnect." } else { "" }
                ));
                self.start_wg_test(ctx, id, None);
            }
            Err(e) => self.wg_win.tell(format!("Not saved: {e:#}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use malasdoh_core::profile::Profile;

    #[test]
    fn a_group_change_says_whose_proxy_is_replaced() {
        let p = |name: &str, group: &str, proxy: Proxy| Profile {
            name: name.into(),
            host: name.into(),
            group: group.into(),
            proxy,
            ..Default::default()
        };
        let wg = |n: u128| Proxy::WireGuard { tunnel: uuid::Uuid::from_u128(n), name: format!("t{n}") };
        let socks = Proxy::Socks5 { host: "p".into(), port: 1080, user: String::new() };
        let mut behind = p("behind", "Prod", Proxy::None);
        behind.jump = Some(malasdoh_core::profile::ProfileId(uuid::Uuid::from_u128(9)));
        let all = vec![
            p("plain", "Prod", Proxy::None),
            p("socks", "Prod", socks),
            p("same", "Prod", wg(1)),
            p("old", "Prod", wg(2)),
            p("other", "Lab", Proxy::None),
            behind,
        ];
        let plan = plan_group(&all, "Prod", &wg(1));
        assert_eq!(plan.change, [all[0].id, all[1].id, all[3].id]);
        assert_eq!(plan.replaced.len(), 1);
        assert!(plan.replaced[0].starts_with("socks ("));
        assert_eq!(plan.skipped, ["behind"]);
        // Back to direct: only those using WireGuard, and nothing to ask.
        let plan = plan_group(&all, "Prod", &Proxy::None);
        assert_eq!(plan.change, [all[2].id, all[3].id]);
        assert!(plan.replaced.is_empty() && plan.skipped.is_empty());
    }
}
