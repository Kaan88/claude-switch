//! A permission card describes the proposed call, without reading a file on the window thread.
use serde_json::Value;

/// The resource stays first. Every other argument is part of the scrollable review, including
/// flags such as replace_all. Only pass the copy that went through Session::mask_value.
pub(super) fn details(name: &str, masked: &Value) -> (Vec<String>, Vec<String>) {
    let Some(args) = masked.as_object() else { return (Vec::new(), vec![masked.to_string()]) };
    let primary = match name {
        "Bash" => "command",
        "Edit" | "Write" | "Read" => "file_path",
        "Glob" | "Grep" => "path",
        "WebFetch" => "url",
        "WebSearch" | "WebResearch" => "query",
        // MCP schemas vary. Notifications and remote snapshots use the first
        // resource, so retain the familiar command, path or address when present.
        _ if name.starts_with(claude_switch_agent::mcp::PREFIX) => ["command", "file_path", "path", "url", "query"]
            .into_iter()
            .find(|key| args.get(*key).is_some_and(Value::is_string))
            .unwrap_or(""),
        _ => "",
    };
    let resource = args.get(primary).and_then(Value::as_str).filter(|_| !primary.is_empty());
    let mut preview = Vec::new();
    let change = |key: &str| match (name, key) {
        ("Edit", "old_string") => Some("−"),
        ("Edit", "new_string") | ("Write", "content") => Some("+"),
        _ => None,
    };
    // Keep the old and new text in that order regardless of the object's key order.
    // A final empty line distinguishes a trailing newline from a missing one.
    for key in ["old_string", "new_string", "content"] {
        if let Some(mark) = change(key)
            && let Some(text) = args.get(key).and_then(Value::as_str)
        {
            preview.extend(text.split('\n').map(|line| format!("{mark} {line}")));
        }
    }
    for (key, value) in args {
        if (key == primary && resource.is_some()) || (change(key).is_some() && value.is_string()) {
            continue;
        }
        preview.push(format!("{}: {value}", Value::String(key.clone())));
    }
    (resource.into_iter().map(str::to_owned).collect(), preview)
}
