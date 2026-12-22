//! What Sandbox mode runs unasked because the sandbox holds it.

#[cfg(test)]
mod tests {
    use super::super::Rules;
    use crate::command_safety::Shell;
    use serde_json::json;

    fn sandbox_mode() -> Rules {
        Rules { auto: true, sandbox_mode: true, ..Rules::default() }
    }

    #[test]
    fn web_tools_run_with_the_network_on_and_mcp_tools_ask() {
        let dir = tempfile::tempdir().unwrap();
        let mut rules = sandbox_mode();
        let allows = |r: &Rules, name: &str| {
            r.allows(dir.path(), Shell::here(), name, &json!({"url": "https://example.com", "query": "x"}))
        };
        assert!(!allows(&rules, "WebFetch") && !allows(&rules, "WebSearch"));
        rules.auto_network = true;
        assert!(allows(&rules, "WebFetch") && allows(&rules, "WebSearch"));
        assert!(!allows(&rules, "mcp__server__tool"));
        // Not for another mode with the switch left on, nor for the headless binary's auto mode.
        assert!(!allows(&Rules { auto: false, sandbox_mode: false, ..rules.clone() }, "WebFetch"));
        assert!(!allows(&Rules { sandbox_mode: false, ..rules }, "WebSearch"));
    }
}
