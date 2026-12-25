//! A native chat's plan is independent of the model's conversation. Both the
//! editor and the model must name the revision they saw before changing it.
use std::sync::{Arc, OnceLock};

use serde_json::{Map, Value, json};

use crate::history::History;
use crate::panics::{Held as _, Mutex};
use crate::session::Wake;

/// Maximum encoded size of one plan in bytes.
pub const MAX_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub revision: u64,
    pub text: String,
    /// Only a saved revision can be accepted for execution.
    pub saved: bool,
}

impl Plan {
    pub(crate) fn empty() -> Self {
        Self { saved: true, ..Self::default() }
    }
}

pub(crate) struct Document {
    file: Option<Arc<History>>,
    current: Arc<Mutex<Plan>>,
    wake: OnceLock<Wake>,
}

impl Document {
    pub(crate) fn new(file: Option<&Arc<History>>) -> Arc<Self> {
        let current = file.map_or_else(|| Arc::new(Mutex::new(Plan::empty())), |f| f.plan.clone());
        Arc::new(Self { file: file.cloned(), current, wake: OnceLock::new() })
    }

    pub(crate) fn set_wake(&self, wake: Wake) {
        let _ = self.wake.set(wake);
    }

    fn mask(&self, text: &mut String) {
        if let Some(file) = &self.file
            && let std::borrow::Cow::Owned(clean) = file.shared().held().text(text)
        {
            *text = clean;
        }
    }

    pub(crate) fn snapshot(&self) -> Plan {
        let mut plan = self.current.held().clone();
        // The session may have learned a key since opening this document.
        self.mask(&mut plan.text);
        plan
    }

    /// The destination session is idle and locked until the handover finishes.
    /// Install the plan only once its record has been accepted by the writer.
    pub(crate) fn inherit(&self, plan: Plan) -> Result<(), String> {
        if self.current.held().revision != 0 {
            return Err("The destination already has a plan.".into());
        }
        if plan.text.len() > MAX_BYTES {
            return Err("The masked plan exceeds 64 KiB.".into());
        }
        if let Some(file) = &self.file {
            file.save_inherited_plan(&plan).map_err(|e| format!("Could not save the plan: {e}"))?;
        }
        *self.current.held() = plan;
        Ok(())
    }

    pub(crate) fn edit(&self, revision: u64, mut text: String) -> Result<Plan, String> {
        // Mask the complete result too: joining two harmless fragments can make a key.
        self.mask(&mut text);
        if text.len() > MAX_BYTES {
            return Err("The plan is too long. Keep it within 64 KiB.".into());
        }
        let mut current = self.current.held();
        if self.file.as_ref().is_some_and(|file| file.is_read_only()) {
            return Err("The plan is read-only in this tab.".into());
        }
        if revision != current.revision {
            return Err("The plan changed. Read the latest revision before editing it.".into());
        }
        if current.text != text {
            let revision = revision.checked_add(1).ok_or("The plan has reached its revision limit.")?;
            *current = Plan { revision, text, saved: self.file.is_none() };
        }
        // Saving unchanged text retries a failed write without changing the revision.
        let result = current.clone();
        drop(current);
        if !result.saved
            && let Some(file) = &self.file
        {
            file.queue_plan(self.wake.get().cloned());
        }
        if let Some(wake) = self.wake.get() {
            wake();
        }
        Ok(result)
    }

    pub(crate) fn call(&self, name: &str, input: &Map<String, Value>) -> Result<String, String> {
        let plan = self.snapshot();
        match name {
            "PlanRead" => Ok(json!({"revision":plan.revision,"text":plan.text,"saved":plan.saved}).to_string()),
            "PlanEdit" => {
                let revision = input.get("revision").and_then(Value::as_u64).ok_or("Specify the plan revision.")?;
                if plan.revision != revision {
                    return Err("The plan changed. Call PlanRead before editing it.".into());
                }
                let old = input.get("old_text").and_then(Value::as_str).ok_or("Specify old_text.")?;
                let new = input.get("new_text").and_then(Value::as_str).ok_or("Specify new_text.")?;
                let at = plan.text.find(old).ok_or("The passage was not found. Call PlanRead.")?;
                // Count overlapping matches too, including a second empty boundary.
                if let Some(first) = plan.text[at..].chars().next()
                    && plan.text[at + first.len_utf8()..].contains(old)
                {
                    return Err("Choose a unique passage. Only an empty plan accepts empty old_text.".into());
                }
                if new.len() > MAX_BYTES {
                    return Err("The plan is too long. Keep it within 64 KiB.".into());
                }
                let mut text = plan.text;
                text.replace_range(at..at + old.len(), new);
                let updated = self.edit(revision, text)?;
                Ok(format!("Plan revision {}. The user must accept it before work starts.", updated.revision))
            }
            _ => Err("Unknown plan operation.".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oi_kit_agent::operation::ConversationEffect;
    use oi_kit_provider_types::conversation::Conversation;
    use oi_kit_provider_types::conversation::message::Message;

    fn replace(doc: &Document, revision: u64, old: &str, new: &str) -> Result<String, String> {
        let input = json!({"revision":revision, "old_text":old, "new_text":new});
        doc.call("PlanEdit", input.as_object().unwrap())
    }

    #[test]
    fn plan_edit_requires_one_match_and_the_revision_shown_to_its_author() {
        let doc = Document::new(None);
        replace(&doc, 0, "", "ααα\nRead files").unwrap();
        assert!(replace(&doc, 1, "αα", "β").is_err(), "overlapping passages");
        assert!(replace(&doc, 1, "", "overwrite").is_err());
        assert!(replace(&doc, 1, "absent", "append").is_err());
        let user = doc.edit(1, "ααα\nRead the report".into()).unwrap();
        assert!(replace(&doc, 1, "ααα", "β").is_err(), "stale model edit");
        let read: Value = serde_json::from_str(&doc.call("PlanRead", &Map::new()).unwrap()).unwrap();
        assert_eq!(read["text"], user.text);
        assert_eq!(read["revision"], user.revision);
        replace(&doc, 2, "ααα", "β").unwrap();
        assert!(doc.edit(2, "stale editor".into()).is_err());
        assert!(doc.edit(3, "x".repeat(MAX_BYTES + 1)).is_err());
        assert_eq!(doc.snapshot(), Plan { revision: 3, text: "β\nRead the report".into(), saved: true });
    }

    #[test]
    fn plan_survives_a_busy_writer_model_change_compaction_undo_and_close() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        let open = || History::open(&path, "chat", dir.path(), "one", Default::default()).unwrap();
        let first = Arc::new(open().0);
        let doc = Document::new(Some(&first));
        let busy = first.in_use_for_test();
        doc.edit(0, "draft".into()).unwrap();
        assert!(!doc.edit(1, "review".into()).unwrap().saved);
        assert!(!doc.snapshot().saved);
        drop(busy);
        let second =
            Arc::new(first.replace_writer("two", dir.path(), None, None, Default::default(), |h, _| Ok(h)).unwrap());
        let next = Document::new(Some(&second));
        assert_eq!(next.snapshot(), Plan { revision: 2, text: "review".into(), saved: true });
        assert!(doc.edit(2, "retired writer".into()).is_err());
        second.message(&Message::user().with_id("start").with_text("task"), None).unwrap();
        second.cut("start").unwrap();
        second.change(&ConversationEffect::ReplaceConversation(Conversation::empty())).unwrap();
        second.close_writer();
        let (last, conversation) = open();
        assert!(conversation.messages().is_empty());
        assert_eq!(last.plan.held().clone(), next.snapshot());
        let file = std::fs::read_to_string(&path).unwrap();
        let plan = file
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|r| r["type"] == "native-plan")
            .unwrap();
        assert_eq!(plan["sessionId"], "chat");
        assert!(!crate::redact::Redactor::can_hide(&crate::Secret::new("native-plan")));
    }

    #[test]
    fn plan_failed_save_prevents_switch_and_a_takeover_reloads_the_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        let open = || Arc::new(History::open(&path, "chat", dir.path(), "one", Default::default()).unwrap().0);
        let first = open();
        let reader = open();
        let doc = Document::new(Some(&first));
        let other = Document::new(Some(&reader));
        assert!(other.edit(0, "read only".into()).is_err());
        *first.broken.held() = Some("native-plan".into());
        let (tx, rx) = std::sync::mpsc::channel();
        doc.set_wake(Arc::new(move || {
            let _ = tx.send(());
        }));
        doc.edit(0, "keep this".into()).unwrap();
        for _ in 0..2 {
            rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        }
        assert!(!doc.snapshot().saved);
        assert!(first.replace_writer("two", dir.path(), None, None, Default::default(), |h, _| Ok(h)).is_err());
        *first.broken.held() = None;
        doc.edit(1, "keep this".into()).unwrap();
        first.close_writer();
        assert!(reader.take_writer(|_, _| Ok(())).unwrap().is_some());
        assert_eq!(other.snapshot(), Plan { revision: 1, text: "keep this".into(), saved: true });
    }

    #[test]
    fn plan_expanded_by_late_key_masking_stays_unsaved_until_shortened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        let open = || History::open(&path, "chat", dir.path(), "one", Default::default()).unwrap().0;
        let file = Arc::new(open());
        let doc = Document::new(Some(&file));
        let busy = file.in_use_for_test();
        let key = "test-123";
        doc.edit(0, format!("{key}{}", "x".repeat(MAX_BYTES - key.len()))).unwrap();
        file.shared().held().add(&crate::Secret::new(key));
        drop(busy);

        assert!(file.replace_writer("two", dir.path(), None, None, Default::default(), |h, _| Ok(h)).is_err());
        let pending = doc.snapshot();
        assert!(!pending.saved);
        assert!(pending.text.len() > MAX_BYTES);
        doc.edit(pending.revision, "shortened".into()).unwrap();
        file.close_writer();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains(key));
        assert_eq!(saved.matches("native-plan").count(), 1);
        assert_eq!(*open().plan.held(), Plan { revision: 2, text: "shortened".into(), saved: true });
    }

    #[test]
    fn plan_masks_a_key_formed_at_an_edit_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.jsonl");
        let key = "fixture-secret-plan";
        let keys = crate::redact::Redactor::new(&crate::Secret::new(key));
        let file = Arc::new(History::open(&path, "chat", dir.path(), "one", keys).unwrap().0);
        let doc = Document::new(Some(&file));
        doc.edit(0, "fixture-old".into()).unwrap();
        replace(&doc, 1, "old", "secret-plan").unwrap();
        file.close_writer();
        assert!(!doc.snapshot().text.contains(key));
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("native-plan") && !saved.contains(key));
    }

    #[test]
    fn plan_copy_fork_keeps_only_the_saved_revision_before_the_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.jsonl");
        let target = dir.path().join("fork.jsonl");
        let source = Arc::new(History::open(&path, "source", dir.path(), "one", Default::default()).unwrap().0);
        let doc = Document::new(Some(&source));
        let (tx, rx) = std::sync::mpsc::channel();
        doc.set_wake(Arc::new(move || {
            let _ = tx.send(());
        }));
        for (revision, title) in ["obsolete", "at fork", "later"].into_iter().enumerate() {
            doc.edit(revision as u64, title.into()).unwrap();
            for _ in 0..2 {
                rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            }
            assert!(doc.snapshot().saved);
            source.message(&Message::user().with_id(title).with_text("question"), None).unwrap();
        }
        source.close_writer();
        History::fork_before(&path, &target, "fork", "at fork").unwrap();
        let fork = History::open(&target, "fork", dir.path(), "one", Default::default()).unwrap().0;
        assert_eq!(*fork.plan.held(), Plan { revision: 2, text: "at fork".into(), saved: true });
        let raw = std::fs::read_to_string(target).unwrap();
        assert_eq!(raw.matches("native-plan").count(), 1);
        assert!(!raw.contains("later"));
        assert!(!raw.contains("source"));
    }

    #[test]
    fn plan_copy_handover_saves_the_revision_before_the_first_prompt() {
        use crate::{Config, Format, Secret, Session};
        let dir = tempfile::tempdir().unwrap();
        let open = |name: &str, key: &str| {
            let mut cfg = Config::new(Format::Anthropic, "http://127.0.0.1", Secret::new(key), "sonnet");
            cfg.cwd = dir.path().to_owned();
            cfg.claude_home = None;
            cfg.rules.write().unwrap().plan = true;
            Session::open_file(name, cfg, &dir.path().join(format!("{name}.jsonl")), Arc::new(|| {})).unwrap()
        };
        let source = open("source", "source-secret");
        source.edit_plan(0, "obsolete".into()).unwrap();
        source.edit_plan(1, "read next-secret".into()).unwrap();
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !source.current_plan().unwrap().saved {
            assert!(std::time::Instant::now() < limit);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let preview = open("preview", "preview-secret");
        assert!(source.copy_plan_to(&preview, 1).is_err());
        assert_eq!(preview.current_plan().unwrap(), Plan::empty());
        source.copy_plan_to(&preview, 2).unwrap();
        assert_eq!(source.current_plan(), preview.current_plan());
        assert!(source.copy_plan_to(&preview, 2).is_err());
        assert!(!source.is_closed());
        preview.close();
        let path = dir.path().join("preview.jsonl");
        let reopened = open("reopened", "other-secret");
        assert!(reopened.copy_plan_from_history(&path, "another").is_err());
        reopened.copy_plan_from_history(&path, "preview").unwrap();
        assert_eq!(source.current_plan(), reopened.current_plan());

        let failed = open("failed", "failed-secret");
        failed.fail_history_on(Some("native-plan"));
        assert!(source.handover_to(source.version(), &failed).is_err());
        assert!(!source.is_closed());
        assert_eq!(source.current_plan().unwrap().text, "read next-secret");
        assert_eq!(failed.current_plan().unwrap(), Plan::empty());
        let next = open("next", "next-secret");
        source.handover_to(source.version(), &next).unwrap();
        let expected = Plan { revision: 2, text: "read [key removed]".into(), saved: true };
        assert_eq!(next.current_plan().unwrap(), expected);
        assert!(next.shown().is_empty());
        next.close();
        assert!(!std::fs::read_to_string(dir.path().join("next.jsonl")).unwrap().contains("next-secret"));
        assert_eq!(open("next", "next-secret").current_plan().unwrap(), expected);
    }
}
