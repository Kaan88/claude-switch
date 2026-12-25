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

/// Result of checking live account identities for an automatic session launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveOpen {
    /// Resolved cleanly: `(account, app, by_owner)`.
    Ready(String, App, bool),
    /// No account matched the session's owner and at least one account had a changed
    /// `.claude.json` larger than the window thread's read cap: ask before falling back.
    Unverified { fallback: String, app: App, accounts: Vec<String> },
    /// Every account was verified, and none is signed in to the session's `owner_uuid`.
    UnknownOwner { fallback: String, app: App, owner_uuid: String },
}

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

    /// The account and app the plain Open resumes session `id` with, using what the last scan
    /// cached (no disk reads: safe on the window thread).
    pub fn session_open(&self, id: &str) -> Option<(String, App)> {
        let s = self.sessions.get(*self.by_id.get(id)?)?;
        let owner = self.session_owner(id);
        let (account, app) = self.folder_open(&s.cwd, s.last_app);
        Some((owner.unwrap_or_else(|| account.to_owned()), app))
    }

    /// The live account choice from current worker results. A profile that could not be verified
    /// cannot turn a plain Open into a silent fallback.
    pub fn session_open_live(&self, id: &str) -> Option<LiveOpen> {
        let s = self.sessions.get(*self.by_id.get(id)?)?;
        let (default_account, app) = self.folder_open(&s.cwd, s.last_app);
        if self.source.is_demo() {
            return Some(LiveOpen::Ready(default_account.to_owned(), app, false));
        }
        let Some(owner) = s.owner_uuid.as_deref() else {
            return Some(LiveOpen::Ready(default_account.to_owned(), app, false));
        };
        let mut unverified = Vec::new();
        for a in &self.config.accounts {
            match self.profile_login(a) {
                Ok((_, claude_switch_core::accounts::LiveUuid::Known(Some(uuid)))) if uuid == owner => {
                    return Some(LiveOpen::Ready(a.slug.clone(), app, true));
                }
                Err(_) | Ok((_, claude_switch_core::accounts::LiveUuid::Unknown)) => unverified.push(a.name.clone()),
                Ok(_) => {}
            }
        }
        if !unverified.is_empty() {
            return Some(LiveOpen::Unverified { fallback: default_account.to_owned(), app, accounts: unverified });
        }
        Some(LiveOpen::UnknownOwner { fallback: default_account.to_owned(), app, owner_uuid: owner.to_owned() })
    }

    /// The Switch account that owns session `id`, matched from the scan's cached `owner_uuid` and
    /// `statuses` (no disk reads). `None` with no owner record, an unknown owner, or in the demo.
    pub fn session_owner(&self, id: &str) -> Option<String> {
        if self.source.is_demo() {
            return None;
        }
        let owner = self.sessions.get(*self.by_id.get(id)?)?.owner_uuid.as_deref()?;
        self.config
            .accounts
            .iter()
            .find(|a| self.statuses.get(&a.slug).and_then(|s| s.account_uuid.as_deref()) == Some(owner))
            .map(|a| a.slug.clone())
    }

    /// After a session in `cwd` started as `account` in `app`: remembers both, except when
    /// `by_owner` is true (plain Open or Open a copy switched to the session's owner on its own),
    /// which keeps any existing saved folder account (or leaves the account preference absent) and
    /// remembers only the app. Explicit choices ("Open as…", "Open in CLI/Desktop") pass
    /// `by_owner: false` and remember both as before.
    pub fn remember_open(&mut self, cwd: &Path, account: &str, app: App, by_owner: bool) {
        let key = folder_key(cwd);
        let saved_account = if by_owner {
            self.marks.folder_default(&key).map(|(a, _)| a.to_owned())
        } else {
            Some(account.to_owned())
        };
        self.set_folder_open_parts(&key, Some((saved_account.as_deref(), app)));
    }

    pub fn remember_folder_open(&mut self, cwd: &Path, account: &str, app: App) {
        self.set_folder_open(&folder_key(cwd), Some((account, app)));
    }

    fn set_folder_open(&mut self, key: &str, value: Option<(&str, App)>) {
        self.set_folder_open_parts(key, value.map(|(account, app)| (Some(account), app)));
    }

    pub(crate) fn set_folder_open_parts(&mut self, key: &str, value: Option<(Option<&str>, App)>) {
        if key.is_empty() || self.marks.folder_default_parts(key) == value {
            return;
        }
        let before = self.marks.clone();
        if self.marks.set_folder_default_parts(key, value) && !self.save_marks() {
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
            saved: self.marks.folder_default_parts(&key).is_some(),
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
    d.choice(p, Rect::new(r.x, r.y, half, r.h), "CLI", app == App::Cli, CLI);
    let desktop = Rect::new(r.x + half + 8.0, r.y, half, r.h);
    if desktop_missing {
        mdshared_ui::overlay::draw_dialog_button_disabled(p, &d.pal, desktop, "Desktop · not installed", false);
    } else {
        d.choice(p, desktop, "Desktop", app == App::Desktop, DESKTOP);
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
            Some(Dialog::Confirm { then: Pending::Open { id: target, account, app: App::Desktop, .. }, .. })
                if target == id && account == "work"
        ));
        let running = st.sessions[0].clone();
        let before = st.folder_open(&running.cwd, App::Cli);
        let before = (before.0.to_owned(), before.1);
        st.open(now, &running.id, "work".into(), App::Desktop);
        assert_eq!(st.folder_open(&running.cwd, App::Cli), (before.0.as_str(), before.1));
    }

    /// Sets up a real-backed `AppState` in `scratch` with `main` (`u-main`) and `work` (`u-work`)
    /// signed in on disk, and one scanned session owned by `owner_uuid` (if `Some`).
    fn real_owner_app(tag: &str, owner_uuid: Option<&str>) -> (AppState, crate::testing::Scratch, String) {
        let scratch = crate::testing::Scratch::created(tag);
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let cwd = scratch.join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
        claude_switch_core::accounts::add_sharing(&roots, &mut st.config, "Work", false).unwrap();
        let sign_in = |account: &claude_switch_core::Account, uuid: &str| {
            std::fs::create_dir_all(&account.cli_dir).unwrap();
            std::fs::write(account.cli_dir.join(".credentials.json"), "{}").unwrap();
            let claude_json = claude_switch_core::accounts::claude_json(&roots, account);
            std::fs::create_dir_all(claude_json.parent().unwrap()).unwrap();
            std::fs::write(claude_json, format!(r#"{{"oauthAccount":{{"accountUuid":"{uuid}"}}}}"#)).unwrap();
        };
        sign_in(&st.config.accounts[0], "u-main");
        sign_in(&st.config.accounts[1], "u-work");
        let id = "11111111-2222-4333-8444-555555555555";
        let file = roots.primary_cli_dir().join("projects").join("project").join(format!("{id}.jsonl"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut text = format!(
            "{}\n",
            serde_json::json!({
                "type": "user",
                "cwd": cwd.to_string_lossy(),
                "entrypoint": "cli",
                "message": {"role": "user", "content": "hello"}
            })
        );
        if let Some(u) = owner_uuid {
            text += &format!("{{\"type\":\"session-owner\",\"accountUuid\":\"{u}\"}}\n");
        }
        std::fs::write(&file, text).unwrap();
        let mut cache = claude_switch_core::sessions::ScanCache::default();
        let scan = st.source.scan(&st.config, &mut cache);
        st.apply_scan(scan);
        st.select(id);
        (st, scratch, id.to_owned())
    }

    #[test]
    fn open_as_346_wrapped_notices_need_a_foreign_owner_and_cancel_sends_nothing() {
        use crate::dialogs::{self, Dialog};
        for (chat, text) in [
            (true, "This session belongs to another account. Send a message to see your options."),
            (
                false,
                "This session belongs to another account, so nothing was sent. Send a message to choose which account to use.",
            ),
        ] {
            let (mut st, _scratch, id) = real_owner_app("notice346", Some("u-main"));
            st.refresh_launch_profiles_for_test();
            let session = &st.sessions[st.by_id[&id]];
            let file = session.file.clone();
            let original = std::fs::read(&file).unwrap();
            let mut pane = st.new_session_pane(crate::view::model::Source::File(file.clone()), session.cwd.clone());
            pane.restore_chat_layout(chat);
            let mut term = crate::term::Term::empty((45, 12));
            term.screen.feed(format!("Claude Code v2.1.346\r\n{text}\r\n> ").as_bytes());
            let tab = st.tabs.open(
                crate::tabs::NewTab {
                    label: "Conversation".into(),
                    color: [0; 3],
                    session: Some(id.clone()),
                    account: Some("work".into()),
                },
                term,
            );
            let approval = st.resume_approval(&id, "work", None);
            let t = st.tabs.get_mut(tab).unwrap();
            t.pane = Some(pane);
            t.resume_approval = Some(approval);
            let i = st.by_id[&id];
            st.sessions[i].owner_uuid = Some("u-work".into());
            assert!(!st.offer_noticed_copy(), "a quoted notice cannot change accounts");
            st.sessions[i].owner_uuid = Some("u-main".into());
            assert!(st.offer_noticed_copy());
            assert!(matches!(&st.dialog, Some(Dialog::Confirm { then: Pending::AccountCopy(_), text, .. })
                if text.contains("Main") && text.contains("Work")));
            dialogs::click(&mut st, Instant::now(), dialogs::CANCEL, 0.0);
            assert!(!st.offer_noticed_copy());
            assert!(
                st.dialog.is_none()
                    && st.tabs.shown().unwrap().resume_approval.as_ref().unwrap().account_copy.is_none()
            );
            assert_eq!(std::fs::read(file).unwrap(), original);
        }
    }

    #[test]
    fn open_as_346_json_forks_without_a_prompt_and_adopts_the_verified_copy() {
        use crate::dialogs::{self, Dialog};
        use claude_switch_stream::wire::{Outgoing, Request};
        let (mut st, _scratch, id) = real_owner_app("open-as346", Some("u-work"));
        // No published compatibility list in this fixture. Keep the reported 2.1.346 process.
        st.config.updates.claude_code = false;
        st.refresh_launch_profiles_for_test();
        let i = st.by_id[&id];
        let file = st.sessions[i].file.clone();
        let original = std::fs::read_to_string(&file)
            .unwrap()
            .replace("\"type\":\"user\"", "\"type\":\"user\",\"uuid\":\"last\",\"parentUuid\":null");
        std::fs::write(&file, &original).unwrap();
        st.toggle_pin(i);
        let title = st.title_of(&st.sessions[i]).to_owned();
        st.config.embedded_terminal = true;
        st.config.chat.trust(&st.sessions[i].cwd);
        let fake = std::sync::Arc::new(claude_switch_stream::fake::Fake::new());
        st.streams.fake = Some(fake.clone());
        let now = Instant::now();
        st.open_json(now, &id, "main".into());
        st.settle_profile_jobs(now);
        assert!(matches!(&st.dialog, Some(Dialog::Confirm { then: Pending::AccountCopy(_), .. })));
        assert!(st.tabs.is_empty() && st.streams.spawned.is_none());
        dialogs::click(&mut st, now, dialogs::OK, 0.0);
        st.settle_profile_jobs(now);
        let spawn = st
            .streams
            .spawned
            .as_ref()
            .unwrap_or_else(|| panic!("expected fake fork: {:?}", st.info.as_ref().map(|info| info.message())));
        let copy = st.tabs.shown().unwrap().session.clone().unwrap();
        assert_ne!(id, copy);
        assert!(spawn.args.windows(5).any(|args| args == ["--resume", &id, "--fork-session", "--session-id", &copy]));
        assert!(!spawn.args.iter().any(|a| a == "--"));
        st.drain_stream_tabs(now);
        let sent = fake.take_sent();
        let [Outgoing::Request { request_id, body: Request::Initialize }] = &sent[..] else {
            panic!("only initialize")
        };
        fake.push(&serde_json::json!({"type":"control_response","response":{"subtype":"success","request_id":request_id,"response":{"claude_code_version":"2.1.346"}}}).to_string());
        st.drain_stream_tabs(now);
        assert!(!fake.take_sent().iter().any(|o| matches!(o, Outgoing::Say { .. })));
        assert!(!st.adopt_account_copies());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
        let dest = file.with_file_name(format!("{copy}.jsonl"));
        let fork = serde_json::json!({"type":"derived-from","sessionId":copy,"sessions":[{"via":"fork","id":id}]});
        let copied =
            original.replace("u-work", "u-main").replace("\"uuid\":", &format!("\"sessionId\":\"{copy}\",\"uuid\":"));
        std::fs::write(&dest, format!("{fork}\n{copied}")).unwrap();
        let mut new = st.sessions[i].clone();
        new.file = dest;
        new.id = copy.clone();
        new.owner_uuid = Some("u-main".into());
        st.by_id.insert(copy.clone(), st.sessions.len());
        st.sessions.push(new);
        st.running_ids.insert(id.clone());
        let t = st.tabs.shown().unwrap();
        assert!(t.term.running() && t.resume_approval.as_ref().unwrap().account_copy.is_some());
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while !st.adopt_account_copies() {
            assert!(Instant::now() < deadline && !st.compact.copy_checks.is_empty());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(st.marks.handed_over_to(&id), Some(copy.as_str()));
        assert_eq!(st.marks.name(&copy), Some(title.as_str()));
        assert!(st.marks.pinned(&copy));
        assert_eq!(std::fs::read_to_string(file).unwrap(), original, "open original is kept");
    }

    #[test]
    fn open_as_346_owner_button_resumes_the_original_without_a_fork() {
        use crate::dialogs;
        let (mut st, _scratch, id) = real_owner_app("open-owner346", Some("u-main"));
        st.config.embedded_terminal = true;
        st.config.chat.trust(&st.sessions[st.by_id[&id]].cwd);
        st.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        let now = Instant::now();
        st.open_json(now, &id, "work".into());
        st.settle_profile_jobs(now);
        dialogs::click(&mut st, now, dialogs::OPEN_OWNER, 0.0);
        st.settle_profile_jobs(now);
        let spawn = st.streams.spawned.as_ref().expect("resume with the original login");
        assert!(spawn.args.windows(2).any(|args| args == ["--resume", &id]));
        assert!(!spawn.args.iter().any(|arg| arg == "--fork-session"));
        assert_eq!(st.tabs.shown().unwrap().account.as_deref(), Some("main"));
        assert!(st.tabs.shown().unwrap().resume_approval.as_ref().unwrap().account_copy.is_none());
    }

    #[test]
    fn open_as_346_desktop_offers_cli_copy_and_rechecks_the_chosen_login() {
        use crate::dialogs::{self, Dialog};
        let (mut st, _scratch, id) = real_owner_app("desktop346", Some("u-main"));
        let now = Instant::now();
        st.open_now(now, &id, "work", App::Desktop, false, false);
        st.settle_profile_jobs(now);
        let Some(Dialog::Confirm { then, ok, text, .. }) = &st.dialog else { panic!("expected account card") };
        assert!(text.contains("Desktop") && ok.contains("CLI"));
        assert!(dialogs::confirm_buttons(ok, then).contains(&("Open as Main", false, dialogs::OPEN_OWNER)));
        let profile = claude_switch_core::accounts::claude_json(st.source.roots().unwrap(), &st.config.accounts[1]);
        std::fs::write(profile, r#"{"oauthAccount":{"accountUuid":"u-replaced"}}"#).unwrap();
        dialogs::click(&mut st, now, dialogs::OK, 0.0);
        st.settle_profile_jobs(now);
        assert!(st.info.as_ref().unwrap().message().contains("approved login"));
        assert!(st.tabs.is_empty() && st.compact.copy_checks.is_empty());
    }

    /// The owner's case (2026-12-11) and Finding 1: the owner comes from the background scan
    /// cached on `Session`, never by reading the transcript on the window thread.
    #[test]
    fn open_resumes_as_the_account_that_owns_the_session_without_reading_transcript_on_ui_thread() {
        let (mut st, scratch, id) = real_owner_app("open-owner", Some("u-work"));
        let i = st.by_id[&id];
        let cwd = st.sessions[i].cwd.clone();
        st.remember_folder_open(&cwd, "main", App::Cli);
        // Remove the transcript file path from disk: UI lookup must use the scan's cached owner.
        st.sessions[i].file = scratch.join("deleted-after-scan.jsonl");
        assert_eq!(st.session_owner(&id).as_deref(), Some("work"));
        assert_eq!(st.session_open(&id), Some(("work".into(), App::Cli)), "the folder's app");
        st.remember_open(&cwd, "work", App::Desktop, true);
        assert_eq!(st.folder_open(&cwd, App::Cli), ("main", App::Desktop), "automatic owner keeps folder account");
        st.remember_open(&cwd, "main", App::Cli, false);
        assert_eq!(st.folder_open(&cwd, App::Cli), ("main", App::Cli));
        // Unknown owner or no owner falls back to the folder's default.
        st.sessions[i].owner_uuid = Some("u-elsewhere".into());
        assert_eq!(st.session_owner(&id), None);
        assert_eq!(st.session_open(&id), Some(("main".into(), App::Cli)));
        st.sessions[i].owner_uuid = None;
        assert_eq!(st.session_open(&id), Some(("main".into(), App::Cli)));
        // An account that is not logged in has no accountUuid to match.
        st.sessions[i].owner_uuid = Some("u-work".into());
        st.statuses.remove("work");
        assert_eq!(st.session_open(&id), Some(("main".into(), App::Cli)));
    }

    /// Finding 2: if an account signed in as someone else after the scan, starting checks live
    /// account ids again instead of trusting stale scan statuses.
    #[test]
    fn open_rechecks_live_account_identity_after_a_signin_change() {
        let (mut st, _scratch, id) = real_owner_app("open-owner-live", Some("u-work"));
        let roots = st.source.roots().unwrap().clone();
        let i = st.by_id[&id];
        let cwd = st.sessions[i].cwd.clone();
        // Desktop record makes Open in CLI stop at the confirmation dialog so we can inspect it.
        st.sessions[i].desktop_id = Some("local_1".into());
        st.remember_folder_open(&cwd, "main", App::Cli);
        let now = Instant::now();

        // Right after scan, `work` holds `u-work`.
        assert_eq!(st.session_open_live(&id), Some(LiveOpen::Ready("work".into(), App::Cli, true)));

        // After the scan, `work` signs in as someone else while `st.statuses` still says `u-work`.
        let work_json = claude_switch_core::accounts::claude_json(&roots, &st.config.accounts[1]);
        std::fs::write(&work_json, r#"{"oauthAccount":{"accountUuid":"u-other"}}"#).unwrap();
        assert_eq!(st.statuses["work"].account_uuid.as_deref(), Some("u-work"), "cached status is stale");

        st.command(now, crate::actions::OPEN_LAST, None);
        st.settle_profile_jobs(now);
        assert!(matches!(
            st.dialog.take(),
            Some(Dialog::Confirm {
                then: Pending::UnknownOwner { id: target, fallback, sign_in_slug, app: App::Cli, owner, .. },
                ..
            }) if target == id && fallback == "main" && sign_in_slug == "work" && owner == "u-work"
        ));

        // If `main` now signed in as `u-work` (different length so stamp changes even within one tick),
        // Open picks `main` as the owner.
        let main_json = claude_switch_core::accounts::claude_json(&roots, &st.config.accounts[0]);
        std::fs::write(&main_json, r#"{"oauthAccount":{"accountUuid":"u-work"},"signedIn":true}"#).unwrap();
        st.refresh_launch_profiles_for_test();
        assert_eq!(st.session_open_live(&id), Some(LiveOpen::Ready("main".into(), App::Cli, true)));

        // Signing out (credentials removed) stops matching even if `.claude.json` still names `u-work`.
        std::fs::remove_file(st.config.accounts[0].cli_dir.join(".credentials.json")).unwrap();
        st.refresh_launch_profiles_for_test();
        assert_eq!(
            st.session_open_live(&id),
            Some(LiveOpen::UnknownOwner { fallback: "main".into(), app: App::Cli, owner_uuid: "u-work".into() })
        );
    }

    /// Finding 3: Open a copy uses the same account choice as plain Open, falling back to the
    /// folder's default account rather than the globally selected account.
    #[test]
    fn open_copy_falls_back_to_the_folders_default_account_like_plain_open() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let now = Instant::now();
        // Pick a demo session that last ran as Main (so copying as Work asks for confirmation).
        let id = st.sessions.iter().find(|s| crate::demo::last_account(s) == "main").map(|s| s.id.clone()).unwrap();
        let cwd = st.sessions[st.by_id[&id]].cwd.clone();
        assert_eq!(st.current().slug, "main", "selected account is Main");
        st.remember_folder_open(&cwd, "work", App::Cli);

        st.open_copy(now, &id);
        assert!(matches!(
            st.dialog.take(),
            Some(Dialog::Confirm {
                then: Pending::Copy { id: target, account, delete: false, automatic: true, .. },
                ..
            }) if target == id && account == "work"
        ));
    }

    /// Finding 4: Shift+double-click keeps using the folder's default account as on main, and
    /// choosing the session's owner through "Open as…" still remembers it as the folder's account.
    #[test]
    fn shift_double_click_keeps_the_folders_account_and_open_as_remembers_the_owner() {
        let (mut st, _scratch, id) = real_owner_app("open-owner-risks", Some("u-work"));
        let i = st.by_id[&id];
        let cwd = st.sessions[i].cwd.clone();
        st.sessions[i].desktop_id = Some("local_1".into());
        st.remember_folder_open(&cwd, "main", App::Cli);
        let now = Instant::now();

        // Shift+double-click (OPEN_JSON) stays on the folder's default account (`main`), not `work`.
        st.command(now, crate::actions::row_double_click(true), None);
        assert!(matches!(
            st.dialog.take(),
            Some(Dialog::Confirm { then: Pending::OpenJson { approval }, .. })
                if approval.session == id && approval.account == "main"
        ));

        // Plain Open marks `automatic: true` so starting keeps the folder's account.
        st.command(now, crate::actions::OPEN_LAST, None);
        assert!(matches!(
            st.dialog.take(),
            Some(Dialog::Confirm { then: Pending::Open { id: target, account, app: App::Cli, automatic: true, .. }, .. })
                if target == id && account == "work"
        ));

        // Choosing the owner (`Work` → `CLI`) through "Open as…" marks `automatic: false`.
        st.command(now, crate::actions::OPEN_AS, None);
        let (_, menu) = st.menu.take().unwrap();
        let work_heading = menu.items.iter().position(|item| item.label == "Work").unwrap();
        let work_cli = menu.items[work_heading + 1].id;
        assert_eq!(menu.items[work_heading + 1].label, "CLI");
        st.command(now, work_cli, None);
        assert!(matches!(
            st.dialog.take(),
            Some(Dialog::Confirm {
                then: Pending::Open { id: target, account, app: App::Cli, automatic: false, .. },
                ..
            }) if target == id && account == "work"
        ));

        // And in `open_now`, `by_owner: true` keeps the folder's account while `by_owner: false`
        // (from "Open as…") remembers the chosen account as the folder's default.
        let mut demo = AppState::new(Source::Demo, Some(false), Default::default());
        demo.apply_scan(crate::demo::scan(&demo.config));
        let running: Vec<String> = demo.running.iter().map(|r| r.session_id.clone()).collect();
        let free = demo.sessions.iter().find(|s| !running.contains(&s.id)).unwrap().clone();
        demo.remember_folder_open(&free.cwd, "main", App::Cli);
        demo.open_now(now, &free.id, "work", App::Cli, true, true);
        assert_eq!(demo.folder_open(&free.cwd, App::Cli), ("main", App::Cli));
        // Close the tab so we can open again via `by_owner: false`.
        demo.tabs.list.clear();
        demo.tabs.active = None;
        demo.open_now(now, &free.id, "work", App::Cli, false, false);
        assert_eq!(demo.folder_open(&free.cwd, App::Cli), ("work", App::Cli));
    }

    /// Review finding 2: completing a Desktop handoff uses `remember_open` with `by_owner`, so an
    /// automatic Work-owned Desktop launch in a Main folder keeps Main as the folder default.
    #[test]
    fn desktop_handoff_completion_respects_by_owner_for_folder_defaults() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let cwd = st.sessions[7].cwd.clone();
        let now = Instant::now();
        st.remember_folder_open(&cwd, "main", App::Cli);

        let finish = |st: &mut AppState, by_owner: bool| {
            st.desktop_folder_open = Some((cwd.clone(), "work".into(), App::Desktop, by_owner));
            let job = mdshared_app::job::Job::start(|| {}, |_, _| Ok("Asked Desktop".to_owned())).unwrap();
            while job.running() {
                std::thread::yield_now();
            }
            st.desktop_job = Some(job);
            assert!(st.take_desktop_job(now));
        };

        finish(&mut st, true);
        assert_eq!(st.folder_open(&cwd, App::Cli), ("main", App::Desktop), "by_owner keeps Main and saves Desktop");
        finish(&mut st, false);
        assert_eq!(st.folder_open(&cwd, App::Cli), ("work", App::Desktop), "explicit launch saves Work");
    }

    /// Review finding 3: with no saved folder account, an automatic owner launch stores only the
    /// app and leaves the folder's account preference absent so it still follows the selected account.
    #[test]
    fn automatic_owner_launch_without_saved_folder_account_stores_only_the_app() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let cwd = std::path::PathBuf::from(r"C:\work\fresh-folder");
        let key = folder_key(&cwd);
        assert_eq!(st.marks.folder_default_parts(&key), None);
        assert_eq!(st.current().slug, "main");

        st.remember_open(&cwd, "work", App::Desktop, true);
        assert_eq!(st.marks.folder_default(&key), None, "no account was stored");
        assert_eq!(st.marks.folder_default_parts(&key), Some((None, App::Desktop)));
        assert_eq!(st.folder_open(&cwd, App::Cli), ("main", App::Desktop));

        // Switching the global selected account still flows through because no folder account is pinned.
        st.config.current = "work".into();
        assert_eq!(st.folder_open(&cwd, App::Cli), ("work", App::Desktop));
    }

    /// Review finding 4: confirm, folder-selection and unverified-retry deferrals re-resolve the
    /// live account for automatic requests and reconfirm when the target account changed.
    #[test]
    fn deferred_open_and_copy_reresolve_live_account_and_reconfirm_on_change() {
        let (mut st, scratch, id) = real_owner_app("open-owner-deferred", Some("u-work"));
        let roots = st.source.roots().unwrap().clone();
        let i = st.by_id[&id];
        let cwd = st.sessions[i].cwd.clone();
        st.sessions[i].desktop_id = Some("local_1".into());
        st.remember_folder_open(&cwd, "main", App::Cli);
        let now = Instant::now();

        // Click 1: `work` is `u-work`, so plain Open shows Confirm targeting `work`.
        st.command(now, crate::actions::OPEN_LAST, None);
        assert!(matches!(
            &st.dialog,
            Some(Dialog::Confirm { then: Pending::Open { account, automatic: true, .. }, .. }) if account == "work"
        ));

        // While the dialog sits open, `work` signs in as someone else (`u-other`).
        let work_json = claude_switch_core::accounts::claude_json(&roots, &st.config.accounts[1]);
        std::fs::write(&work_json, r#"{"oauthAccount":{"accountUuid":"u-other"}}"#).unwrap();

        // 1) Confirm dialog OK re-resolves: no account holds `u-work` now, so Open asks with the
        // UnknownOwner dialog naming the fallback and Work plus the Desktop warning.
        crate::dialogs::click(&mut st, now, crate::dialogs::OK, 0.0);
        st.settle_profile_jobs(now);
        match st.dialog.take() {
            Some(Dialog::Confirm {
                text,
                then: Pending::UnknownOwner { id: target, fallback, sign_in_slug, app: App::Cli, folder: None, .. },
                ..
            }) => {
                assert_eq!((target, fallback.as_str(), sign_in_slug.as_str()), (id.clone(), "main", "work"));
                assert!(text.contains("Main") && text.contains("Work"), "text must name both accounts: {text}");
                assert!(text.contains(crate::actions::DESKTOP_WARNING), "desktop warning still included: {text}");
            }
            _ => panic!("expected unknown-owner confirmation with desktop warning"),
        }

        // 2) Confirm dialog OK for automatic Open a copy also re-resolves and names both accounts.
        st.dialog = Some(Dialog::Confirm {
            title: "Open a copy as Work?".into(),
            text: "cold cache".into(),
            ok: "Continue".into(),
            then: Pending::Copy {
                id: id.clone(),
                account: "work".into(),
                delete: false,
                automatic: true,
                folder: None,
                approval: None,
            },
        });
        crate::dialogs::click(&mut st, now, crate::dialogs::OK, 0.0);
        match st.dialog.take() {
            Some(Dialog::Confirm {
                title,
                text,
                then: Pending::Copy { id: target, account, delete: false, automatic: true, folder: None, .. },
                ..
            }) => {
                assert_eq!((target, account.as_str()), (id.clone(), "main"));
                assert!(title.contains("Main"));
                assert!(text.contains("Main") && text.contains("Work"));
            }
            _ => panic!("expected copy account-change confirmation"),
        }

        // 3) Folder-selection deferral (`run_folder_pending`) re-resolves, carries the chosen folder
        // on `Pending::Open` (NOT on `AppState::gone_folder_choice`), and cancelling discards it so
        // the next Open does not silently reuse the cancelled folder.
        let picked = scratch.join("picked");
        std::fs::create_dir_all(&picked).unwrap();
        st.gone_folder_choice = Some((id.clone(), Some(picked.clone())));
        st.run_folder_pending(
            now,
            Pending::Open {
                id: id.clone(),
                account: "work".into(),
                app: App::Cli,
                automatic: true,
                folder: None,
                approval: None,
            },
        );
        assert!(st.gone_folder_choice.is_none(), "folder choice must live on Pending, not AppState");
        assert!(matches!(
            &st.dialog,
            Some(Dialog::Confirm {
                then: Pending::UnknownOwner { id: target, fallback, app: App::Cli, folder: Some(Some(f)), .. },
                ..
            }) if target == &id && fallback == "main" && f == &picked
        ));
        crate::dialogs::click(&mut st, now, crate::dialogs::CANCEL, 0.0);
        assert!(st.dialog.is_none() && st.gone_folder_choice.is_none());
        // With the original folder gone and desktop warning cleared, the next Open asks for a folder again.
        st.sessions[i].desktop_id = None;
        st.sessions[i].cwd = scratch.join("gone");
        st.open_now(now, &id, "main", App::Cli, true, false);
        assert!(
            matches!(st.dialog.take(), Some(Dialog::Confirm { then: Pending::FolderGone(_), .. })),
            "cancelled folder choice was not silently reused"
        );
        st.sessions[i].cwd = cwd.clone();
        st.sessions[i].desktop_id = Some("local_1".into());

        // 4) Unverified retry (`reopen`) re-resolves and reconfirms when the live target changed.
        st.reopen(
            now,
            crate::actions::OpenIntent {
                id: id.clone(),
                account: "work".into(),
                app: App::Cli,
                json: false,
                folder: None,
                automatic: true,
                approval: None,
            },
            true,
        );
        assert!(matches!(
            st.dialog.take(),
            Some(Dialog::Confirm {
                then: Pending::UnknownOwner { id: target, fallback, app: App::Cli, folder: None, .. },
                ..
            }) if target == id && fallback == "main"
        ));
    }

    #[test]
    fn unknown_owner_dialog_names_email_and_offers_sign_in_fallback_and_open_as() {
        let (mut st, _scratch, id) = real_owner_app("open-unknown-owner", Some("u-gone"));
        let roots = st.source.roots().unwrap().clone();
        // Put the missing owner's email in Main's Claude Code backup folder and rescan.
        let backup = st.config.accounts[0].cli_dir.join("backups").join(".claude.json.backup.1700000000000");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::write(&backup, r#"{"oauthAccount":{"accountUuid":"u-gone","emailAddress":"owner@example.com"}}"#)
            .unwrap();
        let scan = st.source.scan(&st.config, &mut claude_switch_core::sessions::ScanCache::default());
        st.apply_scan(scan);
        assert_eq!(st.known_logins.get("u-gone").and_then(|e| e.email.as_deref()), Some("owner@example.com"));

        let now = Instant::now();
        st.command(now, crate::actions::OPEN_LAST, None);
        match &st.dialog {
            Some(Dialog::Confirm {
                title,
                text,
                ok,
                then: Pending::UnknownOwner { id: target, fallback, sign_in_slug, .. },
            }) => {
                assert_eq!(title, "Session belongs to another login");
                assert_eq!((target.as_str(), fallback.as_str(), sign_in_slug.as_str()), (id.as_str(), "main", "main"));
                assert_eq!(ok, "Sign Main in");
                assert!(text.contains("Started as owner@example.com, which no account in Switch is signed in to."));
            }
            _ => panic!("expected UnknownOwner dialog"),
        }

        // Clicking "Open as…" closes the dialog and opens the Open as menu.
        crate::dialogs::click(&mut st, now, crate::dialogs::OPEN_AS_OTHER, 0.0);
        assert!(st.dialog.is_none());
        assert!(matches!(st.menu, Some((crate::state::MenuKind::OpenAs, _))));
        let _ = roots;
    }

    /// Review finding 5: when the activity poll advances a session's transcript stamp, an appended
    /// `session-owner` record updates `Session::owner_uuid` without waiting for a full refresh.
    #[test]
    fn activity_poll_updates_cached_session_owner_when_stamp_advances() {
        use std::io::Write;
        let (mut st, _scratch, id) = real_owner_app("open-owner-poll", Some("u-main"));
        let i = st.by_id[&id];
        let cwd = st.sessions[i].cwd.clone();
        let file = st.sessions[i].file.clone();
        st.remember_folder_open(&cwd, "main", App::Cli);
        assert_eq!(st.sessions[i].owner_uuid.as_deref(), Some("u-main"));
        assert_eq!(st.session_open(&id), Some(("main".into(), App::Cli)));

        // Append a new owner record (`u-work`) and run the background activity poll.
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(f, r#"{{"type":"session-owner","accountUuid":"u-work"}}"#).unwrap();
        }
        let stamp = *st.grouping.transcript_stamps.get(&id).unwrap();
        let tail = st.grouping.transcript_tails.get(&id).copied();
        let files = [(id.clone(), (file, stamp, tail))].into();
        let watch = [id.clone()].into();
        let activity = st.source.activity(&st.config, files, watch, false);
        assert!(st.apply_activity(activity));

        assert_eq!(st.sessions[st.by_id[&id]].owner_uuid.as_deref(), Some("u-work"));
        assert_eq!(st.session_open(&id), Some(("work".into(), App::Cli)));
    }

    #[test]
    fn a_truncated_profile_requires_confirmation_before_open_uses_the_folder_default() {
        let (mut app, _scratch, id) = real_owner_app("open-owner-truncated-json", Some("u-work"));
        let cwd = app.sessions[app.by_id[&id]].cwd.clone();
        app.remember_folder_open(&cwd, "main", App::Cli);
        let work = claude_switch_core::account(&app.config, "work").unwrap();
        let login = claude_switch_core::accounts::claude_json(app.source.roots().unwrap(), work);
        std::fs::write(login, r#"{"oauthAccount":{"accountUuid":"u-work""#).unwrap();
        let now = Instant::now();
        app.select(&id);
        app.command(now, crate::actions::OPEN_LAST, None);
        app.settle_profile_jobs(now);
        assert!(matches!(app.dialog,
            Some(Dialog::Confirm { then: Pending::OpenFallback { id: target, account, .. }, .. })
            if target == id && account == "main"
        ));
        assert!(app.tabs.is_empty());
    }

    /// Review round 3 finding 4: an unchanged `.claude.json` larger than 32 MiB uses the scan's
    /// cached stamp without re-reading; once it changes while over 32 MiB, Open asks before falling
    /// back to the folder default.
    #[test]
    fn oversized_claude_json_uses_cached_stamp_when_unchanged_and_asks_when_changed() {
        let (mut st, _scratch, id) = real_owner_app("open-owner-oversized-json", Some("u-work"));
        let roots = st.source.roots().unwrap().clone();
        let i = st.by_id[&id];
        let cwd = st.sessions[i].cwd.clone();
        st.remember_folder_open(&cwd, "main", App::Cli);
        let work_json = claude_switch_core::accounts::claude_json(&roots, &st.config.accounts[1]);
        // Write a >32 MiB `.claude.json` for `work` and run the background scan to cache its stamp.
        let big = format!(r#"{{"oauthAccount":{{"accountUuid":"u-work"}},"pad":"{}"}}"#, "x".repeat(33 * 1024 * 1024));
        std::fs::write(&work_json, &big).unwrap();
        let mut cache = claude_switch_core::sessions::ScanCache::default();
        let scan = st.source.scan(&st.config, &mut cache);
        st.apply_scan(scan);
        st.select(&id);
        assert_eq!(st.statuses["work"].account_uuid.as_deref(), Some("u-work"));

        // Unchanged >32 MiB file: cached stamp matches -> resolves `work` without re-reading.
        assert_eq!(st.session_open_live(&id), Some(LiveOpen::Ready("work".into(), App::Cli, true)));

        // Damage the large file after the scan. Its previous login must not be used.
        std::fs::OpenOptions::new().write(true).open(&work_json).unwrap().set_len(big.len() as u64 + 16).unwrap();
        assert_eq!(
            st.session_open_live(&id),
            Some(LiveOpen::Unverified { fallback: "main".into(), app: App::Cli, accounts: vec!["Work".into()] })
        );

        // Plain Open asks before falling back to the folder default (`main`).
        st.command(Instant::now(), crate::actions::OPEN_LAST, None);
        st.settle_profile_jobs(Instant::now());
        match st.dialog.take() {
            Some(Dialog::Confirm {
                title,
                text,
                then: Pending::OpenFallback { id: target, account, app: App::Cli, folder: None, .. },
                ..
            }) => {
                assert_eq!((target, account.as_str()), (id, "main"));
                assert!(title.contains("Main"));
                assert!(text.contains("Work") && text.contains("Main"));
            }
            _ => panic!("expected fallback confirmation for oversized changed .claude.json"),
        }
    }
}
