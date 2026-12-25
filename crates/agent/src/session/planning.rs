//! An edit can race a model response. A decision may only concern the saved document
//! that was visible when the user pressed the button, after the turn has ended.
use super::{Session, Submission, When};
use crate::plan::Plan;

impl Session {
    pub fn has_plan_document(&self) -> bool {
        self.inner.plan.snapshot().revision != 0
    }

    pub fn current_plan(&self) -> Option<Plan> {
        if !self.rules().read().unwrap().plan {
            return None;
        }
        let mut plan = self.inner.plan.snapshot();
        plan.text = self.mask_text(&plan.text);
        Some(plan)
    }

    pub fn edit_plan(&self, revision: u64, text: String) -> Result<Plan, String> {
        let text = self.mask_text(&text);
        let state = self.inner.state.lock().unwrap();
        if state.closed || state.suspended() || state.handing_over || !self.rules().read().unwrap().plan {
            return Err("This chat cannot edit the plan right now.".into());
        }
        self.inner.plan.edit(revision, text)
    }

    pub fn can_change_plan_mode(&self) -> bool {
        self.is_at_rest()
            && !self.is_suspended()
            && !self.is_read_only()
            && !self.has_pending_news()
            && !self.has_active_children()
            && !self.has_running_calls()
            && self.shells().iter().all(|job| job.ended.is_some())
            && !self.workflows().iter().any(|flow| flow.state == crate::workflows::FlowState::Running)
            && self.inner.plan.snapshot().saved
    }

    pub fn review_plan(&self, revision: u64) -> Option<Plan> {
        let plan = self.current_plan()?;
        (plan.revision == revision && plan.saved && !plan.text.trim().is_empty() && self.can_change_plan_mode())
            .then_some(plan)
    }

    /// Explicit review decisions have the same budget and refusal semantics as a user prompt.
    fn decision(&self, revision: u64, accepting: bool, text: String) -> bool {
        let action = if accepting { "accept" } else { "reject" };
        let submission = Submission {
            id: format!("plan-{action}-{}", uuid::Uuid::new_v4()),
            prompt: self.mask_text(&text).into(),
            own: true,
            typed: super::Typed::default(),
            queued: false,
            tells: Vec::new(),
            after_goal: None,
        };
        self.submit_inner(submission, None, When::PlanDecision { revision, accepting })
            .is_ok_and(Option::unwrap_or_default)
    }

    pub fn start_reviewed_plan(&self, revision: u64, mode: &str) -> bool {
        let plan = self.inner.plan.snapshot();
        if plan.revision != revision || plan.text.trim().is_empty() || !matches!(mode, "ask" | "edits") {
            return false;
        }
        self.decision(revision, true, format!("I accept this plan. Carry it out in {mode} mode.\n\n{}", plan.text))
    }

    pub fn reject_plan(&self, revision: u64, reason: &str) -> Result<(), String> {
        if reason.trim().is_empty() {
            return Err("Say what should change in the plan.".into());
        }
        self.review_plan(revision).ok_or("Review the latest saved plan after the turn finishes.")?;
        if self.decision(
            revision,
            false,
            format!(
                "Revise plan revision {revision} using PlanRead and PlanEdit. Stay in Plan mode. My feedback:\n{}",
                reason.trim()
            ),
        ) {
            Ok(())
        } else {
            Err("The chat could not take your feedback. The plan is unchanged.".into())
        }
    }
}
