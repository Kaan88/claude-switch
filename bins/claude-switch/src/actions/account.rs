//! 2.1.346 offers --fork-session for continuing on the current sign-in. An account the user picked
//! by name is the yes: the copy starts at once, with Undo (`copy_undo`). Any other account is asked
//! about before the history is shared. No message is queued and no terminal prompt is answered.
use super::{App, AppState, Dialog, Instant, OpenFolders, PathBuf, Pending, ResumeApproval};
use claude_switch_core::accounts::LiveUuid;

#[derive(Clone, Debug)]
pub struct AccountCopy {
    pub(crate) restoring: bool,
    pub(super) approval: ResumeApproval,
    app: App,
    json: bool,
    folder: Option<Option<PathBuf>>,
    pub(crate) owner: Option<(String, String)>,
}

/// The two 2.1.346 messages can wrap at the terminal's right edge.
fn notice(screen: &mdshared_term::Screen) -> bool {
    let mut text = String::new();
    for row in 0..screen.rows() {
        text.extend(screen.row_text(row).chars().filter(|c| !c.is_whitespace()));
    }
    [
        "This session belongs to another account. Send a message to see your options.",
        "This session belongs to another account, so nothing was sent. Send a message to choose which account to use.",
    ]
    .iter()
    .any(|line| text.contains(&line.replace(' ', "")))
}

fn different(login: &LiveUuid, owner: &str) -> bool {
    matches!(login, LiveUuid::Known(Some(uuid)) if uuid != owner)
}

pub(crate) fn foreign_resume(approval: &ResumeApproval) -> bool {
    approval.source.is_none()
        && approval.transcript_owner.as_deref().is_some_and(|owner| different(&approval.login, owner))
}

impl AccountCopy {
    pub(crate) fn new(
        approval: &ResumeApproval,
        app: App,
        json: bool,
        folder: Option<Option<PathBuf>>,
    ) -> Option<Self> {
        if !foreign_resume(approval) {
            return None;
        }
        let mut approval = approval.clone();
        if let LiveUuid::Known(uuid) = &approval.login {
            approval.owner.clone_from(uuid);
        }
        Some(Self { approval, app, json, folder, owner: None, restoring: false })
    }
}

pub(super) fn explanation(app: App, name: &str) -> String {
    let desktop =
        if app == App::Desktop { "Desktop can only resume the original. The copy will open in CLI.\n\n" } else { "" };
    format!(
        "{desktop}Copying shares the conversation and any files Claude read with {name}. Switch moves the original to the Recycle Bin only after verifying the copy."
    )
}

pub(super) fn fallback_copy(
    text: String,
    label: String,
    login: &LiveUuid,
    owner: &str,
    app: App,
    name: &str,
) -> (String, String) {
    if different(login, owner) {
        (format!("{text}\n\n{}", explanation(app, name)), format!("Copy to {name}"))
    } else {
        (text, label)
    }
}

impl AppState {
    /// A restored tab or a late owner scan can miss the pre-launch question.
    /// Screen text alone never authorizes a copy or supplies an account or id.
    pub(crate) fn offer_noticed_copy(&mut self) -> bool {
        if !self.nothing_over() {
            return false;
        }
        let Some(tab) = self.tabs.shown() else { return false };
        let (Some(id), Some(account), Some(approved)) = (&tab.session, &tab.account, &tab.resume_approval) else {
            return false;
        };
        if tab.pane.is_none()
            || tab.resume_withdrawn
            || tab.account_notice.as_ref() == Some(id)
            || approved.session != *id
            || approved.account != *account
            || !self.indexed_owner(id).is_some_and(|owner| different(&approved.login, owner))
            || !notice(&tab.term.screen)
        {
            return false;
        }
        let mut approval = approved.clone();
        approval.transcript_owner = self.indexed_owner(id).map(str::to_owned);
        if self.check_resume_approval(&approval).is_err() {
            return false;
        }
        let Some(copy) = AccountCopy::new(&approval, App::Cli, false, None) else { return false };
        let owner = self.session_owner(id);
        let chosen = approval.chosen;
        self.tabs.shown_mut().unwrap().account_notice = Some(approval.session);
        if chosen {
            self.open_account_copy(Instant::now(), copy);
            return true;
        }
        self.account_copy_card(copy, owner, None);
        true
    }

    pub(super) fn offer_account_copy(
        &mut self,
        approval: &ResumeApproval,
        app: App,
        json: bool,
        folder: Option<Option<PathBuf>>,
        warning: Option<&str>,
    ) -> bool {
        let Some(copy) = AccountCopy::new(approval, app, json, folder) else { return false };
        if approval.chosen {
            self.open_account_copy(Instant::now(), copy);
            return true;
        }
        let owner = match self.session_open_live(&approval.session) {
            Some(crate::folder_defaults::LiveOpen::Ready(slug, _, true)) => Some(slug),
            _ => None,
        };
        self.account_copy_card(copy, owner, warning);
        true
    }

    pub(crate) fn account_copy_card(&mut self, mut copy: AccountCopy, owner: Option<String>, warning: Option<&str>) {
        let name = self.account_name(&copy.approval.account);
        let from = owner.map_or_else(
            || "another account".into(),
            |slug| {
                let label = self.account_name(&slug);
                // An existing process must be closed by its user before another
                // account can resume the original. Never close it from this card.
                if self.tab_of_session(&copy.approval.session).is_none() {
                    copy.owner = Some((slug, format!("Open as {label}")));
                }
                label
            },
        );
        let mut text = format!("This session belongs to {from}.\n\n{}", explanation(copy.app, &name));
        if let Some(warning) = warning {
            text.push_str("\n\n");
            text.push_str(warning);
        }
        self.dialog = Some(Dialog::Confirm {
            title: format!("Continue as {name}?"),
            text,
            ok: if copy.app == App::Desktop { "Copy and open in CLI" } else { "Copy and continue" }.into(),
            then: Pending::AccountCopy(Box::new(copy)),
        });
    }

    pub(crate) fn open_original_owner(&mut self, now: Instant, copy: AccountCopy) {
        let Some((slug, _)) = &copy.owner else { return };
        let id = &copy.approval.session;
        let held = copy.clone();
        let key = Some(crate::launch_profiles::LaunchKey::Session(id.clone()));
        if self.defer_for_launch(Some(slug), key, move |st, now| st.open_original_owner(now, held)) {
            return;
        }
        let approval = self.resume_approval(id, slug, copy.approval.transcript_owner.as_deref());
        if approval.transcript_owner != copy.approval.transcript_owner {
            return self.warn("Owner changed", "Open the session again to confirm the account.".into());
        }
        self.with_folder_choice(id, copy.folder, |st| {
            if copy.json {
                st.open_json_approved(now, approval);
            } else {
                st.open_now_approved(now, approval, copy.app, true, true);
            }
        });
    }

    /// Starts the copy; true once its tab (or terminal) opened.
    pub(super) fn open_account_copy(&mut self, now: Instant, mut copy: AccountCopy) -> bool {
        let id = &copy.approval.session;
        let Some(&i) = self.by_id.get(id) else { return false };
        let mut session = self.sessions[i].clone();
        if let Some(folder) = copy.folder.take() {
            self.gone_folder_choice = Some((id.clone(), folder));
        }
        if self.folder_gone(&mut session, Pending::AccountCopy(Box::new(copy.clone()))).is_none() {
            return false;
        }
        let copy_id = match crate::compact_open::session_id() {
            Ok(id) => id,
            Err(e) => {
                self.error("Not opened", e);
                return false;
            }
        };
        let chosen = copy.approval.chosen;
        let approval = copy.approval.for_account_copy(&session, &copy_id);
        let launch = match self.prepare_copy(&session, &approval) {
            Ok(l) => l,
            Err(r) => {
                self.refused("Not copied", r);
                return false;
            }
        };
        let account = approval.account.clone();
        let done = format!("Opened a copy of “{}” as {}", self.title_of(&session), self.account_name(&account));
        // A tab says it in its note with Undo; an outside terminal cannot be undone from here.
        let noted = chosen && self.cli_in_tabs();
        let folder = noted.then(|| self.folder_default_before(&session.cwd)).flatten();
        let said = if noted { String::new() } else { done.clone() };
        let start = |st: &mut Self| st.start_with_result(now, &launch, Some(approval), Some(&account), said, None);
        let started = if copy.json { self.start_json_once(now, self.json_once_refused(), start) } else { start(self) };
        let Ok(tab) = started else { return false };
        match tab {
            Some(tab) if noted => self.offer_copy_undo(now, tab, &session.id, copy.app, folder),
            None if noted => self.toast(done, now),
            _ => {}
        }
        if !copy.json {
            self.save_open_folders(
                tab,
                &account,
                OpenFolders { session: copy_id, picked: None, default: Some((session.cwd, App::Cli, false)) },
            );
        }
        true
    }
}
