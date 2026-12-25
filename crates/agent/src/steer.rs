//! Messages sent while a turn runs go in between a step's tool results and the next model call,
//! so the model reads them before it goes on (after oi-kit's `steer.rs`, Apache-2.0).
//!
//! Through the owner's gateway, user text beside tool results ends the run that waits for them
//! and starts a fresh one; text that is nothing but `<system-reminder>` blocks goes into the run.
//! So the message is wrapped in one, and the window shows it unwrapped. A provider of the list
//! ([`crate::providers`]) has no such run: it gets the user's words as they are.

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::operation::{
    Emitter, Operation, OperationResult, applied, last_effective_role, messages_since_kickoff, not_applicable,
};
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::conversation::{Conversation, EffectiveRole};

const OPEN: &str = "<system-reminder>\nThe user sent this while you were working. Read it before you go on:\n\n";
const RELAYED: &str = "<system-reminder>\nThis arrived while you were working. Read it before you go on:\n\n";
const CLOSE: &str = "\n</system-reminder>";

/// The text the model reads for a message sent while it worked.
pub fn wrap(text: &str) -> String {
    format!("{OPEN}{text}{CLOSE}")
}

/// The user's own words of a stored message: a steered one unwrapped, any other as it is.
pub fn unwrap(text: &str) -> &str {
    text.strip_prefix(OPEN).or_else(|| text.strip_prefix(RELAYED)).and_then(|t| t.strip_suffix(CLOSE)).unwrap_or(text)
}

/// Takes the messages waiting behind the turn.
pub(crate) type Take = Arc<dyn Fn() -> Vec<crate::session::Submission> + Send + Sync>;

/// The note of the date and the git branch, when they changed since the newest one the model
/// reads ([`crate::prompt::fresh_note`]).
pub(crate) type Note = Arc<dyn Fn() -> Option<Message> + Send + Sync>;

/// Takes the message about background work that ended, when there is any (`crate::news`).
pub(crate) type News = Arc<dyn Fn() -> Option<Message> + Send + Sync>;

pub(crate) struct Steer {
    pub take: Take,
    pub news: News,
    pub note: Note,
    /// The gateway may be behind the endpoint: the message goes in wrapped.
    pub wrapped: bool,
}

#[async_trait]
impl<S, E> Operation<S, E> for Steer
where
    S: Send + Sync + 'static,
    E: From<Message> + Send + 'static,
{
    fn name(&self) -> &'static str {
        "steer"
    }

    async fn run(&self, _session: &S, conversation: &Conversation, emit: &Emitter) -> Result<OperationResult<E>> {
        // Only between a step's results and the next call; at the turn's end the session starts
        // the next turn with what waits.
        let messages = messages_since_kickoff(conversation)?;
        if !messages.last().is_some_and(Message::is_compaction_summary)
            && last_effective_role(messages)? != EffectiveRole::Tool
        {
            return not_applicable();
        }
        // The user's own words last: they are what the model should follow.
        let news = (self.news)().map(|m| E::from(emit.message(m)));
        let texts = (self.take)();
        if news.is_none() && texts.is_empty() {
            return not_applicable();
        }
        let words = |p: &crate::session::Submission| {
            if !self.wrapped {
                p.prompt.text.clone()
            } else if p.own {
                wrap(&p.prompt.text)
            } else {
                format!("{RELAYED}{}{CLOSE}", p.prompt.text)
            }
        };
        let mut messages: Vec<E> = news
            .into_iter()
            .chain(texts.iter().map(|p| E::from(emit.message(p.message(words(p)).with_steer()))))
            .collect();
        // After the user's words, as after a message that starts a turn: the turn may have run
        // over midnight, or a command may have changed the branch. It goes at the end, so the
        // start of the request stays as it was.
        messages.extend((self.note)().map(|note| E::from(emit.message(note))));
        applied(messages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_steered_message_unwraps_to_the_users_words() {
        assert_eq!(unwrap(&wrap("stop and use cargo")), "stop and use cargo");
        assert_eq!(unwrap(&format!("{RELAYED}check again{CLOSE}")), "check again");
        assert_eq!(unwrap("plain"), "plain");
        assert!(wrap("x").starts_with("<system-reminder>") && wrap("x").ends_with("</system-reminder>"));
    }
}
