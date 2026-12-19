//! TodoWrite: the agent's task list, in Claude Code's input shape, so the pane's Tasks panel and
//! Switch's transcript reader show it as they show Claude Code's. The list lives in the call's
//! input, which the conversation keeps; the tool itself only checks it.

use serde_json::{Value, json};

use super::{Context, Handler, Output};

/// At most this many items; a longer list is refused rather than cut.
pub const MAX_ITEMS: usize = 100;

pub struct TodoWrite;

impl Handler for TodoWrite {
    fn name(&self) -> &'static str {
        "TodoWrite"
    }

    fn description(&self) -> &'static str {
        "Replaces the task list for the current work, shown to the user beside the chat. Use it for work \
         of three or more steps: list the steps, keep exactly one in_progress while working, and mark each \
         completed as soon as it is done. Send the whole list every time."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "todos": {
                    "type": "array",
                    "description": "The whole updated list",
                    "items": {
                        "type": "object",
                        "properties": {
                            "content": {"type": "string", "minLength": 1, "description": "The step, as an order"},
                            "status": {"type": "string", "enum": ["pending", "in_progress", "completed"]},
                            "activeForm": {"type": "string", "minLength": 1, "description": "The step while it runs, as -ing"}
                        },
                        "required": ["content", "status", "activeForm"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["todos"],
            "additionalProperties": false
        })
    }

    fn call(&self, _cx: &Context, input: &serde_json::Map<String, Value>) -> Output {
        let todos = input.get("todos").and_then(Value::as_array).ok_or("todos is required: the whole list.")?;
        if todos.len() > MAX_ITEMS {
            return Err(format!("At most {MAX_ITEMS} items."));
        }
        let mut running = 0;
        let mut done = 0;
        for (i, t) in todos.iter().enumerate() {
            let content = t["content"].as_str().map(str::trim).unwrap_or_default();
            if content.is_empty() {
                return Err(format!("Item {} has no content.", i + 1));
            }
            match t["status"].as_str() {
                Some("in_progress") => running += 1,
                Some("completed") => done += 1,
                Some("pending") => {}
                _ => return Err(format!("Item {} needs a status: pending, in_progress or completed.", i + 1)),
            }
        }
        if running > 1 {
            return Err("Keep at most one item in_progress.".into());
        }
        Ok(format!(
            "The task list is updated: {} item{}, {done} done. Keep it current as you work.",
            todos.len(),
            if todos.len() == 1 { "" } else { "s" }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(v: Value) -> Output {
        let Value::Object(map) = v else { unreachable!() };
        TodoWrite.call(&Context::new(std::env::temp_dir()), &map)
    }

    #[test]
    fn a_list_is_checked_and_counted() {
        let ok = call(json!({"todos": [
            {"content": "Read the parser", "status": "completed", "activeForm": "Reading the parser"},
            {"content": "Fix the bug", "status": "in_progress", "activeForm": "Fixing the bug"}
        ]}));
        assert_eq!(ok.unwrap(), "The task list is updated: 2 items, 1 done. Keep it current as you work.");
        assert!(call(json!({"todos": [{"content": "", "status": "pending", "activeForm": "x"}]})).is_err());
        assert!(call(json!({"todos": [{"content": "a", "status": "later", "activeForm": "x"}]})).is_err());
        let two = json!({"todos": [
            {"content": "a", "status": "in_progress", "activeForm": "a"},
            {"content": "b", "status": "in_progress", "activeForm": "b"}
        ]});
        assert!(call(two).is_err());
        assert!(call(json!({})).is_err());
    }
}
