//! Settings › Native agent: the providers oi-kit brings (`claude_switch_agent::providers`). "Add a
//! provider" is one searchable list: an endpoint of one's own first, then the ChatGPT plan, then
//! every provider by name. What is picked decides what is asked for: its key with a link to the
//! page that gives one, a host where it needs one, nothing for a server on this computer. The
//! address, the format and the headers come from the provider and are shown, so the user sees
//! where the key goes before typing it.

use std::collections::HashMap;

use super::native_page::{
    ADD, ADD_CHATGPT, FORMATS, NEW_FORMAT, NEW_NAME, NEW_URL, end_rows, id, key_rows, key_storage_help, model_rows,
    name_problem, open_page, save, start,
};
use super::{AppState, Row};
use crate::native_chat_tab::address_of;
use claude_switch_agent::probe::Listed;
use claude_switch_agent::providers::{self, Family, Field, Key, Preset};
use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel, Provider};
use mdshared_ui::settings::{Form, Value};

/// The form for a new one.
pub(super) const PICK: u32 = 12005;
const NEW_KEY: u32 = 12006;
const NEW_PAGE: u32 = 12007;
pub(super) const NEW_DEPLOYMENTS: u32 = 12008;
const NEW_ADDRESS: u32 = 12009;
const NEW_SPEAKS: u32 = 12010;
pub(super) const NEW_FIELD: u32 = 12020;
const NEW_HEADER: u32 = 12030;
pub(super) const ADD_ROWS_END: u32 = 12040;
/// Parts of an endpoint's rows, beside `native_page`'s own.
const PAGE: u32 = 14;
const SPEAKS: u32 = 15;
const ADDRESS: u32 = 16;
pub(super) const USE_TYPED: u32 = 17;
pub(super) const TYPED: u32 = 18;
const FIELD: u32 = 84;
const HEADER: u32 = 90;
/// The most fields, and the most headers, one provider has rows for (a test of the agent crate
/// holds the list to it).
const MOST: u32 = 5;

const OWN: &str = "Custom endpoint";
const CHATGPT: &str = "ChatGPT plan";
/// The most models an endpoint keeps.
pub(super) const MODELS: usize = 64;

/// What the list is on.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Pick {
    #[default]
    Own,
    ChatGpt,
    Preset(&'static str),
}

/// The add form's state; the key is dropped once saved, and never shown back.
pub(crate) struct New {
    /// The list's text, as typed or picked.
    text: String,
    pick: Pick,
    values: HashMap<String, String>,
    key: String,
    deployments: String,
}

impl Default for New {
    fn default() -> Self {
        New {
            text: OWN.into(),
            pick: Pick::Own,
            values: HashMap::new(),
            key: String::new(),
            deployments: String::new(),
        }
    }
}

impl New {
    pub(super) fn has_key(&self) -> bool {
        !self.key.trim().is_empty()
    }
}

/// Empties the form: the settings have the provider.
pub(super) fn clear(st: &mut AppState) {
    st.native_page.new = New::default();
    st.native_page.new_name.clear();
}

/// Marks this page's list and read-only rows on the settings form (kept by id).
pub(super) fn mark(form: &mut Form) {
    let names = [OWN, CHATGPT].into_iter().chain(providers::all().iter().map(|p| p.name.as_str()));
    form.show_as_combo(PICK, names.map(|n| (n, "")));
    let new = [NEW_ADDRESS, NEW_SPEAKS].into_iter().chain((0..MOST).map(|h| NEW_HEADER + h));
    let saved = (0..16)
        .flat_map(|i| [SPEAKS, ADDRESS].into_iter().chain((0..MOST).map(|h| HEADER + h)).map(move |part| id(i, part)));
    for row in new.chain(saved) {
        form.show_as_value(row);
    }
}

fn header_rows(preset: &Preset, at: impl Fn(u32) -> u32) -> Vec<Row> {
    let own = preset.headers.iter().map(|(k, v)| (k.as_str(), v.as_str()));
    let session = preset.session_header.iter().map(|k| (k.as_str(), "the conversation's id"));
    own.chain(session)
        .take(MOST as usize)
        .enumerate()
        .map(|(h, (k, v))| Row::text(at(h as u32), format!("Header {k}"), v))
        .collect()
}

fn field_row(preset: &Preset, f: &Field, values: &[(String, String)], at: u32) -> Row {
    if f.switch {
        return Row::toggle(at, f.label.clone(), preset.value(values, f) == "true");
    }
    let typed = values.iter().find(|(k, _)| *k == f.id).map(|(_, v)| v.clone()).unwrap_or_default();
    Row::text(at, f.label.clone(), typed).placeholder(f.placeholder.clone())
}

fn page_row(preset: &Preset, at: u32) -> Option<Row> {
    let label = if preset.key == Key::Needed { "Where its key comes from" } else { "About this server" };
    preset.page.as_ref().map(|_| Row::action(at, label, "Open page"))
}

// ---- adding --------------------------------------------------------------------------------

fn new_values(new: &New) -> Vec<(String, String)> {
    let mut values: Vec<(String, String)> =
        new.values.iter().filter(|(_, v)| !v.trim().is_empty()).map(|(k, v)| (k.clone(), v.clone())).collect();
    values.sort();
    values
}

/// The new provider's address as far as it is known.
fn new_address(preset: &Preset, new: &New) -> String {
    preset.address(&new_values(new)).unwrap_or_else(|_| "not known yet".to_owned())
}

pub(super) fn add_rows(st: &AppState) -> Vec<Row> {
    let page = &st.native_page;
    let new = &page.new;
    if page.adds_provider() {
        // The form keeps what was typed until the settings have it, and takes nothing meanwhile.
        return vec![Row::header("Add a provider"), Row::header(format!("Adding {}…", page.new_name.trim()))];
    }
    let mut rows = vec![
        Row::header("Add a provider"),
        Row::text(PICK, "Provider", new.text.clone())
            .placeholder("Groq, Mistral, Ollama…")
            .help("Type to search, or open the list."),
    ];
    let plan = Row::action(ADD_CHATGPT, "GPT models on ChatGPT Plus or Pro", "Sign in with ChatGPT");
    let name = |hint: &str| Row::text(NEW_NAME, "Name", page.new_name.clone()).placeholder(hint);
    match new.pick {
        Pick::ChatGpt => return rows.into_iter().chain([plan]).collect(),
        Pick::Own => rows.extend([
            name("Claude"),
            Row::choice(NEW_FORMAT, "Format", &FORMATS, page.new_format),
            Row::text(NEW_URL, "Address", page.new_url.clone()).placeholder("http://gateway:8080"),
            Row::action(ADD, "The endpoint above", "Add"),
        ]),
        Pick::Preset(id) => {
            let Some(preset) = providers::find(id) else { return rows };
            rows.push(Row::text(NEW_ADDRESS, "Address", new_address(preset, new)));
            rows.push(Row::text(NEW_SPEAKS, "Format", preset.family.label()));
            rows.extend(header_rows(preset, |h| NEW_HEADER + h));
            rows.push(name(&preset.name));
            let values = new_values(new);
            let fields = preset.fields.iter().zip(NEW_FIELD..);
            rows.extend(fields.map(|(f, at)| field_row(preset, f, &values, at)));
            if preset.family == Family::Azure {
                rows.push(
                    Row::text(NEW_DEPLOYMENTS, "Deployments", new.deployments.clone())
                        .placeholder("by name, with commas"),
                );
            }
            if preset.key == Key::Needed {
                rows.push(Row::text(NEW_KEY, "API key", new.key.clone()).secret().help(key_storage_help()));
            }
            rows.extend(page_row(preset, NEW_PAGE));
            rows.push(Row::action(ADD, "The provider above", "Add"));
        }
    }
    rows.extend([Row::header("Your ChatGPT plan"), plan]);
    rows
}

/// A name no endpoint has: the provider's, else with a number.
fn free_name(st: &AppState, name: &str) -> String {
    let taken = |n: &str| st.config.native_agent.endpoints.iter().any(|e| super::native_page::same_name(&e.name, n));
    std::iter::once(name.to_owned()).chain((2..).map(|n| format!("{name} {n}"))).find(|n| !taken(n)).unwrap_or_default()
}

/// The list's text changed: true when it now names something else than before, so the rows under
/// it are drawn again. While it names nothing the rows stay (drawing them closes the open list).
fn pick(st: &mut AppState, text: String) -> bool {
    let wanted = text.trim();
    let is = |name: &str| name.eq_ignore_ascii_case(wanted);
    let found = if is(OWN) {
        Some(Pick::Own)
    } else if is(CHATGPT) {
        Some(Pick::ChatGpt)
    } else {
        providers::all().iter().find(|p| is(&p.name) || is(&p.id)).map(|p| Pick::Preset(&p.id))
    };
    st.native_page.new.text = text;
    let Some(found) = found.filter(|f| *f != st.native_page.new.pick) else { return false };
    let text = std::mem::take(&mut st.native_page.new.text);
    st.native_page.new = New { text, pick: found, ..New::default() };
    super::native_page::key_jobs::form_changed(st);
    st.native_page.new_name = match found {
        Pick::Preset(id) => providers::find(id).map(|p| free_name(st, &p.name)).unwrap_or_default(),
        _ => String::new(),
    };
    true
}

/// Whether the Add button is the provider's, not the custom endpoint's.
pub(super) fn adding(st: &AppState) -> bool {
    st.native_page.new.pick != Pick::Own || !st.native_page.new.text.trim().eq_ignore_ascii_case(OWN)
}

/// A change or a press in the add form. False when the page needs no rebuild (typing).
pub(super) fn new_change(st: &mut AppState, row: u32, value: Option<Value>) -> bool {
    let preset = match st.native_page.new.pick {
        Pick::Preset(id) => providers::find(id),
        _ => None,
    };
    match (row, value) {
        (PICK, Some(Value::Text(t))) => return pick(st, t),
        (NEW_KEY, Some(Value::Text(t))) => st.native_page.new.key = t,
        (NEW_DEPLOYMENTS, Some(Value::Text(t))) => st.native_page.new.deployments = t,
        (NEW_PAGE, None) => {
            if let Some(url) = preset.and_then(|p| p.page.as_deref()) {
                open_page(st, url);
            }
        }
        (row, Some(value)) if (NEW_FIELD..NEW_FIELD + MOST).contains(&row) => {
            let Some(preset) = preset else { return false };
            let Some(f) = preset.fields.get((row - NEW_FIELD) as usize) else { return false };
            st.native_page.new.values.insert(f.id.clone(), typed(value));
            let address = new_address(preset, &st.native_page.new);
            show(st, NEW_ADDRESS, address);
        }
        _ => {}
    }
    false
}

fn typed(value: Value) -> String {
    match value {
        Value::Text(t) => t.trim().to_owned(),
        Value::Bool(on) => on.to_string(),
        _ => String::new(),
    }
}

/// Puts a new text in a read-only row without drawing the page again, so the caret stays where
/// the user types.
fn show(st: &mut AppState, row: u32, text: String) {
    if let Some(super::Dialog::Settings(settings)) = &mut st.dialog {
        settings.form.set_value(row, Value::Text(text));
    }
}

/// Adds the provider the form describes, keeps its key and reads its models.
pub(super) fn add(st: &mut AppState) {
    let name = st.native_page.new_name.trim().to_owned();
    let values = new_values(&st.native_page.new);
    let named = match st.native_page.new.pick {
        // The text was changed since and names nothing.
        Pick::Preset(id) => providers::find(id).filter(|p| {
            let text = st.native_page.new.text.trim();
            p.name.eq_ignore_ascii_case(text) || p.id.eq_ignore_ascii_case(text)
        }),
        _ => None,
    };
    let Some(preset) = named else {
        return st.error("The provider was not added", "Pick a provider from the list.".into());
    };
    let address = match (name_problem(st, &name), preset.address(&values)) {
        (Some(why), _) => return st.error("The provider was not added", why.to_owned()),
        (_, Err(why)) => return st.error("The provider was not added", why),
        (None, Ok(address)) => address,
    };
    let mut endpoint = Endpoint {
        name,
        format: NativeFormat::Provider,
        base_url: address,
        provider: Some(Provider { id: preset.id.clone(), values, ..Provider::default() }),
        ..Endpoint::default()
    };
    endpoint.models = named_models(&mut endpoint, &st.native_page.new.deployments);
    if !st.source.is_demo() {
        // Reserve a fresh credential identity before writing either the key or the endpoint.
        endpoint.provider.as_mut().unwrap().key_name = Some(claude_switch_agent::chatgpt::new_host_id());
    }
    if st.native_page.new.has_key() && !st.source.is_demo() {
        let secret = endpoint.secret();
        // The form is emptied once the settings have the provider.
        st.native_page.typed_keys.insert(secret.clone(), st.native_page.new.key.clone());
        super::native_page::key_jobs::save(st, &secret, Some(endpoint));
    } else {
        clear(st);
        let ep_name = endpoint.name.clone();
        let i = st.config.native_agent.add_endpoint(endpoint);
        st.bump_native_endpoint_generation(&ep_name);
        save(st);
        if preset.key != Key::Needed && !st.source.is_demo() {
            start(st, i, true);
        }
    }
}

// ---- an endpoint on a provider --------------------------------------------------------------

pub(super) fn rows(st: &AppState, i: usize, e: &Endpoint, p: &Provider) -> Vec<Row> {
    let Some(preset) = providers::find(&p.id) else {
        return vec![
            Row::header(format!("{} · {}", e.name, p.id)),
            Row::text(id(i, ADDRESS), "Provider", "not known to this version"),
            end_rows(i),
        ];
    };
    let mut rows = vec![
        Row::header("Connection"),
        Row::text(id(i, ADDRESS), "Address", e.base_url.clone()),
        Row::text(id(i, SPEAKS), "Format", preset.family.label()),
    ];
    rows.extend(header_rows(preset, |h| id(i, HEADER + h)));
    rows.extend(preset.fields.iter().zip(FIELD..).map(|(f, part)| field_row(preset, f, &p.values, id(i, part))));
    if preset.key != Key::None {
        rows.extend(key_rows(st, i, e));
    }
    rows.extend(page_row(preset, id(i, PAGE)));
    if crate::native_chat_tab::keeps_cache(e) {
        rows.push(super::native_page::cold_row(i, e).help("Longer than the provider keeps it."));
    }
    rows.extend(model_rows(st, i, e));
    let named = st.native_page.typed_models.get(&e.name).cloned().unwrap_or_else(|| p.typed.join(", "));
    rows.push(Row::text(id(i, TYPED), "Models by name", named).placeholder("none").help("With commas; kept first."));
    rows.push(end_rows(i));
    rows
}

/// A change of a provider's own rows; `None` when `part` is not one. False when the page needs no
/// rebuild (typing).
pub(super) fn change(st: &mut AppState, i: usize, part: u32, value: &Option<Value>) -> Option<bool> {
    let e = &mut st.config.native_agent.endpoints[i];
    let old_identity = e.window_identity();
    let p = e.provider.as_mut()?;
    let preset = providers::find(&p.id)?;
    match (part, value) {
        (PAGE, None) => {
            if let Some(url) = &preset.page {
                open_page(st, url);
            }
            Some(false)
        }
        (TYPED, Some(Value::Text(t))) => {
            let name = e.name.clone();
            st.native_page.typed_models.insert(name, t.clone());
            Some(false)
        }
        (USE_TYPED, None) => {
            let ep_name = e.name.clone();
            if let Some(text) = st.native_page.typed_models.remove(&ep_name) {
                let list = named_models(e, &text);
                st.config.native_agent.replace_models(i, list);
                st.bump_native_endpoint_generation(&ep_name);
                save(st);
            }
            Some(true)
        }
        (part, Some(value)) if (FIELD..FIELD + MOST).contains(&part) => {
            let f = preset.fields.get((part - FIELD) as usize)?;
            let mut changed = p.clone();
            changed.values.retain(|(k, _)| *k != f.id);
            let text = typed(value.clone());
            if !text.is_empty() {
                changed.values.push((f.id.clone(), text));
                changed.values.sort();
            }
            // What gives no address is not saved: the one before stays.
            if let Ok(address) = address_of(&changed) {
                if address != e.base_url && st.native_page.origin_binding_failed {
                    return Some(false);
                }
                let origin_changed = providers::origin(&address) != providers::origin(&e.base_url);
                let ep_name = e.name.clone();
                *p = changed;
                e.base_url.clone_from(&address);
                if origin_changed && e.key_env.is_some() {
                    e.env_origin_unverified = true;
                }
                super::native_page::reset_changed_windows(st, i, &old_identity);
                let slot = st.native_page.endpoint_slots[&ep_name];
                if origin_changed {
                    super::native_page::forget_key_draft(st, i);
                }
                st.bump_native_endpoint_generation(&ep_name);
                save(st);
                show(st, id(slot, ADDRESS), address);
            }
            Some(false)
        }
        _ => None,
    }
}

fn model(l: Listed, old: &[NativeModel]) -> NativeModel {
    let mut window = old.iter().find(|m| m.id == l.id).map(|m| m.window).unwrap_or_default();
    if let Some(value) = l.window.filter(|_| l.live_window) {
        window.report(value);
    }
    NativeModel {
        window,
        id: l.id,
        efforts: l.efforts,
        image_input: l.image_input,
        default_effort: l.default_effort,
        gateway_provider: l.gateway_provider,
    }
}

/// Put names the user gave first. Only explicit endpoint reports update a window.
fn merged(e: &Endpoint, mut listed: Vec<Listed>) -> Vec<NativeModel> {
    let mut out: Vec<NativeModel> = Vec::new();
    if let Some(p) = &e.provider {
        for name in &p.typed {
            if out.len() == MODELS {
                break;
            }
            if out.iter().any(|m| m.id == *name) {
                continue;
            }
            let item = match listed.iter().position(|l| l.id == *name) {
                Some(i) => listed.remove(i),
                None => providers::listed(&p.id, name),
            };
            out.push(model(item, &e.models));
        }
    }
    for l in listed {
        if out.len() < MODELS && !out.iter().any(|m| m.id == l.id) {
            out.push(model(l, &e.models));
        }
    }
    out
}

/// An endpoint's models after its list was read again: [`merged`], then the models with a typed
/// window that the list leaves out. A gateway leaves models out while an account behind it is
/// down, and the typed window would go with them. Once its window is cleared such a model goes too.
pub(super) fn read_again(e: &Endpoint, listed: Vec<Listed>) -> Vec<NativeModel> {
    let mut out = merged(e, listed);
    for m in e.models.iter().filter(|m| m.window.typed.is_some()) {
        if !out.iter().any(|o| o.id == m.id) {
            out.push(m.clone());
        }
    }
    while out.len() > MODELS {
        let Some(last) = out.iter().rposition(|m| m.window.typed.is_none()) else { break };
        out.remove(last);
    }
    out
}

/// Takes the models the user named: these come first, and the ones named before and no longer
/// are gone.
fn named_models(e: &mut Endpoint, text: &str) -> Vec<NativeModel> {
    let Some(p) = &mut e.provider else { return e.models.clone() };
    let mut named: Vec<String> = Vec::new();
    for m in text.split(',').map(str::trim).filter(|m| !m.is_empty() && m.len() <= 256) {
        if named.len() < MODELS && !named.iter().any(|n| n == m) {
            named.push(m.to_owned());
        }
    }
    let before = std::mem::replace(&mut p.typed, named);
    let rest = e.models.iter().filter(|m| !before.contains(&m.id) || p.typed.contains(&m.id));
    let rest = rest
        .map(|m| Listed {
            id: m.id.clone(),
            window: None,
            live_window: false,
            efforts: m.efforts.clone(),
            image_input: m.image_input,
            default_effort: m.default_effort.clone(),
            gateway_provider: m.gateway_provider,
        })
        .collect();
    merged(e, rest)
}

/// Picks `name` in the list, for the page's pictures.
#[cfg(test)]
pub(super) fn pick_for_pictures(st: &mut AppState, name: &str) {
    super::native_page::show_add(st);
    assert!(pick(st, name.to_owned()), "{name}");
}

#[cfg(test)]
mod tests {
    use super::super::native_page::{self, apply, owns};
    use super::*;
    use crate::source::Source;

    fn demo() -> AppState {
        AppState::new(Source::Demo, None, Default::default())
    }

    fn text(st: &mut AppState, row: u32, t: &str) {
        assert!(owns(row));
        apply(st, row, Some(Value::Text(t.into())));
    }

    fn ids(st: &AppState) -> Vec<u32> {
        native_page::rows_with_auto_offered(st, false).iter().filter_map(Row::id).collect()
    }

    fn shown(st: &AppState, row: u32) -> String {
        match native_page::rows_with_auto_offered(st, false).into_iter().find(|r| r.id() == Some(row)) {
            Some(Row::Text { value, .. }) => value,
            _ => panic!("no text row {row}"),
        }
    }

    #[test]
    fn a_provider_is_found_by_name_and_asks_only_for_what_it_needs() {
        let mut st = demo();
        assert!(ids(&st).contains(&NEW_URL) && ids(&st).contains(&ADD_CHATGPT), "one's own endpoint, and the plan");
        text(&mut st, PICK, "gro");
        assert!(ids(&st).contains(&NEW_URL), "half a name changes nothing yet");
        apply(&mut st, ADD, None);
        assert!(st.info.take().is_some() && st.config.native_agent.endpoints.is_empty(), "nor does it add one");
        text(&mut st, PICK, "groq");
        let now = ids(&st);
        assert!(
            now.contains(&NEW_KEY) && now.contains(&NEW_PAGE) && !now.contains(&NEW_URL) && !now.contains(&NEW_FIELD)
        );
        assert_eq!(shown(&st, NEW_ADDRESS), "https://api.groq.com/openai/v1/chat/completions");
        assert_eq!(shown(&st, NEW_NAME), "Groq");
        text(&mut st, PICK, "LM Studio");
        assert!(!ids(&st).contains(&NEW_KEY) && ids(&st).contains(&NEW_FIELD), "a host and no key");
        text(&mut st, PICK, "Azure AI Foundry");
        assert!(ids(&st).contains(&NEW_DEPLOYMENTS) && ids(&st).contains(&(NEW_FIELD + 1)));
        text(&mut st, PICK, "OrcaRouter");
        assert!(ids(&st).contains(&NEW_HEADER), "the headers it adds are shown");
        text(&mut st, PICK, CHATGPT);
        let now = ids(&st);
        assert_eq!(now.iter().filter(|i| **i == ADD_CHATGPT).count(), 1);
        assert!(!now.contains(&ADD));
        text(&mut st, PICK, OWN);
        assert!(ids(&st).contains(&NEW_URL) && shown(&st, NEW_NAME).is_empty());
    }

    #[test]
    fn a_provider_is_added_with_its_address_and_the_key_stays_out_of_the_settings() {
        let mut st = demo();
        text(&mut st, PICK, "Groq");
        text(&mut st, NEW_KEY, "sk-typed-secret");
        apply(&mut st, ADD, None);
        let e = st.config.native_agent.endpoints[0].clone();
        assert_eq!((e.name.as_str(), e.format), ("Groq", NativeFormat::Provider));
        assert_eq!(e.base_url, "https://api.groq.com/openai/v1/chat/completions");
        assert!(!format!("{:?}", st.config.native_agent).contains("sk-typed"));
        assert!(st.native_page.new.key.is_empty() && st.native_page.job.is_none(), "the demo asks nobody");
        // A second one of the same gets a name of its own, and an endpoint of one's own goes before.
        text(&mut st, PICK, "Groq");
        assert_eq!(shown(&st, NEW_NAME), "Groq 2");
        text(&mut st, PICK, OWN);
        text(&mut st, NEW_NAME, "Mine");
        text(&mut st, NEW_URL, "http://gw");
        apply(&mut st, ADD, None);
        let names: Vec<_> = st.config.native_agent.endpoints.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Mine", "Groq"]);
        let row = native_page::rows_with_auto_offered(&st, false)
            .into_iter()
            .find(|r| r.id() == Some(id(0, ADDRESS)))
            .unwrap();
        assert!(matches!(row, Row::Text { value, .. } if value == e.base_url), "the host stays in sight");
    }

    /// The settings cannot be written, so neither the provider nor its key is kept: the form has
    /// both again, and a close says so.
    #[test]
    fn a_provider_the_settings_do_not_take_is_in_the_form_again_with_its_key() {
        let scratch = crate::testing::Scratch::created("cs-provider-refused");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let mut st = demo();
        st.source = Source::Real(roots.clone());
        // A file where the settings' folder should be.
        let folder = roots.config_file().parent().unwrap().to_owned();
        std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
        std::fs::write(&folder, "").unwrap();
        text(&mut st, PICK, "Azure AI Foundry");
        text(&mut st, NEW_FIELD, "https://r.services.ai.azure.com");
        text(&mut st, NEW_DEPLOYMENTS, "mine, gpt-5");
        text(&mut st, NEW_KEY, "sk-typed-secret");
        let name = shown(&st, NEW_NAME);
        apply(&mut st, ADD, None);
        // As the close does.
        st.drain_config();
        let why = native_page::key_jobs::finish(&mut st).unwrap_err();
        assert!(why.contains("could not be added") && why.contains("close again") && !why.contains("sk-"), "{why}");
        assert!(st.config.native_agent.endpoints.is_empty());
        assert_eq!(st.native_page.new.key, "sk-typed-secret");
        assert_eq!(shown(&st, NEW_NAME), name);
        assert_eq!(shown(&st, NEW_FIELD), "https://r.services.ai.azure.com");
        assert_eq!(shown(&st, NEW_DEPLOYMENTS), "mine, gpt-5");
        native_page::key_jobs::finish(&mut st).expect("the second close exits");
    }

    /// The settings are slow to take a provider, and then do not. Meanwhile the form takes neither
    /// another one nor a second Add, so there is nothing its return could write over, and the key
    /// is never without a place.
    #[test]
    fn nothing_typed_is_lost_while_a_provider_waits_for_the_settings() {
        let scratch = crate::testing::Scratch::created("cs-provider-waits");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let mut st = demo();
        st.source = Source::Real(roots.clone());
        let folder = roots.config_file().parent().unwrap().to_owned();
        std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
        std::fs::write(&folder, "").unwrap();
        let hold = native_page::key_jobs::tests::hold(&mut st);
        text(&mut st, PICK, "Groq");
        text(&mut st, NEW_KEY, "sk-first");
        apply(&mut st, ADD, None);
        assert!(!ids(&st).iter().any(|row| (NEW_NAME..ADD_ROWS_END).contains(row)), "the form waits");
        for (row, typed) in [(PICK, "Mistral"), (NEW_NAME, "Mine"), (NEW_KEY, "sk-second")] {
            text(&mut st, row, typed);
        }
        apply(&mut st, ADD, None);
        st.drain_config();
        drop(hold);
        let why = native_page::key_jobs::finish(&mut st).unwrap_err();
        assert!(why.contains("Groq could not be added") && !why.contains("Mistral") && !why.contains("sk-"), "{why}");
        assert!(st.config.native_agent.endpoints.is_empty());
        assert_eq!((shown(&st, PICK), shown(&st, NEW_NAME)), ("Groq".into(), "Groq".into()));
        assert_eq!(st.native_page.new.key, "sk-first");

        // The user gives that one up for another: a close names only what is in the form.
        apply(&mut st, ADD, None);
        assert_eq!(st.native_page.new.key, "sk-first", "refused again");
        text(&mut st, PICK, "Mistral");
        text(&mut st, NEW_KEY, "sk-second");
        native_page::key_jobs::finish(&mut st).expect("nothing refused is left");
        apply(&mut st, ADD, None);
        let why = native_page::key_jobs::finish(&mut st).unwrap_err();
        assert!(why.contains("Mistral AI could not be added") && !why.contains("Groq"), "{why}");
    }

    /// Once the settings have it the form is free again, also when the key is then refused.
    #[test]
    fn the_form_is_empty_once_the_settings_have_the_provider() {
        let scratch = crate::testing::Scratch::created("cs-provider-taken");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let mut st = demo();
        st.source = Source::Real(roots);
        text(&mut st, PICK, "Groq");
        text(&mut st, NEW_KEY, "sk-first");
        // Nothing of this test reaches the store.
        native_page::key_jobs::tests::NO_THREADS.set(true);
        apply(&mut st, ADD, None);
        st.drain_config();
        let why = native_page::key_jobs::finish(&mut st).unwrap_err();
        native_page::key_jobs::tests::NO_THREADS.set(false);
        assert!(why.contains("the key of Groq") && !why.contains("could not be added"), "{why}");
        let secret = st.config.native_agent.endpoints[0].secret();
        assert_eq!(st.native_page.typed_keys.get(&secret).map(String::as_str), Some("sk-first"), "in its own field");
        assert!(!st.native_page.new.has_key() && shown(&st, NEW_NAME).is_empty() && ids(&st).contains(&NEW_URL));
    }

    /// Windows keeps one key for names that differ only by case.
    #[test]
    fn a_name_that_differs_only_by_case_is_taken() {
        let mut st = demo();
        for name in ["Gateway", "gateway", "GATEWAY"] {
            text(&mut st, NEW_NAME, name);
            text(&mut st, NEW_URL, "http://gw");
            apply(&mut st, ADD, None);
        }
        assert_eq!(st.config.native_agent.endpoints.len(), 1);
        assert!(st.info.is_some(), "and says so");
        text(&mut st, NEW_NAME, "GROQ");
        apply(&mut st, ADD, None);
        text(&mut st, PICK, "Groq");
        assert_eq!(shown(&st, NEW_NAME), "Groq 2", "nor is it proposed");
    }

    #[test]
    fn a_host_is_needed_where_there_is_none_and_can_be_changed_later() {
        let mut st = demo();
        text(&mut st, PICK, "Databricks");
        apply(&mut st, ADD, None);
        assert!(st.info.take().is_some() && st.config.native_agent.endpoints.is_empty(), "no workspace yet");
        text(&mut st, NEW_FIELD, "dbc.cloud.databricks.com");
        apply(&mut st, ADD, None);
        assert_eq!(st.config.native_agent.endpoints[0].base_url, "https://dbc.cloud.databricks.com");
        text(&mut st, id(0, FIELD), "http://not.secure");
        assert_eq!(st.config.native_agent.endpoints[0].base_url, "https://dbc.cloud.databricks.com", "kept");
        text(&mut st, id(0, FIELD), "https://other.example");
        let e = &st.config.native_agent.endpoints[0];
        assert_eq!(e.base_url, "https://other.example");
        assert_eq!(address_of(e.provider.as_ref().unwrap()).unwrap(), e.base_url);
    }

    #[test]
    fn changing_a_provider_host_discards_its_window() {
        let mut st = demo();
        text(&mut st, PICK, "Azure AI Foundry");
        text(&mut st, NEW_FIELD, "https://r.services.ai.azure.com");
        text(&mut st, NEW_DEPLOYMENTS, "gpt-5");
        apply(&mut st, ADD, None);
        st.config.native_agent.endpoints[0].models[0].window.report(98_000);
        assert_eq!(st.config.native_agent.endpoints[0].window_of("gpt-5"), Some(98_000));
        text(&mut st, id(0, FIELD), "https://other.services.ai.azure.com");
        assert_eq!(st.config.native_agent.endpoints[0].window_of("gpt-5"), None);
    }

    #[test]
    fn an_openrouter_variant_tracks_its_base_without_claiming_its_report() {
        claude_switch_agent::runtime::install_crypto();
        use claude_switch_agent::{Config, Secret, fake::FakeModel, probe};
        use serde_json::json;
        let server = FakeModel::start(vec![]);
        let mut config = Config::for_provider(
            providers::Choice { id: "openrouter".into(), values: Default::default() },
            Secret::new("fake"),
            "",
        );
        config.reroute = Some(server.url.clone());
        let endpoint = Endpoint {
            provider: Some(Provider { id: "openrouter".into(), ..Default::default() }),
            format: NativeFormat::Provider,
            ..Default::default()
        };
        let mut cfg = claude_switch_core::config::NativeAgent::default();
        cfg.add_endpoint(endpoint);
        let variant = "vendor/new-model:free";
        for (size, tools) in [(77_000, vec!["tools"]), (55_000, vec![]), (88_000, vec![])] {
            server.set_models(
                200,
                json!({"data":[
                    {"id":variant,"supported_parameters":["tools"]},
                    {"id":"vendor/new-model","context_length":size,"supported_parameters":tools}
                ]}),
            );
            let read = probe::models_named_checked(&config, &[]).unwrap();
            assert!(crate::dialogs::merge_native_models(&mut cfg, 0, read));
            let endpoint = &cfg.endpoints[0];
            assert_eq!(providers::model_window(Some(&cfg), endpoint, variant), Some(size));
            let own = endpoint.models.iter().find(|m| m.id == variant).unwrap();
            assert_eq!(own.window, Default::default());
        }
    }

    #[test]
    fn readding_a_catalogued_deployment_uses_its_saved_window_first() {
        let mut st = demo();
        text(&mut st, PICK, "Azure AI Foundry");
        text(&mut st, NEW_FIELD, "https://r.services.ai.azure.com");
        text(&mut st, NEW_DEPLOYMENTS, "gpt-5");
        apply(&mut st, ADD, None);
        assert!(st.effective_window_for(&st.config.native_agent.endpoints[0], "gpt-5").unwrap() > 98_000);
        st.config.native_agent.endpoints[0].models[0].window.report(98_000);
        for names in ["other", "gpt-5"] {
            text(&mut st, id(0, TYPED), names);
            apply(&mut st, id(0, USE_TYPED), None);
            assert_eq!(st.config.native_agent.endpoints[0].models[0].id, names);
        }
        assert_eq!(st.config.native_agent.endpoints[0].window_of("gpt-5"), Some(98_000));
    }

    #[test]
    fn removing_and_readding_a_named_deployment_keeps_its_window() {
        let mut st = demo();
        text(&mut st, PICK, "Azure AI Foundry");
        text(&mut st, NEW_FIELD, "https://r.services.ai.azure.com");
        text(&mut st, NEW_DEPLOYMENTS, "production-chat");
        apply(&mut st, ADD, None);
        st.config.native_agent.endpoints[0].models[0].window.reported = Some(98_000);
        for names in ["other", "production-chat"] {
            text(&mut st, id(0, TYPED), names);
            apply(&mut st, id(0, USE_TYPED), None);
            assert_eq!(st.config.native_agent.endpoints[0].models[0].id, names);
        }
        assert_eq!(st.config.native_agent.endpoints[0].window_of("production-chat"), Some(98_000));
    }

    #[test]
    fn models_the_user_names_stay_when_the_list_is_read_again() {
        let mut st = demo();
        text(&mut st, PICK, "Azure AI Foundry");
        text(&mut st, NEW_FIELD, "https://r.services.ai.azure.com");
        text(&mut st, NEW_DEPLOYMENTS, "mine, gpt-5,mine");
        apply(&mut st, ADD, None);
        let e = &st.config.native_agent.endpoints[0];
        let names = |m: &[NativeModel]| m.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(names(&e.models), ["mine", "gpt-5"]);
        assert!(st.effective_window_for(e, &e.models[1].id).is_some(), "the catalogue knows it");
        let live = |id: &str| Listed {
            id: id.into(),
            window: None,
            live_window: false,
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        };
        assert_eq!(names(&merged(e, vec![live("Phi-4"), live("mine")])), ["mine", "gpt-5", "Phi-4"]);
        st.config.native_agent.endpoints[0].models = merged(e, vec![live("Phi-4")]);
        text(&mut st, id(0, TYPED), "other");
        apply(&mut st, id(0, USE_TYPED), None);
        let e = &st.config.native_agent.endpoints[0];
        assert_eq!(names(&e.models), ["other", "Phi-4"]);
        let many = (0..100).map(|n| live(&format!("m{n}"))).collect();
        assert_eq!(merged(e, many).len(), MODELS);
        let mut stored = e.clone();
        stored.provider.as_mut().unwrap().typed = (0..100).flat_map(|n| [format!("m{n}"), format!("m{n}")]).collect();
        let models = merged(&stored, Vec::new());
        assert_eq!(models.len(), MODELS);
        assert_eq!(models.last().unwrap().id, format!("m{}", MODELS - 1));
    }

    #[test]
    fn rereading_a_named_model_replaces_its_discovered_window_but_keeps_an_override() {
        let mut st = demo();
        text(&mut st, PICK, "Azure AI Foundry");
        text(&mut st, NEW_FIELD, "https://r.services.ai.azure.com");
        text(&mut st, NEW_DEPLOYMENTS, "production-chat");
        apply(&mut st, ADD, None);
        let live = |window| {
            vec![Listed {
                id: "production-chat".into(),
                window: Some(window),
                live_window: true,
                efforts: vec!["low".into()],
                image_input: None,
                gateway_provider: None,
                default_effort: None,
            }]
        };
        let e = &mut st.config.native_agent.endpoints[0];
        e.models = merged(e, live(131_072));
        assert_eq!(e.models[0].window.reported, Some(131_072));
        assert_eq!(e.models[0].efforts, ["low"]);
        e.models = merged(e, live(8_192));
        assert_eq!(e.models[0].window.reported, Some(8_192));
        let mut fallback = live(131_072);
        fallback[0].live_window = false;
        e.models = merged(e, fallback);
        assert_eq!(e.models[0].window.reported, Some(8_192));
        let mut missing = live(131_072);
        missing[0].live_window = false;
        missing[0].window = None;
        e.models = merged(e, missing);
        assert_eq!(e.models[0].window.reported, Some(8_192));
        e.models[0].window.edit(Some(4_096));
        e.models = merged(e, live(16_384));
        assert_eq!(e.models[0].window.typed, Some(4_096));
        assert_eq!(e.models[0].window.reported, Some(16_384));
    }

    #[test]
    fn a_named_model_keeps_its_gateway_backend_until_the_list_says_otherwise() {
        claude_switch_agent::runtime::install_crypto();
        use claude_switch_agent::{Config, Secret, fake::FakeModel, probe};
        use claude_switch_core::config::{GatewayProvider, NativeAgent};
        use serde_json::json;
        let server = FakeModel::start(vec![]);
        let choice = providers::Choice { id: "lmstudio".into(), values: Default::default() };
        let mut config = Config::for_provider(choice, Secret::new("fake"), "");
        config.reroute = Some(server.url.clone());
        let mut cfg = NativeAgent::default();
        cfg.add_endpoint(Endpoint {
            provider: Some(Provider { id: "lmstudio".into(), typed: vec!["opus".into()], ..Default::default() }),
            format: NativeFormat::Provider,
            ..Default::default()
        });
        let route = |id: &str, by: &str| json!({"id": id, "owned_by": "model-gateway", "gateway_provider": by});
        let read = |data: serde_json::Value| {
            server.set_models(200, json!({"data": data}));
            probe::models_named_checked(&config, &["opus".into()]).unwrap()
        };
        let backend = |cfg: &NativeAgent, id: &str| {
            cfg.endpoints[0].models.iter().find(|m| m.id == id).expect("kept").gateway_provider
        };
        let all = json!([route("opus", "Claude"), route("named-gpt", "Codex")]);
        crate::dialogs::merge_native_models(&mut cfg, 0, read(all.clone()));
        assert_eq!(backend(&cfg, "opus"), Some(GatewayProvider::Claude));

        // The gateway leaves Claude's models out while that account is down.
        crate::dialogs::merge_native_models(&mut cfg, 0, read(json!([route("named-gpt", "Codex")])));
        assert_eq!(backend(&cfg, "opus"), Some(GatewayProvider::Claude), "the list left it out");

        // The built-in list, shown when a read fails, knows no backends.
        let mut failed = read(all);
        failed.fallback = true;
        for model in &mut failed.models {
            model.gateway_provider = None;
        }
        crate::dialogs::merge_native_models(&mut cfg, 0, failed);
        assert_eq!(backend(&cfg, "opus"), Some(GatewayProvider::Claude), "the read failed");
        assert_eq!(backend(&cfg, "named-gpt"), Some(GatewayProvider::Codex), "the read failed");

        // Listed without a backend, it is that server's own model.
        crate::dialogs::merge_native_models(&mut cfg, 0, read(json!([{"id": "opus"}])));
        assert_eq!(backend(&cfg, "opus"), None);
    }

    #[test]
    fn a_model_with_a_typed_window_stays_when_the_list_leaves_it_out() {
        let live = |id: &str| Listed {
            id: id.into(),
            window: Some(200_000),
            live_window: true,
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        };
        let had = |id: &str, manual: bool| NativeModel {
            id: id.into(),
            window: claude_switch_core::config::ModelWindow {
                typed: manual.then_some(1_000_000),
                reported: (!manual).then_some(1_000_000),
                ..Default::default()
            },
            ..NativeModel::default()
        };
        let mut e = Endpoint { models: vec![had("typed", true), had("found", false)], ..Endpoint::default() };
        let names = |m: &[NativeModel]| m.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        e.models = read_again(&e, vec![live("other")]);
        assert_eq!(names(&e.models), ["other", "typed"]);
        assert_eq!(e.window_of("typed"), Some(1_000_000));
        // Listed again, it still has the typed window.
        e.models = read_again(&e, vec![live("typed"), live("other")]);
        assert_eq!(names(&e.models), ["typed", "other"]);
        assert_eq!(e.window_of("typed"), Some(1_000_000));
        // A full list drops a model without a typed window for it.
        let full = read_again(&e, (0..100).map(|n| live(&format!("m{n}"))).collect());
        assert_eq!(full.len(), MODELS);
        assert_eq!(full.last().unwrap().id, "typed");
        // Its window cleared, it goes with the next list.
        e.models[0].window.edit(None);
        assert_eq!(names(&read_again(&e, vec![live("other")])), ["other"]);
    }

    #[test]
    fn a_provider_of_a_newer_version_is_shown_and_can_only_be_removed() {
        let mut st = demo();
        st.config.native_agent.add_endpoint(Endpoint {
            name: "New".into(),
            format: NativeFormat::Provider,
            provider: Some(Provider { id: "from-the-future".into(), ..Provider::default() }),
            ..Endpoint::default()
        });
        native_page::load(&mut st);
        assert!(ids(&st).starts_with(&[id(0, ADDRESS), id(0, native_page::REMOVE)]));
        let e = st.config.native_agent.endpoints[0].clone();
        assert!(crate::native_chat_tab::config_for(&st.source, &e, "m", None).unwrap_err().contains("does not know"));
        apply(&mut st, id(0, native_page::REMOVE), None);
        assert!(st.config.native_agent.endpoints.is_empty());
    }

    #[test]
    fn a_key_does_not_follow_a_provider_that_moved() {
        let mut st = demo();
        text(&mut st, PICK, "Groq");
        apply(&mut st, ADD, None);
        let mut e = st.config.native_agent.endpoints[0].clone();
        assert!(crate::native_chat_tab::config_for(&st.source, &e, "m", None).is_ok());
        e.base_url = "https://api.groq.example/v1".into();
        let why = crate::native_chat_tab::config_for(&st.source, &e, "m", None).unwrap_err();
        assert!(why.contains("https://api.groq.com") && why.contains("add it again"), "{why}");
    }

    #[test]
    fn commands_run_without_the_providers_keys_and_only_a_marked_cache_is_waited_for() {
        let mut st = demo();
        let removed = st.native_env_remove();
        for name in ["GROQ_API_KEY", "GOOGLE_API_KEY", "DATABRICKS_TOKEN"] {
            assert!(removed.iter().any(|n| n == name), "{name}");
        }
        for name in ["Groq", "MiniMax"] {
            text(&mut st, PICK, name);
            apply(&mut st, ADD, None);
        }
        let waits = |i: usize| crate::native_chat_tab::keeps_cache(&st.config.native_agent.endpoints[i]);
        assert!(!waits(0) && waits(1), "MiniMax speaks Anthropic's format");
    }
}
