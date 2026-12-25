//! Only the user's explicit send can request a shell command. A retry must be reviewed first.
use super::{Inner, PromptText, SendState, Update};

impl Inner {
    pub(super) fn box_command(&mut self, id: String, text: PromptText) {
        let behind = self.sent_behind(&id);
        let held = self.hold_after_save.iter().position(|w| *w == id);
        let reason = if text.unavailable || !text.pictures.is_empty() {
            "Remove pictures before running a command.".to_owned()
        } else if held.is_some()
            || behind.is_some()
            || !self.line.is_empty()
            || self.changing_target()
            || self.goal_may_call()
            || self.stopping
            || self.revert_hold.is_some()
            || !self.status.asks.is_empty()
        {
            "Wait for the chat to be idle before running a command.".to_owned()
        } else {
            match self.session.try_box_command(id.clone(), text.full.clone()) {
                Ok(true) => {
                    self.set_outgoing(&id, text, SendState::Sending);
                    self.meter.accepted_sends.lock().unwrap().push(id);
                    self.start_turn();
                    return;
                }
                Ok(false) => {
                    self.drop_recorded();
                    return;
                }
                Err(error) => error.to_string(),
            }
        };
        if let Some(i) = held {
            self.hold_after_save.remove(i);
        }
        self.notice(&reason);
        self.early.push(Update::PutBack { id, text });
    }
}

#[cfg(test)]
mod tests {
    use crate::native_chat::{Command, ModelRef, NativePort, Port, Update};
    use claude_switch_agent::fake::FakeModel;
    use claude_switch_agent::{Config, Format, Secret, Session};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn composer_command_asks_and_returns_another_command_while_busy() {
        let model = FakeModel::start(Vec::new());
        let dir = crate::testing::Scratch::created("native-command");
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::default(), "sonnet");
        config.cwd = dir.to_path_buf();
        config.claude_home = None;
        let session = Session::open("native", config, Default::default(), Arc::new(|| {})).unwrap();
        let handle = session.handle();
        let target = ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None };
        let port = NativePort::new(session, target, None, Default::default(), Arc::new(|| {}));
        assert!(port.send(Command::Send { operation: 1, id: "first".into(), text: "!echo ran > proof".into() }));
        let deadline = Instant::now() + Duration::from_secs(20);
        while !handle.is_asking() {
            assert!(Instant::now() < deadline, "no permission card");
            assert!(model.model_requests().is_empty());
            std::thread::sleep(Duration::from_millis(10));
        }
        port.drain();
        assert!(port.send(Command::Send { operation: 2, id: "later".into(), text: "!echo later".into() }));
        assert!(
            port.drain()
                .iter()
                .any(|u| matches!(u, Update::PutBack { id, text } if id == "later" && text.full == "!echo later"))
        );
        assert!(handle.is_asking());
        assert!(!dir.join("proof").exists());
        assert!(model.model_requests().is_empty());
        handle.stop();
    }
}
