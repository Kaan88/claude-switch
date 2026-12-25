//! The worker jobs a call's answer says it started: "started job_… on worker … (…)".

use claude_switch_core::bridge;

/// The most jobs one call is taken to have started.
const MAX_PER_CALL: usize = 32;

/// The jobs an answer says were started, with the worker each runs on.
pub(crate) fn started_jobs(text: &str) -> Vec<(String, Option<String>)> {
    let mut found: Vec<(String, Option<String>)> = Vec::new();
    for (at, _) in text.match_indices("started job_") {
        let rest = &text[at + "started ".len()..];
        let end = rest.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'));
        let id = &rest[..end.unwrap_or(rest.len())];
        if bridge::job_id(&format!("{id}.json")).is_none() || found.iter().any(|(j, _)| j == id) {
            continue;
        }
        let worker = rest[id.len()..].strip_prefix(" on worker ").and_then(|w| {
            let end = w.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/')));
            let name = w[..end.unwrap_or(w.len())].trim_end_matches(['.', ':']);
            (!name.is_empty()).then(|| name.to_owned())
        });
        found.push((id.to_owned(), worker));
        if found.len() == MAX_PER_CALL {
            break;
        }
    }
    found
}

#[test]
fn the_answer_names_valid_job_ids_once() {
    assert_eq!(
        started_jobs("started job_ab_1 on worker sol. started job_ab_1 again; started job_AB_2; started job_ab_3-x"),
        [("job_ab_1".to_owned(), Some("sol".to_owned())), ("job_ab_3-x".to_owned(), None)]
    );
}
