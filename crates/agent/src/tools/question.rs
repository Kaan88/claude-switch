//! AskUserQuestion: questions for the user with choices, in Claude Code's input shape. The call
//! asks like Write does, but the window shows it as a form, and the user's answers become the
//! call's result (`Answer::Reply`). The handler itself only runs when no window answered.

use serde_json::{Value, json};

use super::{Context, Handler, Output};

pub const NAME: &str = "AskUserQuestion";

/// Limits, as Claude Code's tool has them.
pub const MAX_QUESTIONS: usize = 4;
pub const MAX_OPTIONS: usize = 4;

pub struct AskUserQuestion;

/// One question as the model asked it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub question: String,
    pub header: String,
    pub options: Vec<(String, String)>,
    pub multi: bool,
}

/// The questions of a call's input, or why they cannot be shown.
pub fn questions(input: &Value) -> Result<Vec<Question>, String> {
    let list = input["questions"].as_array().ok_or("questions is required.")?;
    if list.is_empty() || list.len() > MAX_QUESTIONS {
        return Err(format!("Ask 1 to {MAX_QUESTIONS} questions."));
    }
    let mut out = Vec::new();
    for (i, q) in list.iter().enumerate() {
        let text = |k: &str| q[k].as_str().map(str::trim).unwrap_or_default().to_owned();
        let question = text("question");
        if question.is_empty() {
            return Err(format!("Question {} has no text.", i + 1));
        }
        let options: Vec<(String, String)> = q["options"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|o| {
                let s = |k: &str| o[k].as_str().map(str::trim).unwrap_or_default().to_owned();
                let mut description = s("description");
                if let Some(preview) = o["preview"].as_str().filter(|p| !p.trim().is_empty()) {
                    if !description.is_empty() {
                        description.push('\n');
                    }
                    description.push_str("Preview\n");
                    description.push_str(preview);
                }
                (s("label"), description)
            })
            .filter(|(label, _)| !label.is_empty())
            .collect();
        if options.len() < 2 || options.len() > MAX_OPTIONS {
            return Err(format!("Question {} needs 2 to {MAX_OPTIONS} options with labels.", i + 1));
        }
        out.push(Question { question, header: text("header"), options, multi: q["multiSelect"] == true });
    }
    Ok(out)
}

/// The call's result for the user's answers, one per question in order; a question left
/// unanswered is said so.
pub fn reply(questions: &[Question], answers: &[Vec<String>]) -> String {
    let mut parts = Vec::new();
    for (i, q) in questions.iter().enumerate() {
        let a = answers.get(i).filter(|a| !a.is_empty()).map(|a| a.join(", "));
        parts.push(format!("\"{}\"=\"{}\"", q.question, a.as_deref().unwrap_or("(no answer)")));
    }
    format!(
        "The user has answered your questions: {}. You can now continue with the user's answers in mind.",
        parts.join(", ")
    )
}

impl Handler for AskUserQuestion {
    fn name(&self) -> &'static str {
        NAME
    }

    fn description(&self) -> &'static str {
        "Asks the user 1 to 4 questions, each with 2 to 4 choices, and waits for the answers. Use it when \
         a choice is the user's to make and the work cannot go on well without it, not for things you can \
         find out yourself. The user can always give an answer of their own instead of a choice. Put the \
         choice you suggest first and end its label with \"(Recommended)\"."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_QUESTIONS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": {"type": "string", "description": "The whole question, ending with a question mark"},
                            "header": {"type": "string", "description": "A short label for it, at most 12 characters"},
                            "options": {
                                "type": "array",
                                "minItems": 2,
                                "maxItems": MAX_OPTIONS,
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "label": {"type": "string", "description": "The choice, in 1 to 5 words"},
                                        "description": {"type": "string", "description": "What it means or costs"},
                                        "preview": {"type":"string", "description":"Optional example shown below the choice"}
                                    },
                                    "required": ["label", "description"],
                                    "additionalProperties": false
                                }
                            },
                            "multiSelect": {"type": "boolean", "description": "Whether several choices can be picked"}
                        },
                        "required": ["question", "header", "options", "multiSelect"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["questions"],
            "additionalProperties": false
        })
    }

    fn call(&self, _cx: &Context, input: &serde_json::Map<String, Value>) -> Output {
        questions(&Value::Object(input.clone()))?;
        Err("No one could answer the questions here. Go on with what you know, and say what you assumed.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(n_options: usize) -> Value {
        let options: Vec<Value> =
            (0..n_options).map(|i| json!({"label": format!("Pick {i}"), "description": "d"})).collect();
        json!({"questions": [{"question": "Which one?", "header": "Choice", "options": options, "multiSelect": false}]})
    }

    #[test]
    fn questions_are_read_and_checked() {
        let q = questions(&input(2)).unwrap();
        assert_eq!(q[0].options[1].0, "Pick 1");
        assert!(questions(&input(1)).is_err());
        assert!(questions(&input(5)).is_err());
        assert!(questions(&json!({"questions": []})).is_err());
    }

    #[test]
    fn the_reply_names_each_question_and_its_answer() {
        let q = questions(&input(3)).unwrap();
        let text = reply(&q, &[vec!["Pick 0".into(), "mine".into()]]);
        assert!(text.contains("\"Which one?\"=\"Pick 0, mine\""), "{text}");
        assert!(reply(&q, &[]).contains("(no answer)"));
    }
}
