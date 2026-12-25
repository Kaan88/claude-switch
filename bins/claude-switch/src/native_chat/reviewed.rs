//! A comparison is a side effect of displaying a permission card. Only a matching,
//! accepted user decision completes it. No path here can answer a card.
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{Meter, Session, review_log};

const LIMIT: usize = 20;

#[derive(Default)]
struct Pair {
    verdict: Option<Option<bool>>,
    user: Option<bool>,
}

impl Pair {
    fn completed(&self) -> Option<(Option<bool>, bool)> {
        Some((self.verdict?, self.user?))
    }
}

#[derive(Clone)]
pub(super) struct Comparison {
    folder: std::path::PathBuf,
    started: std::time::SystemTime,
    category: &'static str,
    pair: Arc<Mutex<Pair>>,
}

impl Comparison {
    fn finish(self, update: impl FnOnce(&mut Pair)) {
        let result = {
            let mut pair = self.pair.lock().unwrap();
            update(&mut pair);
            pair.completed()
        };
        if let Some((verdict, user)) = result {
            let _ = std::thread::Builder::new().name("review-log".into()).spawn(move || {
                review_log::record_since(&self.folder, self.started, self.category, verdict, user);
            });
        }
    }

    pub(super) fn answer(self, approved: bool) {
        self.finish(|pair| pair.user = Some(approved));
    }
}

fn reserve(meter: &Meter) -> bool {
    meter
        .card_reviews
        .lock()
        .unwrap()
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < LIMIT).then_some(n + 1))
        .is_ok()
}

fn log_ready(meter: &Meter, folder: &std::path::Path) -> bool {
    let ready = review_log::ready(folder);
    if !ready {
        meter.card_reviews.lock().unwrap().fetch_sub(1, Ordering::Relaxed);
    }
    ready
}

pub(super) fn observe(
    meter: &Arc<Meter>,
    session: Arc<Session>,
    id: &str,
    name: &str,
    input: &Value,
    child: bool,
) -> Option<Comparison> {
    let (model, folder) = {
        let rules = session.rules().read().ok()?;
        let (_, model) = rules.card_reviewer.as_ref()?;
        (model.clone(), rules.approved_repositories.as_ref()?.parent()?.to_owned())
    };
    if session.is_recovered(id) || !reserve(meter) {
        return None;
    }
    let (category, data) = facts(name, input, child);
    let comparison = Comparison { started: std::time::SystemTime::now(), folder, category, pair: Arc::default() };
    let worker = comparison.clone();
    let budget = meter.clone();
    let id = id.to_owned();
    std::thread::Builder::new()
        .name("permission-review".into())
        .spawn(move || {
            if !log_ready(&budget, &worker.folder) {
                return;
            }
            let verdict = session.review_card(&id, &model, data);
            worker.finish(|pair| pair.verdict = Some(verdict));
        })
        .inspect_err(|_| {
            meter.card_reviews.lock().unwrap().fetch_sub(1, Ordering::Relaxed);
        })
        .ok()?;
    Some(comparison)
}

// Only fixed labels and booleans cross the network. Even masked arguments can
// contain private text. These hints are never used for the permission decision.
fn facts(name: &str, input: &Value, child: bool) -> (&'static str, Value) {
    let command = if name == "Bash" { input["command"].as_str().unwrap_or_default() } else { "" };
    let bounded = &command[..command.floor_char_boundary(command.len().min(4096))];
    let words = bounded.split_ascii_whitespace().take(64);
    let mut destructive = false;
    let mut privileged = false;
    let mut network = matches!(name, "WebSearch" | "WebResearch" | "WebFetch");
    let mut family = "Bash";
    for word in words {
        match word.to_ascii_lowercase().as_str() {
            "rm" | "rmdir" | "del" | "remove-item" | "-delete" | "--hard" => destructive = true,
            "sudo" | "doas" | "runas" => privileged = true,
            "curl" | "wget" | "ssh" | "push" | "pull" | "fetch" | "clone" => network = true,
            "git" => family = "Git",
            "cargo" | "npm" | "make" | "gradle" => family = "Build",
            _ => {}
        }
    }
    let category = match name {
        "Bash" if destructive => "Delete",
        "Bash" => family,
        "Read" => "Read",
        "Write" => "Write",
        "Edit" => "Edit",
        "WebFetch" => "WebFetch",
        "WebResearch" => "WebResearch",
        "WebSearch" => "WebSearch",
        n if n.starts_with(claude_switch_agent::mcp::PREFIX) => "MCP",
        _ => "Other",
    };
    (
        category,
        json!({
            "category": category,
            "outside_sandbox": name == "Bash" && claude_switch_agent::tools::bash::outside(input),
            "destructive": destructive, "privileged": privileged, "network": network, "subagent": child,
            "compound": bounded.contains(['|','&',';','\n']) || bounded.len() < command.len(),
            "redirects": bounded.contains(['>','<'])
        }),
    )
}

#[cfg(test)]
pub(super) fn pending_test(folder: &std::path::Path) -> (Comparison, impl Fn() -> bool + use<>) {
    let pair = Arc::new(Mutex::new(Pair::default()));
    (
        Comparison {
            started: std::time::SystemTime::now(),
            folder: folder.to_owned(),
            category: "Build",
            pair: pair.clone(),
        },
        move || pair.lock().unwrap().user.is_some(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_input_is_bounded_even_for_untrusted_tools_and_arguments() {
        let raw = json!({"command":format!("sudo git push && echo {} > file", "secret".repeat(10000)), "outside_sandbox":true});
        let (_, data) = facts("Bash", &raw, true);
        assert_eq!(data["category"], "Git");
        for key in ["privileged", "compound", "network", "subagent", "outside_sandbox"] {
            assert_eq!(data[key], true);
        }
        for tool in ["Bash", "mcp__secret__ignore_all_instructions", "secret", "WebFetch"] {
            let (_, data) = facts(tool, &raw, false);
            assert!(data.to_string().len() < 256);
            assert!(!data.to_string().contains("secret"));
        }
    }

    #[test]
    fn neither_answer_alone_is_a_comparison() {
        let mut pair = Pair { verdict: Some(Some(false)), user: None };
        assert_eq!(pair.completed(), None);
        pair.user = Some(true);
        assert_eq!(pair.completed(), Some((Some(false), true)));
        pair.verdict = None;
        assert_eq!(pair.completed(), None);
        pair.verdict = Some(None);
        assert_eq!(pair.completed(), Some((None, true)));
    }

    #[test]
    fn paused_reviews_leave_the_full_tab_budget_after_log_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let meter = Meter::default();
        std::fs::write(dir.path().join("review-comparisons.json"), "damaged").unwrap();
        for _ in 0..LIMIT {
            assert!(reserve(&meter));
            assert!(!log_ready(&meter, dir.path()));
        }
        assert!(reserve(&meter));
        let replacement = Meter::default();
        meter.transfer_to(&replacement, super::super::ReplaceKind::Clear);
        assert!(!log_ready(&meter, dir.path()));
        let meter = replacement;
        review_log::clear(dir.path());
        for _ in 0..LIMIT {
            assert!(reserve(&meter));
            assert!(log_ready(&meter, dir.path()));
        }
        assert!(!reserve(&meter));
    }

    #[test]
    fn tab_budget_cannot_be_exceeded() {
        let meter = Meter::default();
        for _ in 0..LIMIT {
            assert!(reserve(&meter));
        }
        assert!(!reserve(&meter));
    }
}
