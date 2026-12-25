//! A child owns its usage journal. Read each referenced journal once, not once per Task or resume.
//! Undo changes the conversation, not what was already spent. Forks inherit only the charges
//! attached to the copied prefix and write them into the fork, without copying any live work.
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{CHILD_TYPE, COST_TYPE, ChildRecord, OWN_TYPE, parse_claude_usage};

pub(super) const TYPE: &str = "native-child-cost";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChildCost {
    pub nanos: u64,
    pub count: usize,
    pub estimated: Option<bool>,
}

#[derive(Default)]
pub(crate) struct Tally {
    ids: HashSet<String>,
    total: ChildCost,
    /// What is noted while a worker reads the journals again ([`Tally::rereading`]).
    since: Option<Box<Tally>>,
}

/// One for the session and those that replace it on another model: a subagent that still reports
/// to the session before is counted too.
pub(crate) type Shared = std::sync::Arc<crate::panics::Mutex<Tally>>;

impl Tally {
    pub(crate) fn note(&mut self, id: &str, nanos: Option<u64>) {
        if self.ids.insert(id.to_owned()) {
            self.total.count += 1;
        }
        match nanos {
            Some(nanos) => {
                self.total.nanos = self.total.nanos.saturating_add(nanos);
                self.total.estimated.get_or_insert(true);
            }
            None => self.total.estimated = Some(false),
        }
        if let Some(since) = &mut self.since {
            since.note(id, nanos);
        }
    }

    /// The journals are read again up to now, and [`Self::reread`] takes what they say. Until
    /// then this goes on from what it had.
    pub(crate) fn rereading(&mut self) {
        self.since = Some(Box::default());
    }

    pub(crate) fn reread(&mut self, mut read: Self) {
        if let Some(since) = self.since.take() {
            read.ids.extend(since.ids);
            read.total = ChildCost {
                nanos: read.total.nanos.saturating_add(since.total.nanos),
                count: read.ids.len(),
                estimated: match (read.total.estimated, since.total.estimated) {
                    (Some(false), _) | (_, Some(false)) => Some(false),
                    (read, since) => read.or(since),
                },
            };
        }
        *self = read;
    }

    pub(crate) fn total(&self) -> ChildCost {
        self.total
    }

    pub(super) fn read(charges: &[Charge], catalogue: &str) -> Self {
        let mut tally = Self::default();
        for charge in charges {
            let nanos = charge.nanos.or_else(|| {
                let (model, raw) = charge.legacy.as_ref()?;
                price(catalogue, model, &parse_claude_usage(raw)?)
            });
            tally.note(&charge.child, nanos);
        }
        tally
    }
}

pub(crate) fn price(catalogue: &str, model: &str, usage: &crate::Usage) -> Option<u64> {
    crate::probe::estimate_cost(catalogue, model, usage).map(|usd| (usd * 1e9).round() as u64)
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Charge {
    child: String,
    at: Option<String>,
    nanos: Option<u64>,
    legacy: Option<(String, Value)>,
}

impl Charge {
    pub(super) fn from_archive(record: &Value) -> Option<Self> {
        if record["type"] != TYPE {
            return None;
        }
        Self::deserialize(&record["charge"]).ok()
    }

    pub(super) fn before(&self, cutoff: Option<&str>) -> bool {
        cutoff.is_none_or(|cutoff| self.at.as_deref().is_none_or(|at| at <= cutoff))
    }

    fn from_journal(child: &str, record: &Value) -> Option<Self> {
        let mut charge =
            Self { child: child.to_owned(), at: time(record).map(str::to_owned), nanos: None, legacy: None };
        if record["type"] == COST_TYPE || (record["type"] == OWN_TYPE && record["op"] == "cost") {
            charge.nanos = record["nanos"].as_u64();
        } else if record["type"] == "assistant" || record["native_cost_tracked"] == true {
            charge.nanos = record["native_cost_nanos"].as_u64();
            if charge.nanos.is_none() && record["native_cost_tracked"] != true {
                let usage = &record["message"]["usage"];
                parse_claude_usage(usage)?;
                charge.legacy = Some((record["message"]["model"].as_str()?.to_owned(), usage.clone()));
            }
        } else {
            return None;
        }
        Some(charge)
    }
}

/// The message's record has its price, or says that there was none.
pub(super) fn priced(record: &Value) -> bool {
    record["native_cost_tracked"] == true || record["type"] == "assistant" && record["native_cost_nanos"].is_u64()
}

/// The model and usage of an answer from before its price was saved with it: a copy has them in
/// [`USAGE`] on the message or on a charge of its own, as its own model may be another.
const USAGE: &str = "native_cost_usage";

pub(super) fn unpriced(record: &Value) -> Option<(String, crate::Usage)> {
    let answer = match &record[USAGE] {
        Value::Null if record["type"] != "assistant" => return None,
        Value::Null => &record["message"],
        kept => kept,
    };
    Some((answer["model"].as_str()?.to_owned(), parse_claude_usage(&answer["usage"])?))
}

/// A message of a journal with what it cost, or a charge beside the messages.
pub(super) struct Payment {
    pub(super) message: Option<String>,
    /// As a record of [`COST_TYPE`].
    pub(super) charge: Option<Value>,
}

impl Payment {
    /// Writes the charge as one beside the messages.
    pub(super) fn write(&mut self, mut output: impl Write, session: &str) -> io::Result<()> {
        let Some(mut charge) = self.charge.take() else { return Ok(()) };
        charge["sessionId"] = json!(session);
        serde_json::to_writer(&mut output, &charge).map_err(io::Error::other)?;
        output.write_all(b"\n")
    }
}

/// What a journal says was paid, in its order, for what [`super::read`] counts.
pub(super) fn payments(journal: &[u8]) -> Vec<Payment> {
    let mut out = Vec::new();
    let mut end = 0;
    for line in journal.split_inclusive(|b| *b == b'\n') {
        let at = end;
        end += line.len() as u64;
        let Ok(mut record) = serde_json::from_slice::<Value>(line) else { continue };
        if !line.ends_with(b"\n") || !claude_switch_core::transcript::native_record_at(&record, at) {
            continue;
        }
        if record["type"] == COST_TYPE || (record["type"] == OWN_TYPE && record["op"] == "cost") {
            record["type"] = json!(COST_TYPE);
            out.push(Payment { message: None, charge: Some(record) });
        } else if let Some(id) = record["native"]["id"].as_str() {
            let mut charge =
                json!({"type": COST_TYPE, "nanos": record["native_cost_nanos"], "timestamp": time(&record)});
            if !priced(&record) {
                let answer = if record[USAGE].is_null() { &record["message"] } else { &record[USAGE] };
                charge[USAGE] = json!({"model": answer["model"], "usage": answer["usage"]});
            }
            let paid = priced(&record) || unpriced(&record).is_some();
            out.push(Payment { message: Some(id.to_owned()), charge: paid.then_some(charge) });
        }
    }
    out
}

/// Puts what a message cost on its record in a copy. Usage that has no charge here was counted
/// elsewhere.
pub(super) fn keep(record: &mut Value, charge: Option<Value>) {
    match charge {
        Some(charge) if !charge[USAGE].is_null() => record[USAGE] = charge[USAGE].clone(),
        Some(charge) => {
            record["native_cost_tracked"] = json!(true);
            record["native_cost_nanos"] = charge["nanos"].clone();
        }
        None if unpriced(record).is_some() => {
            record["native_cost_tracked"] = json!(true);
            record["native_cost_nanos"] = json!(0);
        }
        None => {}
    }
}

pub(super) fn time(record: &Value) -> Option<&str> {
    record["nativeCostAt"].as_str().or_else(|| record["timestamp"].as_str())
}

pub(super) fn write(mut output: impl Write, session: &str, charges: &[Charge]) -> io::Result<()> {
    for charge in charges {
        serde_json::to_writer(&mut output, &json!({"type":TYPE,"sessionId":session,"charge":charge}))
            .map_err(io::Error::other)?;
        output.write_all(b"\n")?;
    }
    Ok(())
}

/// Only follow recorded child IDs in real local journal directories. Use the run identities for
/// new records and a timestamp cutoff for old journals, which did not record their run identity.
pub(super) fn collect(path: &Path, children: &[ChildRecord], cutoff: Option<&str>, charges: &mut Vec<Charge>) {
    #[cfg(test)]
    READS.set(READS.get() + 1);
    let mut next = vec![(path.to_path_buf(), children.to_vec())];
    let mut visited = HashSet::new();
    while let Some((parent, records)) = next.pop() {
        if records.is_empty() {
            continue;
        }
        let dir = parent.with_extension("agents");
        if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
            continue;
        }
        let mut runs = HashMap::<_, HashSet<_>>::new();
        for child in &records {
            runs.entry(child.id.as_str()).or_default().insert((child.launch.as_str(), child.call.as_str()));
        }
        for (child, runs) in runs {
            if child.is_empty() || child.contains(['/', '\\', ':']) {
                continue;
            }
            let path = dir.join(format!("{child}.jsonl"));
            if !visited.insert(path.clone())
                || !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
            {
                continue;
            }
            let Ok(file) = std::fs::File::open(&path) else { continue };
            let mut input = BufReader::new(file);
            let mut line = Vec::new();
            let mut nested = Vec::new();
            loop {
                line.clear();
                if input.read_until(b'\n', &mut line).is_err() || !line.ends_with(b"\n") {
                    break;
                }
                let Ok(record) = serde_json::from_slice::<Value>(&line) else { continue };
                if record["type"] == CHILD_TYPE {
                    if let Ok(c) = ChildRecord::deserialize(&record["child"])
                        && cutoff.is_none_or(|end| super::stamp(c.started_ms.max(0) as u64).as_str() <= end)
                    {
                        nested.push(c);
                    }
                    continue;
                }
                let run = record["nativeCostRun"][0].as_str().zip(record["nativeCostRun"][1].as_str());
                if cutoff.is_some() && run.is_some_and(|run| !runs.contains(&run)) {
                    continue;
                }
                if let Some(charge) = Charge::from_archive(&record).or_else(|| Charge::from_journal(child, &record))
                    && charge.before(cutoff)
                {
                    charges.push(charge);
                }
            }
            next.push((path, nested));
        }
    }
}

#[cfg(test)]
thread_local! {
    /// How often this thread read the journals: the window's must not.
    pub(crate) static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::History;

    /// What the session itself paid beside its answers (summaries, reviews) and before the branch
    /// point stays with the branch, once.
    #[test]
    fn a_fork_keeps_the_parents_extra_charges_from_the_copied_part() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let prompt = |id| {
            json!({"type":"user","timestamp":"2026-12-01T10:00:00.000Z","native":{"id":id},
            "message":{"role":"user","content":[{"type":"text","text":"go"}]}})
        };
        let rows = [
            prompt("first"),
            json!({"type":COST_TYPE,"nanos":5,"incomplete":false,"timestamp":"2026-12-01T10:00:01.000Z"}),
            json!({"type":OWN_TYPE,"op":"cost","nanos":7}),
            prompt("second"),
            json!({"type":COST_TYPE,"nanos":11,"incomplete":true,"timestamp":"2026-12-01T10:00:02.000Z"}),
            prompt("next"),
            json!({"type":COST_TYPE,"nanos":100,"incomplete":false,"timestamp":"2026-12-01T10:00:03.000Z"}),
        ];
        let root = dir.join("root.jsonl");
        std::fs::write(&root, rows.map(|row| format!("{row}\n")).concat()).unwrap();
        let cost = |path: &Path| {
            let (file, _) = History::open(path, "test", dir, "claude-sonnet-4-5", Default::default()).unwrap();
            file.recorded_cost("anthropic")
        };
        assert_eq!(cost(&root), (123, Some(false)));
        let (fork, again) = (dir.join("fork.jsonl"), dir.join("again.jsonl"));
        History::fork_before(&root, &fork, "fork", "next").unwrap();
        assert_eq!(cost(&fork), (23, Some(false)));
        History::fork_before(&fork, &again, "again", "second").unwrap();
        assert_eq!(cost(&again), (12, Some(true)));
    }

    /// A copy holds only the messages that still count, but says what the whole session cost, and a
    /// branch of the copy what the same branch of the session does.
    #[test]
    fn a_copy_costs_what_its_source_did_and_its_answers_keep_their_price() {
        use oi_kit_agent::operation::ConversationEffect;
        use oi_kit_provider_types::conversation::message::Message;
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let (model, other) = ("claude-haiku-4-5", "claude-sonnet-4-5");
        let open = |path: &Path| History::open(path, "test", dir, model, Default::default()).unwrap().0;
        let source = dir.join("source.jsonl");
        let history = open(&source);
        let turn = |n: usize| {
            history.message(&Message::user().with_id(format!("u{n}")).with_text("go"), None).unwrap();
            history.message(&Message::assistant().with_id(format!("a{n}")).with_text("done"), None).unwrap();
        };
        turn(1);
        turn(2);
        history.cut("u2").unwrap();
        turn(3);
        turn(4);
        // As a compaction leaves an answer it covers.
        history
            .change(&ConversationEffect::SetMessageVisibility {
                message_id: "a1".into(),
                user_visible: true,
                agent_visible: false,
            })
            .unwrap();
        drop(history);
        let mut out = String::new();
        for line in std::fs::read_to_string(&source).unwrap().lines() {
            let mut record: Value = serde_json::from_str(line).unwrap();
            // The lines move, and the undo with them.
            record.as_object_mut().unwrap().remove("replacesAt");
            let id = record["native"]["id"].as_str().unwrap_or_default().to_owned();
            if let Some((_, nanos)) = [("a1", 5), ("a3", 17)].iter().find(|(a, _)| *a == id) {
                record["native_cost_tracked"] = json!(true);
                record["native_cost_nanos"] = json!(nanos);
            }
            // From before the price was saved with the answer: one undone, of another model, and one kept.
            if id == "a2" || id == "a4" {
                record["message"]["usage"] = json!({"input_tokens": 1000, "output_tokens": 10});
            }
            if id == "a2" {
                record["message"]["model"] = json!(other);
            }
            out += &format!("{record}\n");
            match id.as_str() {
                "a1" => out += &format!("{}\n", json!({"type":OWN_TYPE,"op":"cost","nanos":7})),
                "a3" => out += &format!("{}\n", json!({"type":COST_TYPE,"nanos":11,"incomplete":false})),
                _ => {}
            }
        }
        std::fs::write(&source, out).unwrap();
        let cost = |path: &Path| open(path).recorded_cost("anthropic");
        let usage = crate::Usage { input: 1000, output: 10, ..Default::default() };
        let [last, undone] = [model, other].map(|model| price("anthropic", model, &usage).unwrap());
        assert_ne!(last, undone);
        assert_eq!(cost(&source), (5 + 7 + undone + 17 + 11 + last, Some(true)));
        let mut from = source.clone();
        for name in ["copy", "copy-of-the-copy"] {
            let copy = dir.join(format!("{name}.jsonl"));
            History::copy_effective(&from, &copy, name, "source", dir, Some(model)).unwrap();
            assert_eq!(cost(&copy), cost(&source), "{name}");
            let text = std::fs::read_to_string(&copy).unwrap();
            let answer = text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap());
            let answer = answer.into_iter().find(|r| r["native"]["id"] == "a3").unwrap();
            assert_eq!(answer["native_cost_nanos"], 17, "{name}");
            for prompt in ["u3", "u4"] {
                let branch = |path: &Path, name: &str| {
                    let target = dir.join(format!("{name}-{prompt}.jsonl"));
                    History::fork_before(path, &target, "branch", prompt).unwrap();
                    cost(&target)
                };
                assert_eq!(branch(&copy, name), branch(&source, &format!("source-{name}")), "{name} {prompt}");
            }
            from = copy;
        }
    }

    #[test]
    fn saved_subagent_charges_count_once_through_a_fork_and_undo() {
        fn journal(path: &Path, rows: &[Value]) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut out = std::fs::File::create(path).unwrap();
            for row in rows {
                writeln!(out, "{row}").unwrap();
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let root = dir.join("root.jsonl");
        let fork = dir.join("fork.jsonl");
        let fork_again = dir.join("again.jsonl");
        let child = root.with_extension("agents").join("child.jsonl");
        let nested = child.with_extension("agents").join("nested.jsonl");
        let at = super::super::stamp;
        let task = |id, launch, time| {
            json!({"type":CHILD_TYPE,"child":{
                "id":id,"launch":launch,"call":"task","kind":"general-purpose","title":"Task",
                "model":"claude-haiku-4-5","started_ms":time
            }})
        };
        let root_row = |id, ms| {
            json!({"type":"user","timestamp":at(ms),"native":{"id":id},
            "message":{"role":"user","content":[{"type":"text","text":"go"}]}})
        };
        journal(
            &root,
            &[
                root_row("first", 1),
                task("child", "one", 2),
                task("child", "one", 2),
                root_row("second", 10),
                task("child", "two", 11),
                json!({"type":OWN_TYPE,"op":"cut","before":"second"}),
                root_row("next", 20),
            ],
        );
        journal(
            &child,
            &[
                json!({"type":"assistant","timestamp":at(3),"message":{
                    "model":"claude-haiku-4-5","usage":{"input_tokens":1000,"output_tokens":10}
                }}),
                task("nested", "nested-run", 4),
                json!({"type":COST_TYPE,"nanos":17,"nativeCostAt":at(6),"nativeCostRun":["one","task"]}),
                json!({"type":"assistant","nativeCostAt":at(12),"nativeCostRun":["two","task"],
                "native_cost_tracked":true,"native_cost_nanos":19}),
            ],
        );
        journal(&nested, &[json!({"type":"assistant","timestamp":at(5),"native_cost_tracked":true})]);
        let read = |path: &Path| {
            let (file, _) = History::open(path, "test", dir, "claude-sonnet-4-5", Default::default()).unwrap();
            let records = file.children.lock().unwrap();
            file.read_child_costs(&records, "anthropic").total()
        };
        let legacy =
            price("anthropic", "claude-haiku-4-5", &crate::Usage { input: 1000, output: 10, ..Default::default() })
                .unwrap();
        assert_eq!(read(&root), ChildCost { nanos: legacy + 17 + 19, count: 2, estimated: Some(false) });
        History::fork_before(&root, &fork, "fork", "next").unwrap();
        History::fork_before(&fork, &fork_again, "again", "second").unwrap();
        std::fs::remove_dir_all(root.with_extension("agents")).unwrap();
        assert_eq!(read(&fork).nanos, legacy + 17 + 19);
        assert_eq!(read(&fork_again), ChildCost { nanos: legacy + 17, count: 2, estimated: Some(false) });
    }
}
