//! A workflow's plan: what the model writes and the engine runs (docs/NATIVE-WORKFLOWS.md).
//! Plain JSON, read here into steps with every limit already applied, so that the engine never
//! meets a plan it has to doubt: an unknown key, a reference to a later step or a loop without a
//! bound is refused with the step's name before anything runs.

use serde_json::{Map, Value};

/// Agents a workflow may start unless its plan says otherwise, and at most.
pub const DEFAULT_AGENTS: u32 = 6;
pub const MAX_AGENTS: u32 = 24;
/// Tokens a workflow may use (input not read from the cache, and output), and at most.
pub const DEFAULT_TOKENS: u64 = 150_000;
pub const MAX_TOKENS: u64 = 2_000_000;
/// Agents of one workflow that run at once; the tab's subagent limit holds as well.
pub const DEFAULT_PARALLEL: usize = 4;
/// Model calls one agent may make.
pub const DEFAULT_CALLS: u32 = 8;
pub const MAX_CALLS: u32 = 300;
const MAX_STEPS: usize = 40;
const MAX_ROUNDS: u32 = 5;
const MAX_LIST: usize = 200;
/// Characters one `read` item keeps, and one placeholder puts into a prompt.
pub(crate) const DEFAULT_ITEM: usize = 60_000;
pub(crate) const MAX_ITEM: usize = 200_000;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Plan {
    pub name: String,
    pub budget: Budget,
    pub phases: Vec<Phase>,
    /// The step whose output is the result.
    pub result: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Budget {
    pub agents: u32,
    pub tokens: u64,
    pub parallel: usize,
}

/// Steps that run at the same time.
pub(crate) type Phase = Vec<Step>;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Step {
    pub id: String,
    /// Runs only when this step's output is not empty (`true`) or is empty (`false`).
    pub when: Option<(String, bool)>,
    pub kind: Kind,
}

/// A list a step takes: an earlier step's output, or written out in the plan.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Source {
    Step(String),
    Given(Vec<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Kind {
    Glob { pattern: String, path: Option<String>, limit: usize },
    Grep { pattern: String, path: Option<String>, glob: Option<String>, limit: usize },
    Read { files: Source, max_chars: usize },
    List(Vec<String>),
    Text(String),
    Lines { from: Vec<String>, matching: Option<String>, not: Option<String>, unique: bool, sort: bool, limit: usize },
    Agent(AgentSpec),
    Agents { each: Source, max: u32, spec: AgentSpec },
    Repeat { max: u32, until: String, phases: Vec<Phase> },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AgentSpec {
    pub prompt: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub tools: Vec<String>,
    pub max_calls: u32,
}

/// The tools a step may give its agents. Task and Workflow are not among them: an agent starts
/// no agents of its own.
pub(crate) const TOOLS: [&str; 9] =
    ["Read", "Grep", "Glob", "Bash", "BashOutput", "KillShell", "Edit", "Write", "WebFetch"];

fn text<'a>(map: &'a Map<String, Value>, key: &str, at: &str) -> Result<Option<&'a str>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("{at}: {key} must be a string.")),
    }
}

fn number(map: &Map<String, Value>, key: &str, at: &str, default: u64, max: u64) -> Result<u64, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(default.min(max)),
        Some(v) => match v.as_u64() {
            Some(n) if (1..=max).contains(&n) => Ok(n),
            _ => Err(format!("{at}: {key} must be a whole number from 1 to {max}.")),
        },
    }
}

fn flag(map: &Map<String, Value>, key: &str, at: &str) -> Result<bool, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("{at}: {key} must be true or false.")),
    }
}

fn strings(value: &Value, at: &str) -> Result<Vec<String>, String> {
    let list = value.as_array().ok_or_else(|| format!("{at} must be a list of strings."))?;
    if list.len() > MAX_LIST {
        return Err(format!("{at} has {} entries; at most {MAX_LIST}.", list.len()));
    }
    list.iter()
        .map(|v| v.as_str().map(str::to_owned).ok_or_else(|| format!("{at} must be a list of strings.")))
        .collect()
}

fn only(map: &Map<String, Value>, keys: &[&str], at: &str) -> Result<(), String> {
    match map.keys().find(|k| !keys.contains(&k.as_str())) {
        Some(k) => Err(format!("{at}: unknown key {k:?}. It takes: {}.", keys.join(", "))),
        None => Ok(()),
    }
}

pub(crate) fn is_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && id.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !matches!(id, "item" | "arg")
}

/// The names between `{{` and `}}` in `text`, with where each stands.
pub(crate) fn placeholders(text: &str) -> Vec<(std::ops::Range<usize>, &str)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(open) = text[from..].find("{{") {
        let start = from + open;
        let Some(close) = text[start + 2..].find("}}") else { break };
        let end = start + 2 + close + 2;
        out.push((start..end, text[start + 2..end - 2].trim()));
        from = end;
    }
    out
}

/// Puts the saved workflow's arguments in: `{{arg.NAME}}` in every string of the plan.
pub(crate) fn with_args(plan: &Value, args: &Map<String, Value>) -> Result<Value, String> {
    Ok(match plan {
        Value::String(s) => {
            let mut out = String::with_capacity(s.len());
            let mut at = 0;
            for (range, name) in placeholders(s) {
                let Some(arg) = name.strip_prefix("arg.") else { continue };
                let value = args.get(arg).ok_or_else(|| format!("The workflow needs the argument {arg:?}."))?;
                out.push_str(&s[at..range.start]);
                match value {
                    Value::String(v) => out.push_str(v),
                    other => out.push_str(&other.to_string()),
                }
                at = range.end;
            }
            out.push_str(&s[at..]);
            Value::String(out)
        }
        Value::Array(list) => Value::Array(list.iter().map(|v| with_args(v, args)).collect::<Result<_, _>>()?),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| Ok((k.clone(), with_args(v, args)?))).collect::<Result<_, String>>()?)
        }
        other => other.clone(),
    })
}

struct Reader {
    /// The ids so far, in the order the steps were read.
    known: Vec<String>,
    steps: usize,
}

impl Reader {
    fn refer(&self, id: &str, at: &str, also: &[String]) -> Result<(), String> {
        if self.known.iter().chain(also).any(|k| k == id) {
            return Ok(());
        }
        Err(format!("{at}: there is no earlier step {id:?}."))
    }

    fn template(&self, text: &str, at: &str, item: bool, also: &[String]) -> Result<(), String> {
        for (_, name) in placeholders(text) {
            if name == "item" {
                if !item {
                    return Err(format!("{at}: {{{{item}}}} is only for the prompt of an agents step."));
                }
            } else if name.starts_with("arg.") {
                return Err(format!("{at}: {{{{{name}}}}} is only for a saved workflow run with args."));
            } else {
                self.refer(name, at, also)?;
            }
        }
        Ok(())
    }

    fn source(&self, value: &Value, at: &str, also: &[String]) -> Result<Source, String> {
        match value {
            Value::String(id) => {
                self.refer(id, at, also)?;
                Ok(Source::Step(id.clone()))
            }
            list => Ok(Source::Given(strings(list, at)?)),
        }
    }

    fn agent(&self, value: &Value, at: &str, each: bool, also: &[String]) -> Result<AgentSpec, String> {
        let map = value.as_object().ok_or_else(|| format!("{at} must be an object."))?;
        let mut keys = vec!["prompt", "model", "effort", "tools", "max_calls"];
        if each {
            keys.extend(["each", "max"]);
        }
        only(map, &keys, at)?;
        let prompt =
            text(map, "prompt", at)?.filter(|p| !p.trim().is_empty()).ok_or(format!("{at}: prompt is required."))?;
        self.template(prompt, at, each, also)?;
        if each && !placeholders(prompt).iter().any(|(_, name)| *name == "item") {
            return Err(format!("{at}: the prompt must hold {{{{item}}}}, where each agent's item goes."));
        }
        let tools = match map.get("tools") {
            None | Some(Value::Null) => Vec::new(),
            Some(list) => strings(list, &format!("{at}: tools"))?,
        };
        if let Some(bad) = tools.iter().find(|t| !TOOLS.contains(&t.as_str())) {
            return Err(format!("{at}: an agent cannot have the tool {bad:?}. It can have: {}.", TOOLS.join(", ")));
        }
        Ok(AgentSpec {
            prompt: prompt.to_owned(),
            model: text(map, "model", at)?.map(str::to_owned).filter(|m| !m.is_empty()),
            effort: text(map, "effort", at)?.map(str::to_owned).filter(|e| !e.is_empty()),
            tools,
            max_calls: number(map, "max_calls", at, u64::from(DEFAULT_CALLS), u64::from(MAX_CALLS))? as u32,
        })
    }

    fn step(&mut self, value: &Value, inside: Option<&[String]>) -> Result<Step, String> {
        let map = value.as_object().ok_or("Each step must be an object with an id.")?;
        let id = text(map, "id", "A step")?.ok_or("Each step needs an id.")?.to_owned();
        if !is_id(&id) {
            return Err(format!(
                "The step id {id:?} is not usable: lower-case letters, digits and _, starting with a letter."
            ));
        }
        let at = format!("Step {id}");
        self.steps += 1;
        if self.steps > MAX_STEPS {
            return Err(format!("The plan has more than {MAX_STEPS} steps."));
        }
        let also = inside.unwrap_or_default();
        if self.known.contains(&id) {
            return Err(format!("{at}: the id is used twice."));
        }
        let kinds = ["glob", "grep", "read", "list", "text", "lines", "agent", "agents", "repeat"];
        let mut found = map.keys().filter(|k| kinds.contains(&k.as_str()));
        let (Some(kind), None) = (found.next(), found.next()) else {
            return Err(format!("{at} needs exactly one of: {}.", kinds.join(", ")));
        };
        let mut keys = vec!["id", "if", "unless", kind.as_str()];
        let when = match (text(map, "if", &at)?, text(map, "unless", &at)?) {
            (Some(_), Some(_)) => return Err(format!("{at}: use if or unless, not both.")),
            (Some(id), None) => Some((id.to_owned(), true)),
            (None, Some(id)) => Some((id.to_owned(), false)),
            (None, None) => None,
        };
        if let Some((on, _)) = &when {
            self.refer(on, &at, also)?;
        }
        let limit = |default: u64| number(map, "limit", &at, default, 2_000).map(|n| n as usize);
        let body = &map[kind];
        let kind = match kind.as_str() {
            "glob" => {
                keys.extend(["path", "limit"]);
                let pattern =
                    body.as_str().filter(|p| !p.is_empty()).ok_or(format!("{at}: glob must be a pattern."))?;
                Kind::Glob {
                    pattern: pattern.to_owned(),
                    path: text(map, "path", &at)?.map(str::to_owned),
                    limit: limit(100)?,
                }
            }
            "grep" => {
                keys.extend(["path", "glob_filter", "limit"]);
                let pattern =
                    body.as_str().filter(|p| !p.is_empty()).ok_or(format!("{at}: grep must be a pattern."))?;
                regex::Regex::new(pattern)
                    .map_err(|e| format!("{at}: the pattern is not a regular expression: {e}"))?;
                Kind::Grep {
                    pattern: pattern.to_owned(),
                    path: text(map, "path", &at)?.map(str::to_owned),
                    glob: text(map, "glob_filter", &at)?.map(str::to_owned),
                    limit: limit(200)?,
                }
            }
            "read" => {
                keys.push("max_chars");
                Kind::Read {
                    files: self.source(body, &format!("{at}: read"), also)?,
                    max_chars: number(map, "max_chars", &at, DEFAULT_ITEM as u64, MAX_ITEM as u64)? as usize,
                }
            }
            "list" => Kind::List(strings(body, &format!("{at}: list"))?),
            "text" => {
                let text = body.as_str().ok_or(format!("{at}: text must be a string."))?;
                self.template(text, &at, false, also)?;
                Kind::Text(text.to_owned())
            }
            "lines" => {
                let at_lines = format!("{at}: lines");
                let lines = body.as_object().ok_or(format!("{at_lines} must be an object."))?;
                only(lines, &["from", "match", "not", "unique", "sort", "limit"], &at_lines)?;
                let from = match lines.get("from") {
                    Some(Value::String(id)) => vec![id.clone()],
                    Some(list @ Value::Array(_)) => strings(list, &format!("{at_lines}: from"))?,
                    _ => return Err(format!("{at_lines}: from must be a step id or a list of them.")),
                };
                for id in &from {
                    self.refer(id, &at_lines, also)?;
                }
                let pattern = |key: &str| -> Result<Option<String>, String> {
                    let Some(p) = text(lines, key, &at_lines)? else { return Ok(None) };
                    regex::Regex::new(p).map_err(|e| format!("{at_lines}: {key} is not a regular expression: {e}"))?;
                    Ok(Some(p.to_owned()))
                };
                Kind::Lines {
                    from,
                    matching: pattern("match")?,
                    not: pattern("not")?,
                    unique: flag(lines, "unique", &at_lines)?,
                    sort: flag(lines, "sort", &at_lines)?,
                    limit: number(lines, "limit", &at_lines, 2_000, 2_000)? as usize,
                }
            }
            "agent" => Kind::Agent(self.agent(body, &format!("{at}: agent"), false, also)?),
            "agents" => {
                let at_agents = format!("{at}: agents");
                let spec = self.agent(body, &at_agents, true, also)?;
                let agents = body.as_object().unwrap();
                let each = agents.get("each").ok_or(format!("{at_agents}: each is required: a step id or a list."))?;
                Kind::Agents {
                    each: self.source(each, &format!("{at_agents}: each"), also)?,
                    max: number(agents, "max", &at_agents, u64::from(DEFAULT_AGENTS), u64::from(MAX_AGENTS))? as u32,
                    spec,
                }
            }
            _ => {
                let at_repeat = format!("{at}: repeat");
                if inside.is_some() {
                    return Err(format!("{at_repeat}: a repeat cannot hold another repeat."));
                }
                let repeat = body.as_object().ok_or(format!("{at_repeat} must be an object."))?;
                only(repeat, &["max", "until", "steps"], &at_repeat)?;
                let until = text(repeat, "until", &at_repeat)?.ok_or(format!("{at_repeat}: until is required."))?;
                let steps = repeat.get("steps").ok_or(format!("{at_repeat}: steps is required."))?;
                // A step of the body may read any other of it: what a later one gave in the round before.
                let inner = ids(steps);
                let phases = self.phases(steps, Some(&inner))?;
                if !inner.iter().any(|i| i == until) {
                    return Err(format!("{at_repeat}: until must name a step inside the repeat."));
                }
                Kind::Repeat {
                    max: number(repeat, "max", &at_repeat, 2, u64::from(MAX_ROUNDS))? as u32,
                    until: until.to_owned(),
                    phases,
                }
            }
        };
        only(map, &keys, &at)?;
        self.known.push(id.clone());
        Ok(Step { id, when, kind })
    }

    fn phases(&mut self, value: &Value, inside: Option<&[String]>) -> Result<Vec<Phase>, String> {
        let list = value.as_array().filter(|l| !l.is_empty()).ok_or("steps must be a list with at least one step.")?;
        let mut phases = Vec::with_capacity(list.len());
        for entry in list {
            match entry {
                Value::Array(together) if !together.is_empty() => {
                    // Steps of one phase run at once: none reads another of it.
                    let mut phase = Vec::with_capacity(together.len());
                    let mut ids = Vec::new();
                    for step in together {
                        let step = self.step(step, inside)?;
                        ids.push(self.known.pop().unwrap());
                        phase.push(step);
                    }
                    if let Some(repeat) = phase.iter().find(|s| matches!(s.kind, Kind::Repeat { .. })) {
                        return Err(format!("Step {}: a repeat cannot run beside other steps.", repeat.id));
                    }
                    for (i, id) in ids.iter().enumerate() {
                        if ids[..i].contains(id) {
                            return Err(format!("Step {id}: the id is used twice."));
                        }
                    }
                    self.known.extend(ids);
                    phases.push(phase);
                }
                step => phases.push(vec![self.step(step, inside)?]),
            }
        }
        Ok(phases)
    }
}

/// Every step id under `steps`, groups included.
fn ids(steps: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for entry in steps.as_array().into_iter().flatten() {
        match entry {
            Value::Array(group) => out.extend(group.iter().filter_map(|s| s["id"].as_str().map(str::to_owned))),
            step => out.extend(step["id"].as_str().map(str::to_owned)),
        }
    }
    out
}

impl Plan {
    pub(crate) fn parse(value: &Value) -> Result<Plan, String> {
        let map = value.as_object().ok_or("plan must be an object with steps.")?;
        only(map, &["name", "budget", "steps", "result"], "The plan")?;
        let name: String = text(map, "name", "The plan")?.unwrap_or("workflow").trim().chars().take(60).collect();
        let budget = match map.get("budget") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(b)) => b.clone(),
            Some(_) => return Err("budget must be an object.".into()),
        };
        only(&budget, &["agents", "tokens", "parallel"], "budget")?;
        let budget = Budget {
            agents: number(&budget, "agents", "budget", u64::from(DEFAULT_AGENTS), u64::from(MAX_AGENTS))? as u32,
            tokens: number(&budget, "tokens", "budget", DEFAULT_TOKENS, MAX_TOKENS)?,
            parallel: number(
                &budget,
                "parallel",
                "budget",
                DEFAULT_PARALLEL as u64,
                crate::subagents::MAX_LIMIT as u64,
            )? as usize,
        };
        let mut reader = Reader { known: Vec::new(), steps: 0 };
        let phases = reader.phases(map.get("steps").ok_or("plan needs steps.")?, None)?;
        let result = match text(map, "result", "The plan")? {
            Some(id) => {
                reader.refer(id, "result", &[])?;
                id.to_owned()
            }
            None => phases.last().and_then(|p| p.last()).map(|s| s.id.clone()).unwrap_or_default(),
        };
        let plan = Plan { name: if name.is_empty() { "workflow".into() } else { name }, budget, phases, result };
        let most = plan.most_agents();
        if most > budget.agents {
            return Err(format!(
                "The plan can start up to {most} agents and its limit is {}. Lower a step's max, or set budget.agents \
                 (at most {MAX_AGENTS}).",
                budget.agents
            ));
        }
        Ok(plan)
    }

    /// The most agents the plan can start: an agents step counts its `max`, a repeat every round.
    pub(crate) fn most_agents(&self) -> u32 {
        fn of(phases: &[Phase]) -> u32 {
            phases
                .iter()
                .flatten()
                .map(|s| match &s.kind {
                    Kind::Agent(_) => 1,
                    Kind::Agents { max, each, .. } => match each {
                        Source::Given(list) => (*max).min(list.len() as u32),
                        Source::Step(_) => *max,
                    },
                    Kind::Repeat { max, phases, .. } => max.saturating_mul(of(phases)),
                    _ => 0,
                })
                .fold(0, u32::saturating_add)
        }
        of(&self.phases)
    }

    /// How many steps there are, a repeat's own counted once each.
    pub(crate) fn steps(&self) -> usize {
        fn of(phases: &[Phase]) -> usize {
            phases
                .iter()
                .flatten()
                .map(|s| match &s.kind {
                    Kind::Repeat { phases, .. } => 1 + of(phases),
                    _ => 1,
                })
                .sum()
        }
        of(&self.phases)
    }
}

/// What `{"help": true}` answers: the format, written to be read once and then be in the cache.
/// `unnamed` is what an agent without a model runs on; `versions` says what the faster ones among
/// `models` are and when one may be set.
pub(crate) fn help(models: &[String], saved: &[String], unnamed: &str, versions: &str) -> String {
    let mut text = String::from(
        r#"A workflow is a plan that runs in the background. Its steps run in order; a list of steps inside "steps" runs at the same time. Only the result step's output comes back to you; the rest stays readable on demand.

plan = {"name": "...", "steps": [...], "result": "a step id (the last step if left out)", "budget": {"agents": 6, "tokens": 150000, "parallel": 4}}

Steps without a model, which cost nothing:
  {"id":"files","glob":"src/**/*.rs","path":"dir","limit":50}                  the files, one per item
  {"id":"hits","grep":"regex","path":"dir","glob_filter":"*.rs","limit":100}   the matching lines
  {"id":"src","read":"files"}  or  {"id":"src","read":["a.rs","b.rs"]}         one item per file, with line numbers; "read":"hits" reads the files a grep hit
  {"id":"kinds","list":["...","..."]}      {"id":"note","text":"..."}
  {"id":"high","lines":{"from":"review","match":"regex","not":"regex","unique":true,"sort":true,"limit":20}}
Steps with a model:
  {"id":"check","agent":{"prompt":"...","model":"...","effort":"low","tools":[],"max_calls":8}}
  {"id":"review","agents":{"each":"src","max":6,"prompt":"What all of them share ...\n{{item}}"}}   one agent per item; the same other fields
Control:
  "if":"id" or "unless":"id" on any step: it runs only when that step gave something, or nothing.
  {"id":"loop","repeat":{"max":3,"until":"id","steps":[...]}}   again until that step gives nothing.
{{id}} in a prompt or text stands for an earlier step's output, {{item}} for the agent's own item.

An agent sees only its prompt: nothing of this conversation, no instruction files, and no tools unless "tools" names them (Read, Grep, Glob, Bash, BashOutput, KillShell, Edit, Write, WebFetch). Its calls follow this chat's permission rules and may ask the user. Give agents the text with read steps rather than tools: that is far cheaper. Put what the agents of a step share on the lines before the one with {{item}}: a large shared part is sent once and then read from the cache. Leave model and effort out for {{unnamed}} and this chat's effort. Name a smaller model and low effort for the wide steps, and no stronger model than this chat's unless the user asks for one. Ask for short replies in a fixed line format, so that a lines step can filter them without a model.

A workflow pays off for wide work: many files or items, or several independent checks of the same material. Work that fits in a few tool calls is cheaper done here.

Other calls: {"plan":...,"dry_run":true} checks a plan and says what it would start, without starting it. {"id":"flow_...","action":"status"} shows steps, agents and usage; "read" with "step":"id" gives a step's whole output; "stop", "pause" and "resume" do that. {"saved":"name","args":{...}} runs the plan in .claude/switch-workflows/name.json, where {{arg.NAME}} takes an argument.
Limits: budget.agents at most 24, budget.tokens at most 2000000 (input not read from the cache, plus output), max_calls 8 if left out and at most 300: an agent that edits and builds needs 50 or more. At a limit the run ends and gives what it has."#,
    )
    .replace("{{unnamed}}", unnamed);
    if !models.is_empty() {
        text.push_str(&format!("\nModels: {}. Left out: {unnamed}.{versions}", models.join(", ")));
    }
    if !saved.is_empty() {
        text.push_str(&format!("\nSaved workflows: {}.", saved.join(", ")));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(steps: Value) -> Result<Plan, String> {
        Plan::parse(&json!({"steps": steps}))
    }

    #[test]
    fn a_plan_reads_phases_groups_and_defaults() {
        let plan = Plan::parse(&json!({
            "name": "review",
            "steps": [
                {"id": "src", "read": ["a.rs", "b.rs"]},
                [
                    {"id": "one", "agent": {"prompt": "Check {{src}}", "model": "haiku"}},
                    {"id": "two", "agents": {"each": "src", "max": 2, "prompt": "Rules\n{{item}}", "tools": ["Read"]}}
                ],
                {"id": "all", "lines": {"from": ["one", "two"], "unique": true}}
            ]
        }))
        .unwrap();
        assert_eq!((plan.name.as_str(), plan.result.as_str(), plan.phases.len()), ("review", "all", 3));
        assert_eq!(plan.phases[1].len(), 2);
        assert_eq!(plan.budget, Budget { agents: DEFAULT_AGENTS, tokens: DEFAULT_TOKENS, parallel: DEFAULT_PARALLEL });
        assert_eq!((plan.most_agents(), plan.steps()), (3, 4));
        let Kind::Agents { spec, .. } = &plan.phases[1][1].kind else { panic!() };
        assert_eq!((spec.tools.as_slice(), spec.max_calls), (&["Read".to_owned()][..], DEFAULT_CALLS));
    }

    #[test]
    fn what_a_plan_may_not_hold_is_refused_with_the_step() {
        let cases = [
            (json!([{"id": "a", "text": "{{b}}"}, {"id": "b", "text": "x"}]), "no earlier step \"b\""),
            (json!([[{"id": "a", "text": "x"}, {"id": "b", "text": "{{a}}"}]]), "no earlier step \"a\""),
            (json!([{"id": "a", "text": "x"}, {"id": "a", "text": "y"}]), "used twice"),
            (json!([{"id": "A", "text": "x"}]), "not usable"),
            (json!([{"id": "a", "text": "x", "glob": "*"}]), "exactly one of"),
            (json!([{"id": "a", "shell": "rm -rf /"}]), "exactly one of"),
            (json!([{"id": "a", "text": "x", "command": "dir"}]), "unknown key \"command\""),
            (json!([{"id": "a", "agent": {"prompt": "x", "tools": ["Task"]}}]), "cannot have the tool \"Task\""),
            (json!([{"id": "a", "agent": {"prompt": "x", "tools": ["Workflow"]}}]), "cannot have the tool"),
            (json!([{"id": "a", "agent": {"prompt": "{{item}}"}}]), "only for the prompt of an agents step"),
            (json!([{"id": "a", "agents": {"each": ["x"], "prompt": "no place for it"}}]), "must hold {{item}}"),
            (json!([{"id": "a", "agent": {"prompt": "x", "max_calls": 500}}]), "from 1 to 300"),
            (json!([{"id": "a", "grep": "("}]), "not a regular expression"),
            (
                json!([{"id": "l", "repeat": {"max": 2, "until": "x", "steps": [
                    {"id": "x", "text": "t"},
                    {"id": "m", "repeat": {"max": 2, "until": "y", "steps": [{"id": "y", "text": "t"}]}}
                ]}}]),
                "cannot hold another repeat",
            ),
            (
                json!([{"id": "l", "repeat": {"max": 9, "until": "x", "steps": [{"id": "x", "text": "t"}]}}]),
                "from 1 to 5",
            ),
            (json!([{"id": "l", "repeat": {"until": "z", "steps": [{"id": "x", "text": "t"}]}}]), "inside the repeat"),
        ];
        for (steps, why) in cases {
            let err = parse(steps.clone()).unwrap_err();
            assert!(err.contains(why), "{steps}: {err}");
        }
    }

    #[test]
    fn a_plan_that_can_start_more_agents_than_its_limit_is_refused() {
        let steps =
            json!([{"id": "f", "glob": "*"}, {"id": "a", "agents": {"each": "f", "max": 9, "prompt": "{{item}}"}}]);
        let err = parse(steps.clone()).unwrap_err();
        assert!(err.contains("up to 9 agents and its limit is 6"), "{err}");
        assert!(Plan::parse(&json!({"steps": steps, "budget": {"agents": 9}})).is_ok());
        let err = Plan::parse(&json!({"steps": [{"id": "a", "text": "x"}], "budget": {"agents": 25}})).unwrap_err();
        assert!(err.contains("from 1 to 24"), "{err}");
        // A loop counts every round.
        let looped = json!([{"id": "l", "repeat": {"max": 3, "until": "left", "steps": [
            {"id": "fix", "agent": {"prompt": "fix {{left}}"}},
            {"id": "left", "lines": {"from": "fix", "match": "^OPEN"}}
        ]}}]);
        assert_eq!(parse(looped).unwrap().most_agents(), 3);
    }

    #[test]
    fn a_saved_workflow_takes_its_arguments_and_misses_one_out_loud() {
        let plan =
            json!({"steps": [{"id": "f", "glob": "{{arg.where}}/*.rs"}, {"id": "t", "text": "{{f}} {{arg.n}}"}]});
        let args = json!({"where": "src", "n": 3});
        let filled = with_args(&plan, args.as_object().unwrap()).unwrap();
        assert_eq!(filled["steps"][0]["glob"], "src/*.rs");
        assert_eq!(filled["steps"][1]["text"], "{{f}} 3");
        let err = with_args(&plan, &Map::new()).unwrap_err();
        assert!(err.contains("\"where\""), "{err}");
        // Left in, an argument is no step.
        assert!(Plan::parse(&plan).unwrap_err().contains("only for a saved workflow"));
    }
}
