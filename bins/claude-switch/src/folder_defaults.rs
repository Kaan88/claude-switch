//! Folder launch defaults: editor and details block.

use std::path::Path;

use claude_switch_core::{App, folder_defaults, sessions::folder_key};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::keys::KeyName;
use mdshared_ui::overlay::{DIALOG_PAD, dialog_card, draw_dialog_button};

use crate::dialogs::{CANCEL, Dialog, Draw, OK};
use crate::state::{AppState, Target};

const PREVIOUS: u32 = 10;
const NEXT: u32 = 11;
pub const CLI: u32 = 30;
pub const DESKTOP: u32 = 31;
const CLEAR: u32 = 14;

/// A transcript's last owner as read, with the file's size and modification time then.
pub type OwnerRead = ((u64, Option<std::time::SystemTime>), Option<String>);

pub struct Editor {
    key: String,
    folder: String,
    accounts: Vec<(String, String)>,
    account: usize,
    app: App,
    saved: bool,
    desktop_missing: bool,
}

impl AppState {
    pub fn folder_open(&self, cwd: &Path, fallback: App) -> (&str, App) {
        folder_defaults::resolve(&self.marks, &self.config, cwd, fallback)
    }

    /// The account and app the plain Open resumes session `id` with: the account that owns it,
    /// when that is one of Switch's ([`Self::session_owner`]), else the folder's default; the app
    /// is the folder's (owner, 2026-12-11).
    pub fn session_open(&mut self, id: &str) -> Option<(String, App)> {
        let s = self.sessions.get(*self.by_id.get(id)?)?;
        let (cwd, last_app) = (s.cwd.clone(), s.last_app);
        let owner = self.session_owner(id);
        let (account, app) = self.folder_open(&cwd, last_app);
        Some((owner.unwrap_or_else(|| account.to_owned()), app))
    }

    /// The Switch account that owns session `id`: its transcript's last `session-owner`
    /// account, matched to an account by its `.claude.json` `oauthAccount.accountUuid`. `None`
    /// with no owner record, an owner that is none of Switch's accounts, or in the demo. The
    /// owner is read again only when the file changed.
    pub fn session_owner(&mut self, id: &str) -> Option<String> {
        if self.source.is_demo() {
            return None;
        }
        let file = self.sessions.get(*self.by_id.get(id)?)?.file.clone();
        let meta = std::fs::metadata(&file).ok()?;
        let stamp = (meta.len(), meta.modified().ok());
        let owner = match self.session_owners.get(&file) {
            Some((at, owner)) if *at == stamp => owner.clone(),
            _ => {
                let owner = crate::account_copy::last_owner(&file);
                self.session_owners.insert(file, (stamp, owner.clone()));
                owner
            }
        }?;
        self.config
            .accounts
            .iter()
            .find(|a| self.statuses.get(&a.slug).and_then(|s| s.account_uuid.as_deref()) == Some(owner.as_str()))
            .map(|a| a.slug.clone())
    }

    /// After session `id` (in `cwd`) started as `account` in `app`: the folder remembers both,
    /// except that the account that owns the session is not taken as the folder's account, which
    /// stays for new sessions and sessions with no owner. The app is remembered either way.
    pub fn remember_session_open(&mut self, id: &str, cwd: &Path, account: &str, app: App) {
        let account = if self.session_owner(id).as_deref() == Some(account) {
            self.folder_open(cwd, app).0.to_owned()
        } else {
            account.to_owned()
        };
        self.remember_folder_open(cwd, &account, app);
    }

    pub fn remember_folder_open(&mut self, cwd: &Path, account: &str, app: App) {
        self.set_folder_open(&folder_key(cwd), Some((account, app)));
    }

    fn set_folder_open(&mut self, key: &str, value: Option<(&str, App)>) {
        if key.is_empty() || self.marks.folder_default(key) == value {
            return;
        }
        let before = self.marks.clone();
        if self.marks.set_folder_default(key, value) && !self.save_marks() {
            self.marks = before;
        }
    }

    pub fn edit_folder_open(&mut self) {
        let Some(s) = self.selected_session().filter(|s| !s.cwd.as_os_str().is_empty()) else { return };
        let key = folder_key(&s.cwd);
        let (slug, app) = self.folder_open(&s.cwd, s.last_app);
        let accounts: Vec<_> = self.config.accounts.iter().map(|a| (a.slug.clone(), a.name.clone())).collect();
        let account = accounts.iter().position(|(a, _)| a == slug).unwrap_or(0);
        self.dialog = Some(Dialog::FolderOpen(Box::new(Editor {
            saved: self.marks.folder_default(&key).is_some(),
            key,
            folder: s.cwd.display().to_string(),
            accounts,
            account,
            app,
            desktop_missing: self.desktop_missing(),
        })));
    }
}

pub fn app_label(app: App) -> &'static str {
    if app == App::Cli { "the CLI" } else { "Desktop" }
}

pub fn draw_details(st: &mut AppState, p: &mut Painter, x: f32, y: f32, w: f32, cwd: &Path, fallback: App) -> f32 {
    if cwd.as_os_str().is_empty() {
        return y;
    }
    let pal = *st.pal();
    let (slug, app) = st.folder_open(cwd, fallback);
    let text = format!("Opens as {} in {}", st.account_name(slug), app_label(app));
    p.fill(Rect::new(x, y - 6.0, w, p.px()), pal.line);
    p.text(Face::Ui, 12.0, x, y + 16.0, &text, pal.muted, (w - 92.0).max(0.0));
    let r = Rect::new(x + w - 82.0, y + 2.0, 82.0, 28.0);
    let t = Target::FolderOpen;
    draw_dialog_button(p, &pal, r, "Change", false, st.hover == Some(t), st.pressed == Some(t));
    st.hits.push((r, t));
    y + 47.0
}

/// CLI and Desktop; Desktop greyed out, and not pressable, when `desktop_missing`.
pub fn draw_app(d: &mut Draw<'_>, p: &mut Painter, r: Rect, app: App, desktop_missing: bool) {
    let half = (r.w - 8.0) / 2.0;
    d.button(p, Rect::new(r.x, r.y, half, r.h), "CLI", app == App::Cli, CLI);
    let desktop = Rect::new(r.x + half + 8.0, r.y, half, r.h);
    if desktop_missing {
        mdshared_ui::overlay::draw_dialog_button_disabled(p, &d.pal, desktop, "Desktop · not installed", false);
    } else {
        d.button(p, desktop, "Desktop", app == App::Desktop, DESKTOP);
    }
}

impl Editor {
    pub fn draw(&self, d: &mut Draw<'_>, p: &mut Painter, window: Rect) {
        let card = dialog_card(440.0, 260.0, window.w, window.h);
        let footer = d.card(p, card);
        d.title(p, card, "Folder default");
        let x = card.x + DIALOG_PAD;
        let w = card.w - 2.0 * DIALOG_PAD;
        let y = card.y;
        p.text(Face::Ui, 12.0, x, y + 61.0, &self.folder, d.pal.muted, w);
        p.text(Face::Ui, 12.0, x, y + 92.0, "Account", d.pal.muted, 74.0);
        let r = Rect::new(x + 77.0, y + 76.0, w - 77.0, 32.0);
        p.frame(r, 5.0, d.pal.field, d.pal.line);
        if let Some((_, name)) = self.accounts.get(self.account) {
            p.text_center(Face::Semibold, 13.0, Rect::new(r.x + 38.0, r.y, r.w - 76.0, r.h), name, d.pal.text);
        }
        if self.accounts.len() > 1 {
            d.button(p, Rect::new(r.x + 2.0, r.y + 2.0, 34.0, 28.0), "‹", false, PREVIOUS);
            d.button(p, Rect::new(r.right() - 36.0, r.y + 2.0, 34.0, 28.0), "›", false, NEXT);
        }
        p.text(Face::Ui, 12.0, x, y + 135.0, "App", d.pal.muted, 74.0);
        draw_app(d, p, Rect::new(x + 77.0, y + 119.0, w - 77.0, 32.0), self.app, self.desktop_missing);
        p.text(Face::Ui, 12.0, x, y + 175.0, "Opening or starting a session updates this default.", d.pal.muted, w);
        let mut buttons = vec![("Save", true, OK), ("Cancel", false, CANCEL)];
        if self.saved {
            buttons.push(("Clear default", false, CLEAR));
        }
        d.footer(p, footer, &buttons);
    }

    pub fn key(&mut self, key: &KeyName) {
        match key {
            KeyName::Left => self.change(PREVIOUS),
            KeyName::Right => self.change(NEXT),
            KeyName::Up | KeyName::Down => self.change(if self.app == App::Cli { DESKTOP } else { CLI }),
            _ => {}
        }
    }

    fn change(&mut self, id: u32) {
        let n = self.accounts.len();
        match id {
            PREVIOUS if n > 1 => self.account = (self.account + n - 1) % n,
            NEXT if n > 1 => self.account = (self.account + 1) % n,
            CLI => self.app = App::Cli,
            DESKTOP if !self.desktop_missing => self.app = App::Desktop,
            _ => {}
        }
    }

    pub fn click(mut self: Box<Self>, st: &mut AppState, id: u32) {
        match id {
            OK => {
                if let Some((slug, _)) = self.accounts.get(self.account) {
                    st.set_folder_open(&self.key, Some((slug, self.app)));
                }
            }
            CLEAR => st.set_folder_open(&self.key, None),
            CANCEL => {}
            _ => {
                self.change(id);
                st.dialog = Some(Dialog::FolderOpen(self));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialogs::Pending;
    use crate::source::Source;
    use std::time::Instant;

    #[test]
    fn default_open_targets_remembered_account_and_app_and_refusals_do_not_save() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let now = Instant::now();
        let id = st.sessions[7].id.clone();
        let cwd = st.sessions[7].cwd.clone();
        st.remember_folder_open(&cwd, "work", App::Desktop);
        st.select(&id);
        st.command(now, crate::actions::OPEN_LAST, None);
        assert!(matches!(
            st.dialog.take(),
            Some(Dialog::Confirm { then: Pending::Open { id: target, account, app: App::Desktop }, .. })
                if target == id && account == "work"
        ));
        let running = st.sessions[0].clone();
        let before = st.folder_open(&running.cwd, App::Cli);
        let before = (before.0.to_owned(), before.1);
        st.open(now, &running.id, "work".into(), App::Desktop);
        assert_eq!(st.folder_open(&running.cwd, App::Cli), (before.0.as_str(), before.1));
    }

    /// The owner's case (2026-12-11): a session started as one account in a folder whose default
    /// is another resumes as the account that owns it; the folder keeps its default.
    #[test]
    fn open_resumes_as_the_account_that_owns_the_session_and_the_folder_keeps_its_default() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let scratch = crate::testing::Scratch::created("open-owner");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        st.source = Source::Real(roots);
        let id = st.sessions[7].id.clone();
        let i = st.by_id[&id];
        let (cwd, file) = (st.sessions[i].cwd.clone(), scratch.join(format!("{id}.jsonl")));
        st.sessions[i].file = file.clone();
        st.remember_folder_open(&cwd, "main", App::Cli);
        let uuid = |u: &str| claude_switch_core::AccountStatus { account_uuid: Some(u.into()), ..Default::default() };
        st.statuses = [("main".to_owned(), uuid("u-main")), ("work".to_owned(), uuid("u-work"))].into();
        let write = |owners: &[&str]| {
            let mut text = String::from("{\"type\":\"user\",\"uuid\":\"u1\"}\n");
            for o in owners {
                text += &format!("{{\"type\":\"session-owner\",\"accountUuid\":\"{o}\"}}\n");
            }
            std::fs::write(&file, text).unwrap();
        };
        write(&["u-main", "u-work"]);
        assert_eq!(st.session_owner(&id).as_deref(), Some("work"), "the last record, matched by accountUuid");
        assert_eq!(st.session_open(&id), Some(("work".into(), App::Cli)), "the folder's app");
        st.remember_session_open(&id, &cwd, "work", App::Desktop);
        assert_eq!(st.folder_open(&cwd, App::Cli), ("main", App::Desktop), "the folder keeps its account");
        st.remember_session_open(&id, &cwd, "main", App::Cli);
        assert_eq!(st.folder_open(&cwd, App::Cli), ("main", App::Cli));
        // Read again once the file changes: an owner that is none of Switch's, then no owner.
        write(&["u-work", "u-elsewhere"]);
        assert_eq!(st.session_owner(&id), None);
        assert_eq!(st.session_open(&id), Some(("main".into(), App::Cli)), "the folder's default");
        write(&[]);
        assert_eq!(st.session_open(&id), Some(("main".into(), App::Cli)));
        // An account that is not logged in has no accountUuid to match.
        write(&["u-work"]);
        st.statuses.remove("work");
        assert_eq!(st.session_open(&id), Some(("main".into(), App::Cli)));
    }
}
