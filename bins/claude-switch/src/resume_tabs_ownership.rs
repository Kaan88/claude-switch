use super::*;
use crate::account_copy::Requested;
use std::time::Duration;

#[derive(Default)]
pub(crate) struct PendingOwners(VecDeque<PendingOwner>);

struct PendingOwner {
    id: String,
    account: String,
    cwd: String,
    expires: Instant,
    fork: Option<Box<Requested>>,
    verified: Option<(u32, Instant)>,
}

impl PendingOwner {
    fn matching_pid(&self, records: &[Running]) -> Option<u32> {
        let mut matches = records.iter().filter(|r| {
            r.app == App::Cli
                && r.session_id.eq_ignore_ascii_case(&self.id)
                && r.account == self.account
                && folder_key(&r.cwd) == self.cwd
        });
        let pid = matches.next()?.pid;
        matches.next().is_none().then_some(pid)
    }
}

impl PendingOwners {
    pub(crate) fn launched(
        &mut self,
        launch: &Launch,
        account: Option<&str>,
        fork: Option<Box<Requested>>,
        now: Instant,
    ) {
        if launch.place != claude_switch_core::Place::Terminal {
            return;
        }
        let Some((account, cwd)) = account.zip(launch.cwd.as_ref()) else { return };
        let Some(id) = launch.args.windows(2).find(|args| args[0] == "--session-id").map(|args| &args[1]) else {
            return;
        };
        if !valid_id(id) {
            return;
        }
        if self.0.len() == 64 {
            self.0.pop_front();
        }
        self.0.push_back(PendingOwner {
            id: id.clone(),
            account: account.into(),
            cwd: folder_key(cwd),
            expires: now + Duration::from_secs(120),
            fork: fork.filter(|r| r.copy == *id && launch.args.iter().any(|a| a == "--fork-session")),
            verified: None,
        });
    }

    pub(crate) fn verified_forks(
        &mut self,
        running: &[Running],
    ) -> impl Iterator<Item = (u32, Instant, &mut Requested)> {
        let now = Instant::now();
        self.0.iter_mut().filter_map(move |owner| {
            let (pid, checked) = owner.verified?;
            if owner.expires <= now || owner.matching_pid(running) != Some(pid) {
                return None;
            }
            Some((pid, checked, owner.fork.as_deref_mut()?))
        })
    }

    pub(crate) fn finished(&mut self, id: &str) {
        self.0.retain(|o| o.id != id);
    }
}

impl AppState {
    pub fn pending_external_ownership(&self) -> bool {
        self.restore.external_owners.0.iter().any(|owner| owner.expires > Instant::now())
    }

    pub fn verify_external_owners(&mut self) -> bool {
        let Source::Real(roots) = &self.source else { return false };
        let now = Instant::now();
        let mut changed = false;
        self.restore.external_owners.0.retain_mut(|owner| {
            if owner.expires <= now {
                return false;
            }
            let pid = owner.matching_pid(&self.running);
            if let Some((previous, checked)) = &mut owner.verified {
                // Never transfer an in-flight adoption to a replacement process.
                *checked = now;
                return pid == Some(*previous);
            }
            let Some(pid) = pid else { return true };
            if claude_switch_core::launch::record_verified_owner(roots, &owner.id, &owner.account).is_err() {
                return true;
            }
            if self.selected.as_deref() == Some(&owner.id) {
                self.last_account = Some((owner.id.clone(), owner.account.clone()));
                changed = true;
            }
            owner.verified = Some((pid, now));
            owner.fork.is_some()
        });
        changed
    }
}

#[test]
fn external_ownership_needs_one_live_matching_preallocated_identity() {
    let cwd = std::env::temp_dir();
    let id = "11111111-0000-0000-0000-000000000000";
    let mut launch = claude_switch_core::launch::shell(&cwd);
    launch.args.extend(["--session-id".into(), id.into()]);
    let mut pending = PendingOwners::default();
    pending.launched(&launch, Some("work"), None, Instant::now());
    let owner = &pending.0[0];
    let mut live = Running { session_id: id.into(), pid: 1, app: App::Cli, account: "main".into(), cwd, version: None };
    assert_eq!(owner.matching_pid(&[]), None);
    assert_eq!(owner.matching_pid(std::slice::from_ref(&live)), None);
    live.account = "work".into();
    assert_eq!(owner.matching_pid(std::slice::from_ref(&live)), Some(1));
    assert_eq!(owner.matching_pid(&[live.clone(), Running { pid: 2, ..live }]), None);
}
