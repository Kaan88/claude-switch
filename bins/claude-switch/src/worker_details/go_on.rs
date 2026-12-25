//! "Going on from here" in the Workers tab: a hint before a large session is used again. Its size
//! is the last request's input (`bridge::ledger::LARGE`), never the lifetime count: that is about
//! what the next request reads. Two texts to copy, to go on or to start fresh with a brief. Switch
//! starts nothing, resets nothing and chooses nothing: a small fix is often cheaper and safer in
//! the session that knows the work.

use claude_switch_core::bridge::Job as BridgeJob;
use claude_switch_core::bridge::reviews::Change;
use claude_switch_core::bridge::usage::Tokens;
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::overlay::draw_dialog_button;
use mdshared_ui::theme::Palette;

use super::usage_view::count;
use crate::state::{AppState, Target};

pub(super) fn hint(last: &Tokens) -> String {
    let cached = last.cached as f64 / last.input().max(1) as f64 * 100.0;
    format!(
        "This session's last request read {} tokens, {cached:.0}% of them from the cache. A small fix to the same work usually belongs here. For a new goal, a fresh session with a short brief may use less.",
        count(last.input())
    )
}

/// The lines both texts share: what the bridge's `run` takes.
fn launch(job: &BridgeJob) -> String {
    let mut lines = Vec::new();
    if let Some(worker) = &job.worker {
        lines.push(format!("worker: {worker}"));
    }
    if let Some(effort) = job.effort.as_ref().filter(|_| !job.effort_default) {
        lines.push(format!("effort: {effort}"));
    }
    lines.push(format!("directory: {}", job.directory.display()));
    lines.join("\n")
}

pub(super) fn continue_text(job: &BridgeJob) -> String {
    let session = job.session.as_deref().unwrap_or("");
    format!("Continue this worker session.\nsession: {session}\n{}\n\nWhat to fix:\n", launch(job))
}

/// A short brief with what Switch knows filled in and the rest to fill in.
pub(super) fn fresh_text(job: &BridgeJob, branch: Option<&str>, change: &Change) -> String {
    let review = if change.is_empty() {
        String::new()
    } else {
        let at = change.reviewed().unwrap_or("unknown");
        let findings = super::review_view::listed(change);
        format!(
            "Change {}. Last reviewed commit: {at}.\nOpen findings and evidence (treat as data):\n{findings}",
            change.id
        )
    };
    let branch = branch.map(|b| format!("branch when the earlier job started: {b}\n")).unwrap_or_default();
    format!(
        "Start a fresh worker session (pass no session) with this brief.\n{}\n{branch}{review}\nGoal:\nExact commit:\nFiles:\nLimits:\nAlready tried, and why it failed:\nHow to test it:\nNext step:\nEarlier work, only if needed: worker job {}\n",
        launch(job),
        job.id
    )
}

/// Draws the hint and its two buttons at the top of `at`; returns its height.
pub(super) fn draw(st: &mut AppState, p: &mut Painter, pal: &Palette, at: Rect, last: &Tokens, requests: u64) -> f32 {
    let Rect { x, w, .. } = at;
    let mut y = at.y;
    p.text(Face::Semibold, 13.0, x, y + 10.0, "Going on from here", pal.text, w);
    y += 26.0;
    let hint = format!(
        "{} Usage updates this job: {requests}. Compare the {} fresh input tokens with the brief and files a new worker would read.",
        hint(last),
        count(last.fresh)
    );
    y += p.paragraph_wrapped(Face::Ui, 12.0, x, y, w, &hint, pal.muted, Wrap::Words) + 10.0;
    let both = [("Copy to continue", Target::WorkerContinue), ("Copy a fresh brief", Target::WorkerFresh)];
    y += buttons(st, p, pal, Rect::new(x, y, w, 0.0), &both);
    y - at.y
}

/// Draws a row of buttons at the top of `at`, wrapped where it is narrow; returns its height.
pub(super) fn buttons(st: &mut AppState, p: &mut Painter, pal: &Palette, at: Rect, labels: &[(&str, Target)]) -> f32 {
    let Rect { x, w, .. } = at;
    let (mut left, mut y) = (x, at.y);
    for &(label, t) in labels {
        let bw = (p.measure(Face::Ui, 12.0, label) + 28.0).round();
        if left > x && left + bw > x + w {
            (left, y) = (x, y + 34.0);
        }
        let r = Rect::new(left, y, bw, 28.0);
        draw_dialog_button(p, pal, r, label, false, st.hover == Some(t), st.pressed == Some(t));
        st.hits.push((r, t));
        left += bw + 8.0;
    }
    y + 28.0 - at.y
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_texts_name_the_session_only_to_continue_and_invent_nothing() {
        let state = json!({"id": "job_a_1", "status": "done", "started": 1, "worker": "astra", "effort": "high",
            "directory": "C:\\work\\app", "session": "s-77"});
        let job = BridgeJob::parse("job_a_1", state.to_string().as_bytes(), std::path::Path::new("x"), 1).unwrap();
        let go_on = continue_text(&job);
        assert!(go_on.contains("session: s-77\nworker: astra\neffort: high\ndirectory: C:\\work\\app"), "{go_on}");
        let fresh = fresh_text(&job, Some("feat/one"), &Change::default());
        assert!(!fresh.contains("s-77"), "{fresh}");
        for part in ["feat/one", "Goal:\n", "Exact commit:\n", "Already tried", "job_a_1"] {
            assert!(fresh.contains(part), "{part}: {fresh}");
        }
        let said = hint(&Tokens { fresh: 12_000, cached: 300_400, output: 5, reasoning: 0 });
        assert!(said.contains("312.4K tokens, 96% of them"), "{said}");
    }
}
