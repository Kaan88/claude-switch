use super::*;

use super::terminal_appearance;
use crate::termtheme::{self, ACCENT_SOURCES, PRESETS, WINDOW_THEMES, preset_index};
use claude_switch_core::WorkersUse;
use claude_switch_core::compact::{FocusKind, HardPoint};
use claude_switch_core::config::{TERMINAL_FONT_MAX, TERMINAL_FONT_MIN, TerminalCursor, terminal_opacity};
use mdshared_app::backdrop::Backdrop;
use mdshared_ui::colour_picker::parse_hex;
use mdshared_ui::settings::{Form, Outcome, Row, Value};

mod appearance;
mod cc_advanced;
mod cc_status;
pub(crate) mod cc_updates;
mod chat_page;
mod claude_code;
mod mcp;
mod meaning;
mod native_instructions;
mod native_page;
mod native_providers;
mod pages;
pub(crate) mod peek;
mod remote;
mod theme_editor;
mod tiles;
pub(crate) use cc_advanced::Page as CcPage;
pub(crate) use cc_status::Read as CcRead;
pub(crate) use chat_page::CHAT;
pub(crate) use claude_code::CLAUDE_CODE;
pub(crate) use mcp::MCP_SERVERS;
pub(crate) use mcp::Read as McpRead;
pub(crate) use mcp::{Plan as McpPlan, run_plan as mcp_run};
pub(crate) use native_instructions::global as native_global;
pub(crate) use native_page::NATIVE_AGENT;
pub(crate) use native_page::Read as NativeRead;
pub(crate) use native_page::key_jobs::{finish as finish_key_jobs, startup as start_key_jobs};
pub(crate) use native_page::{AutoCheckError, AutoCheckRequest};
pub(crate) use pages::Settings;
pub(crate) use remote::refresh as refresh_remote_rows;

/// A merge or a refusal can replace a list after the form drew the local edit.
pub(crate) fn refresh_native_rows_after_save(st: &mut AppState, before: &claude_switch_core::config::NativeAgent) {
    let agent = &st.config.native_agent;
    let rules_changed = agent.rules != before.rules
        || agent.outside_sandbox_rules != before.outside_sandbox_rules
        || agent.auto_writable != before.auto_writable
        || agent.auto_extra_sites != before.auto_extra_sites;
    let lists_changed = agent.endpoints == before.endpoints
        && (rules_changed
            || agent.card_reviewer != before.card_reviewer
            || agent.mcp != before.mcp
            || agent.mcp_allowed != before.mcp_allowed
            || agent.search != before.search
            || agent.search_default != before.search_default);
    // An endpoint refresh already redraws the page, but open tabs still need the merged rules.
    if rules_changed {
        st.sync_native_rules(crate::native_chat_tab::RulesFrom::AfterSave);
    }
    refresh_native_endpoint_rows(st, &before.endpoints);
    if lists_changed {
        native_page::refresh_open(st);
        refresh_search(st);
    }
}

pub(crate) fn refresh_native_endpoint_rows(st: &mut AppState, before: &[claude_switch_core::config::Endpoint]) {
    native_page::refresh_after_save(st, before);
    if st.config.native_agent.endpoints != before
        && let Some(Dialog::Settings(page)) = &st.dialog
    {
        if page.category() != NATIVE_AGENT
            && st
                .config
                .native_agent
                .endpoints
                .iter()
                .any(|e| e.chatgpt && !before.iter().any(|old| old.chatgpt && old.name == e.name))
        {
            native_page::key_jobs::load_accounts(st);
        }
        refresh_search(st);
    }
}

fn refresh_search(st: &mut AppState) {
    if let Some(Dialog::Settings(mut page)) = st.dialog.take_if(|d| matches!(d, Dialog::Settings(_))) {
        page.refresh_search(st);
        st.dialog = Some(Dialog::Settings(page));
    }
}

impl AppState {
    pub(crate) fn show_reviewer_off(&mut self) {
        if let Some(Dialog::Settings(page)) = &mut self.dialog
            && page.category() == native_page::PERMISSIONS
        {
            page.form.set_value(native_page::CARD_REVIEWER, Value::Choice(0));
        }
    }
}

pub(crate) fn refresh_native_page(st: &mut AppState) {
    native_page::refresh_open(st);
}

pub(crate) fn merge_native_models(
    cfg: &mut claude_switch_core::config::NativeAgent,
    index: usize,
    read: claude_switch_agent::probe::ModelRead,
) -> bool {
    let endpoint = &cfg.endpoints[index];
    let mut merged = native_providers::read_again(endpoint, read.models);
    for model in &mut merged {
        let old = endpoint.models.iter().find(|old| old.id == model.id);
        // A failed read says nothing new about what this endpoint accepts.
        if read.fallback {
            model.image_input = old.and_then(|old| old.image_input);
        }
        // Nor about the backend of a model, as a list says nothing of one it leaves out.
        if read.fallback || read.kept.contains(&model.id) {
            model.gateway_provider = old.and_then(|old| old.gateway_provider);
        }
    }
    let mut changed = endpoint.models != merged;
    if changed {
        cfg.replace_models(index, merged);
    }
    let endpoint = &mut cfg.endpoints[index];
    // Also when it names none: the file then says so, unlike one that never had them.
    if !read.fallback && endpoint.chatgpt && endpoint.speed_tiers.as_ref() != Some(&read.speed_tiers) {
        endpoint.speed_tiers = Some(read.speed_tiers);
        changed = true;
    }
    for (name, size) in read.base_windows {
        changed |= cfg.report_window(index, name, size);
    }
    changed
}

#[cfg(test)]
pub(crate) fn open_native_settings(st: &mut AppState) {
    st.dialog = Some(settings_page(st, Some(NATIVE_AGENT)));
}

#[cfg(test)]
pub(crate) fn close_settings(st: &mut AppState) {
    settings_event(st, SettingsEvent::Form(Outcome::Closed));
}

#[cfg(test)]
pub(crate) fn native_settings_url(st: &mut AppState, i: usize, url: &str) {
    native_page::test_set_url(st, i, url);
}

#[cfg(test)]
pub(crate) fn native_settings_key_env(st: &mut AppState, i: usize, name: &str) {
    native_page::test_set_key_env(st, i, name);
}

#[cfg(test)]
pub(crate) fn native_settings_typed_models(st: &mut AppState, i: usize, text: &str) {
    native_page::test_set_typed_models(st, i, text);
}

#[cfg(test)]
pub(crate) fn native_settings_read_models(st: &mut AppState, i: usize) {
    native_page::start(st, i, true);
}

#[cfg(test)]
pub(crate) fn native_settings_test_endpoint(st: &mut AppState, i: usize) {
    native_page::start(st, i, false);
}

#[cfg(test)]
pub(crate) fn native_settings_take_job(st: &mut AppState) -> bool {
    native_page::take_job(st)
}

pub(crate) const TERMINAL: &str = "Terminal";
const GENERAL: &str = "General";
const EDIT_FOCUS: u32 = 80101;
const EDIT_CHIPS: u32 = 80102;
const BACK: u32 = 80103;
pub(super) const HANDOVERS: &str = "Handovers";
pub(super) const SESSIONS: &str = "Sessions";

pub(crate) use meaning::refresh as refresh_sessions_page;

type Page = (&'static str, fn(&AppState) -> Vec<Row>);
// In display order. Adding a category only needs a label and a row builder here.
const PAGES: &[Page] = &[
    (GENERAL, general),
    ("Appearance", appearance::rows),
    (TERMINAL, terminal),
    (SESSIONS, sessions),
    (HANDOVERS, handovers),
    (CHAT, chat_page::rows),
    (claude_code::CLAUDE_CODE, claude_code::rows),
    (cc_advanced::ADVANCED, cc_advanced::rows),
    (cc_status::STATUS, cc_status::rows),
    (cc_updates::UPDATES, cc_updates::rows),
    (NATIVE_AGENT, native_page::rows),
    (native_page::PERMISSIONS, native_page::permissions),
    (native_page::TOOLS, native_page::tools),
    (native_page::INSTRUCTIONS, native_page::instructions),
    (crate::workers_page::WORKERS, workers),
    (remote::NAME, remote::rows),
];

fn page_index(name: &str) -> usize {
    PAGES.iter().position(|(n, _)| *n == name).expect("known Settings page")
}

fn pages() -> &'static [Page] {
    PAGES
}

const SET_WORKERS: u32 = 1;
const SET_EMBEDDED: u32 = 2;
const SET_ARCHIVED: u32 = 3;
const SET_WORKERS_SHOWN: u32 = 4;
const SET_THEME: u32 = 5;
const SET_TERM_COLOURS: u32 = 6;
const SET_TERM_FONT: u32 = 7;
const SET_BACKDROP: u32 = 8;
const SET_ACCENT: u32 = 9;
const SET_ACCENT_COLOUR: u32 = 10;
const SET_REDUCE_MOTION: u32 = 11;
const SET_CORNERS: u32 = 12;
const SET_SHADOWS: u32 = 13;
const SET_CURSOR_BLINK: u32 = 14;
const SET_TERM_BACKGROUND: u32 = 15;
const SET_TERM_FOREGROUND: u32 = 16;
const SET_TERM_ACCENT: u32 = 17;
const SET_HIDDEN: u32 = 18;
const SET_USAGE: u32 = 19;
const SET_ATTENTION: u32 = 71;
const SET_NATIVE_PREVIEW: u32 = 137;
const SET_USAGE_WARNINGS: u32 = 72;
const SET_TRAY: u32 = 73;
const SET_CLOSE_TO_TRAY: u32 = 74;
const SET_RESTORE_TABS: u32 = 87;
const FORGET_HANDOVER_CONSENTS: u32 = 90;
const SET_SUGGEST_TOPICS: u32 = 91;
const SYNC_WORKERS: u32 = 94;
const SET_HANDOVER_AGENT: u32 = 95;
const SET_HANDOVER_MODEL: u32 = 96;
/// Settings › Workers: claude-workers on or off, and the test calls again.
const SET_USE_WORKERS: u32 = 180;
const TEST_WORKERS: u32 = 181;
const TEST_OPENCODE: u32 = 182;
const SET_AUTO_HANDOVER: u32 = 97;
const SET_AUTO_PERCENT: u32 = 98;
const SET_CONTINUE_IN: u32 = 120;
/// Per [`FocusKind`]: the text row is `FOCUS_TEXT + 2 * index`, its Reset button the next id.
const FOCUS_TEXT: u32 = 121;
#[cfg(test)]
const SET_DEFAULT_FOCUS: u32 = FOCUS_TEXT;
#[cfg(test)]
const RESET_DEFAULT_FOCUS: u32 = FOCUS_TEXT + 1;

fn focus_ids(kind: FocusKind) -> (u32, u32) {
    let text = FOCUS_TEXT + 2 * kind.index() as u32;
    (text, text + 1)
}

fn focus_kind_of(id: u32) -> Option<(FocusKind, bool)> {
    FocusKind::ALL.into_iter().find_map(|kind| {
        let (text, reset) = focus_ids(kind);
        (id == text || id == reset).then_some((kind, id == reset))
    })
}
const SET_CLASSIC_VIEW: u32 = 99;
const SET_CHAT_READING: u32 = 130;
const SET_TRIM_IDLE: u32 = 131;
const SET_SLEEP_IDLE: u32 = 132;

/// The choice row's labels for [`SLEEP_CHOICES`](claude_switch_core::config::SLEEP_CHOICES), and
/// the saved time's place in it (a time saved by hand that the list lacks is added to it).
fn sleep_choices(st: &AppState) -> (Vec<u16>, usize) {
    let saved = st.config.idle_tabs.sleep_minutes;
    let mut minutes = claude_switch_core::config::SLEEP_CHOICES.to_vec();
    if !minutes.contains(&saved) {
        minutes.push(saved);
        minutes.sort_unstable();
    }
    let at = minutes.iter().position(|m| *m == saved).unwrap_or(0);
    (minutes, at)
}

fn sleep_label(minutes: u16) -> String {
    match minutes {
        0 => "Never".into(),
        m if m % 60 == 0 => format!("After {} h idle", m / 60),
        m => format!("After {m} min idle"),
    }
}
const SET_ROLLOVER_TRIGGER: u32 = 133;
const SET_IDLE_OFFER: u32 = 134;
const SET_IDLE_TOKENS: u32 = 135;
const SET_CLEANUP_HANDED_OVER: u32 = 136;
const IDLE_TOKEN_STEPS: [u64; 6] = [50_000, 80_000, 100_000, 150_000, 200_000, 250_000];

fn idle_token_choices(st: &AppState) -> Vec<u64> {
    let saved = st.config.compact.idle_tokens;
    let mut choices = IDLE_TOKEN_STEPS.to_vec();
    if !choices.contains(&saved) {
        choices.push(saved);
        choices.sort_unstable();
    }
    choices
}
/// Settings › Sessions, Housekeeping: the build folders, and the page itself.
const SET_BUILD_FOLDERS: u32 = 260;
const OPEN_HOUSEKEEPING: u32 = 261;
const BUILD_FOLDERS_EXAMPLE: &str =
    if cfg!(windows) { r"D:\cargo-build; E:\cargo-target" } else { "/data/cargo-build; /data/cargo-target" };

/// The build folders as typed: separated by `;` or new lines, blanks dropped.
fn build_folders(text: &str) -> Vec<String> {
    text.split([';', '\n']).map(str::trim).filter(|f| !f.is_empty()).map(str::to_owned).collect()
}
const CLAUDE_POINT: u32 = 172;

/// The models the page names the points for: one with a 1M context and one with 200K.
const SHOWN_MODELS: [&str; 2] = ["claude-opus-5-6", "claude-sonnet-4-6"];

/// Where a percentage of the model's context lands for the shown models (Opus 5.6 has 1M,
/// Sonnet 4.6 200K): "Opus 5.6 400K · Sonnet 4.6 80K". Short: a help line has one line.
fn tokens_at(percent: u8) -> String {
    use crate::auto_handover::{Limits, model_label, model_window, tokens_label};
    SHOWN_MODELS
        .map(|model| {
            let window = model_window(Some(model), 0, &Limits::default());
            format!("{} {}", model_label(model), tokens_label(window * u64::from(percent) / 100))
        })
        .join(" · ")
}

/// Whether Claude Code's own compaction is on for the current account (`autoCompactEnabled` in its
/// `.claude.json`) and where it would compact for Opus, read live from `settings.json` and env
/// (`autoCompactWindow` per model and top level, `CLAUDE_CODE_AUTO_COMPACT_WINDOW`,
/// `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE`).
fn claude_points(st: &AppState) -> (String, String) {
    #[cfg(test)]
    claude_code::READS.set(claude_code::reads() + 1);
    use crate::auto_handover::{account_limits, point, tokens_label};
    let account = st.current();
    let enabled = match &st.source {
        crate::source::Source::Real(roots) => claude_switch_core::accounts::auto_compact_enabled(roots, account),
        crate::source::Source::Demo => true,
    };
    let limits = account_limits(&account.cli_dir, Some(SHOWN_MODELS[0]));
    let (window, at) = point(Some(SHOWN_MODELS[0]), 0, &limits, HardPoint::Claude);
    let opus_point = tokens_label(at);
    let window_label = tokens_label(window);
    let detail = match (limits.window, limits.percent) {
        (None, None) => format!("in a {window_label} window, its defaults"),
        _ => format!("in this account's {window_label} window"),
    };
    let help = if enabled {
        format!("Compacts at {opus_point} ({detail}) without auto handover.")
    } else {
        format!("Off in Claude Code. If on, compacts at {opus_point} ({detail}).")
    };
    (if enabled { "On" } else { "Off" }.to_owned(), help)
}

/// The hard point's choices: token counts (the default 250K among them), then percentages of
/// the model's context, then Claude Code's own point; a saved one not among them is added.
fn auto_points(st: &AppState) -> Vec<HardPoint> {
    crate::auto_handover::point_choices([st.config.compact.auto_point])
}

fn point_text(point: HardPoint) -> String {
    crate::auto_handover::point_choice_label(point)
}

fn update_handover_prefs(st: &mut AppState, change: impl FnOnce(&mut claude_switch_core::compact::Preferences)) {
    save_handover_prefs(st, change);
    refresh_handover_page(st);
}

fn save_handover_prefs(st: &mut AppState, change: impl FnOnce(&mut claude_switch_core::compact::Preferences)) {
    let result = match &st.source {
        crate::source::Source::Real(roots) => claude_switch_core::config::update_compact(roots, |prefs| {
            change(prefs);
            Ok(())
        })
        .map(|prefs| st.config.compact = prefs),
        crate::source::Source::Demo => {
            change(&mut st.config.compact);
            Ok(())
        }
    };
    if let Err(e) = result {
        st.error("Handover setting was not saved", e.to_string());
    }
}

/// Shows the helpers again after a test or switch on the open
/// Handovers or Workers page.
pub(crate) fn refresh_helper_rows(st: &mut AppState) {
    let rows = match &st.dialog {
        Some(Dialog::Settings(s)) if s.category() == HANDOVERS && s.form.value(FOCUS_TEXT).is_none() => handovers(st),
        Some(Dialog::Settings(s)) if s.category() == crate::workers_page::WORKERS => workers(st),
        _ => return,
    };
    if let Some(Dialog::Settings(settings)) = &mut st.dialog {
        settings.form.set_rows(rows);
    }
}

/// Shows what the Claude Code pages read or saved in the background. True when there was something.
pub(crate) fn take_claude_code_jobs(st: &mut AppState) -> bool {
    cc_advanced::take_job(st)
        | cc_status::take_job(st)
        | mcp::take_job(st)
        | crate::pieces::take_job(st)
        | native_page::take_job(st)
        | native_instructions::take_job(st)
}

/// Settings, after the one-time question about OpenCode or claude-workers when either was
/// found and never asked about (`helpers_offer`); the page opens once it is answered.
pub(crate) fn settings(st: &mut AppState, category: Option<&str>) -> Dialog {
    {
        let (opencode, workers) = st.helpers_found();
        let page = pages()
            .iter()
            .map(|(n, _)| *n)
            .find(|n| Some(*n) == category.or(st.settings_category))
            .unwrap_or(pages()[0].0);
        if let Some(question) = st.helper_question(opencode, workers, Some(page)) {
            return question;
        }
    }
    settings_page(st, category)
}

pub(crate) fn is_native_settings_page(name: &str) -> bool {
    native_page::is_native(name)
}

pub(crate) fn settings_page(st: &mut AppState, category: Option<&str>) -> Dialog {
    native_instructions::load(st);
    let category = category.or(st.settings_category);
    let index = pages().iter().position(|(name, _)| Some(*name) == category).unwrap_or(0);
    if !native_page::is_native(pages()[index].0) {
        native_page::sync_endpoint_rows(st);
        native_page::key_jobs::load_accounts(st);
    }
    prepare_page(st, index);
    st.settings_category = Some(pages()[index].0);
    Dialog::Settings(Box::new(Settings::new(st, index)))
}

/// Fresh data for a page that shows more than settings: the accounts' agents and the saved
/// handover preferences (another window may have changed them).
fn prepare_page(st: &mut AppState, index: usize) {
    if pages()[index].0 == cc_advanced::ADVANCED {
        cc_advanced::load(st);
    }
    if pages()[index].0 == crate::workers_page::WORKERS {
        crate::workers_page::load(st);
    }
    if pages()[index].0 == cc_status::STATUS {
        cc_status::load(st);
        mcp::load(st);
    }
    if native_page::is_native(pages()[index].0) {
        native_page::reset_panel(st);
        native_page::load(st);
    }
    if pages()[index].0 == HANDOVERS {
        if let crate::source::Source::Real(roots) = &st.source {
            st.config.compact = claude_switch_core::config::load(roots).compact;
        }
        st.load_settings_agents();
    }
}

fn refresh_handover_page(st: &mut AppState) {
    let rows = if matches!(&st.dialog, Some(Dialog::Settings(s)) if s.form.value(FOCUS_TEXT).is_some()) {
        focus_texts(st)
    } else {
        handovers(st)
    };
    if let Some(Dialog::Settings(settings)) = &mut st.dialog
        && settings.category() == HANDOVERS
    {
        settings.form.set_rows(rows);
    }
}

pub(crate) enum SettingsEvent {
    Form(Outcome),
    Page(usize),
}

pub(crate) fn settings_event(st: &mut AppState, event: SettingsEvent) {
    match event {
        SettingsEvent::Form(outcome) => {
            settings_outcome(st, outcome);
            st.drop_replaced_session();
        }
        SettingsEvent::Page(index) => {
            if let Some((name, _)) = pages().get(index)
                && let Some(Dialog::Settings(mut settings)) = st.dialog.take_if(|d| matches!(d, Dialog::Settings(_)))
            {
                let leaving_native = native_page::is_native(settings.category()) && !native_page::is_native(name);
                if settings.category() == NATIVE_AGENT && *name != NATIVE_AGENT {
                    st.flush_native_window_edits();
                }
                prepare_page(st, index);
                settings.reveal_search_result(st, index);
                settings.show_page(st, index);
                st.settings_category = Some(name);
                st.dialog = Some(Dialog::Settings(settings));
                if leaving_native {
                    st.follow_native_settings();
                    st.apply_pending_native_model_refreshes();
                }
            }
        }
    }
}

fn editor_form(st: &AppState, id: u32) -> Form {
    let (title, rows, parent) = if id == EDIT_CHIPS {
        ("Quick commands in Claude tabs", chat_page::chips(st), CHAT)
    } else {
        ("Summary texts for Claude and native tabs", focus_texts(st), HANDOVERS)
    };
    let mut form = Form::new(title, rows).single_page().undo(true);
    form.set_footer_action(Some((BACK, format!("‹ {parent}"))));
    form
}

fn page_form(st: &AppState, index: usize) -> Form {
    let (name, rows) = pages()[index];
    let title = match name {
        CHAT => "Chat in Claude tabs".into(),
        name if native_page::is_native(name) => native_page::title(st, name),
        _ => name.to_owned(),
    };
    let mut form = Form::new(title, rows(st)).single_page().undo(true);
    for id in [SET_ACCENT_COLOUR, SET_TERM_BACKGROUND, SET_TERM_FOREGROUND, SET_TERM_ACCENT] {
        // Changes stay in the picker until Apply, Enter or a press outside; Escape restores.
        form.show_as_colour_with_confirmation(id);
    }
    crate::workers_page::mark(&mut form);
    if native_page::is_native(name) {
        native_page::mark(st, name, &mut form);
    }
    form
}

fn colour(id: u32, label: &str, saved: &Option<String>, fallback: mdshared_ui::gfx::Rgb) -> Row {
    Row::text(id, label, termtheme::swatch(saved.as_deref(), fallback))
}

fn terminal(st: &AppState) -> Vec<Row> {
    let a = &st.config.appearance;
    let auto = termtheme::terminal("auto", st.pal(), a, st.high_contrast).0;
    let selected = preset_index(&st.config.terminal_scheme);
    let mut rows: Vec<_> = PRESETS
        .chunks(tiles::ACROSS)
        .enumerate()
        .flat_map(|(i, chunk)| {
            let (id, label) = if i == 0 { (SET_TERM_COLOURS, "Terminal colours") } else { (tiles::MORE_TERMINAL, "") };
            let names: Vec<_> = chunk.iter().map(|s| s.name).collect();
            tiles::line(id, label, &names, if selected / tiles::ACROSS == i { selected % tiles::ACROSS } else { 0 })
        })
        .collect();
    rows.extend([
        Row::number(
            SET_TERM_FONT,
            "Terminal font size",
            i32::from(st.config.terminal_font_size),
            i32::from(TERMINAL_FONT_MIN),
            i32::from(TERMINAL_FONT_MAX),
        )
        .unit("px"),
        terminal_appearance::cursor_row(a),
        Row::toggle(SET_CURSOR_BLINK, "Blink", a.cursor_blink).help("Follows the program and system when enabled."),
    ]);
    // The terminal shows the backdrop through it, and only Windows has one.
    if cfg!(windows) {
        rows.push(terminal_appearance::opacity_row(a, st.high_contrast, st.window_focused));
    }
    rows.extend([
        Row::header("Custom colours"),
        colour(SET_TERM_BACKGROUND, "Terminal background", &a.terminal_background, auto.background)
            .help("Select Custom in Terminal colours."),
        colour(SET_TERM_FOREGROUND, "Terminal text", &a.terminal_foreground, auto.foreground)
            .help("Adjusted to at least 7:1 contrast."),
        colour(SET_TERM_ACCENT, "Terminal accent", &a.terminal_accent, st.pal().accent)
            .help("Tints the selection, cursor and active tab mark."),
    ]);
    rows
}

fn general(st: &AppState) -> Vec<Row> {
    let mut rows = vec![
        Row::header("When Switch opens"),
        Row::choice(
            SET_RESTORE_TABS,
            "Reopen terminal tabs on startup",
            &crate::winfile::RestoreTabs::LABELS,
            st.win_file.restore_tabs.index(),
        )
        .help("Claude tabs only. Always still honors resume warnings."),
        Row::header("Alerts and tray"),
        Row::choice(
            SET_ATTENTION,
            "Background session alerts",
            &claude_switch_core::config::Attention::OPTIONS.map(|(_, _, label)| label),
            st.config.notifications.attention.index(),
        )
        .help("Toasts need the tray; otherwise a flash."),
        Row::toggle(
            SET_NATIVE_PREVIEW,
            "Show native chat text in notifications",
            st.config.notifications.native_preview,
        ),
    ];
    rows.extend(notifications(st));
    rows.push(Row::header("Plan usage"));
    rows.extend(usage(st));
    rows.extend([
        Row::header("Claude tabs and native tabs"),
        Row::choice(
            SET_CHAT_READING,
            "Chat reading width",
            &["Narrow", "Medium", "Wide", "Full"],
            crate::view::Reading::ALL
                .iter()
                .position(|r| *r == crate::view::Reading::from_key(&st.win_file.chat_reading))
                .unwrap_or(1),
        )
        .help("The Markdown viewer sets its own width."),
        Row::toggle(chat_page::SET_SUGGESTIONS, "Suggest the next prompt", st.config.chat.prompt_suggestions)
            .help("JSON and native tabs. Tab accepts the suggestion."),
    ]);
    rows
}

fn claude_tab_rows(st: &AppState) -> Vec<Row> {
    let (sleep_minutes, sleep_at) = sleep_choices(st);
    let sleep_labels: Vec<String> = sleep_minutes.iter().map(|m| sleep_label(*m)).collect();
    let sleep_refs: Vec<&str> = sleep_labels.iter().map(String::as_str).collect();
    let mut rows = vec![
        Row::toggle(SET_CLASSIC_VIEW, "Classic terminal view for Claude tabs", st.config.classic_terminal_view)
            .help("Chat cannot send while the CLI draws its full-screen view. Applies to new tabs."),
        Row::toggle(SET_TRIM_IDLE, "Free the memory of idle Claude tabs", st.config.idle_tabs.trim)
            .help("After 5 minutes with nothing running. Claude Code keeps running."),
        Row::choice(SET_SLEEP_IDLE, "Sleep idle Claude tabs", &sleep_refs, sleep_at)
            .help("Ends Claude Code until the tab shows again; not while it works."),
    ];
    // Only Windows has a console window to open them in; elsewhere they always open in a tab.
    if cfg!(windows) {
        let row = Row::toggle(SET_EMBEDDED, "Open CLI sessions in a tab of this window", st.config.embedded_terminal)
            .help("Off: they open in a separate console window.");
        rows.insert(0, row);
    }
    rows
}

fn sessions(st: &AppState) -> Vec<Row> {
    let mut rows = vec![
        Row::toggle(SET_ARCHIVED, "Show sessions archived in the desktop app", st.config.show_archived)
            .help("Claude Desktop's own archive. Switch's Archive is separate."),
        Row::toggle(SET_WORKERS_SHOWN, "Show sessions started by tools", st.config.show_workers)
            .help("Sessions that tools and subagents started through the SDK, not you."),
        Row::toggle(SET_HIDDEN, "Show hidden", st.config.show_hidden)
            .help("Include hidden sessions and folders and enable the Hidden filter."),
        Row::toggle(SET_SUGGEST_TOPICS, "Include topics when suggesting names", st.config.suggest_topics)
            .help("Shares existing topic labels only when you confirm Suggest names. No extra request."),
    ];
    rows.extend(meaning::rows(st));
    rows.push(Row::header("Housekeeping"));
    rows.push(
        Row::text(SET_BUILD_FOLDERS, "Build folders", st.config.build_folders.join("; "))
            .placeholder(BUILD_FOLDERS_EXAMPLE)
            .help("Listed by Housekeeping, with free space."),
    );
    rows.push(Row::action(OPEN_HOUSEKEEPING, "Worktrees, notes, marks and build output left behind", "Housekeeping…"));
    rows
}

fn usage(st: &AppState) -> Vec<Row> {
    vec![
        Row::toggle(SET_USAGE, "Show usage", st.config.show_usage)
            .help("Read each account’s login token to ask Anthropic for subscription usage."),
        Row::toggle(SET_USAGE_WARNINGS, "Warn at 80% and 95% usage", st.config.notifications.usage_warnings),
    ]
}

const NO_AGENT: &str = "None (plain Claude)";

/// The agent choice's names: `None` first, then the accounts' agents, then a saved name that no
/// account has (shown as missing; launches check it again for their own account and folder).
fn agent_names(st: &AppState) -> Vec<Option<String>> {
    let saved = st.config.compact.default_agent.as_deref();
    let mut names: Vec<_> =
        std::iter::once(None).chain(st.compact.settings_agents.iter().map(|(name, _)| Some(name.clone()))).collect();
    if let Some(saved) = saved
        && !names.iter().any(|name| name.as_deref() == Some(saved))
    {
        names.push(Some(saved.to_owned()));
    }
    names
}

/// The models this window last listed, with the saved one first if the list lacks it.
fn model_options(st: &AppState) -> Vec<String> {
    let mut models = st.listed_models().map(<[String]>::to_vec).unwrap_or_default();
    let saved = &st.config.compact.model;
    if !saved.is_empty() && !models.contains(saved) {
        models.insert(0, saved.clone());
    }
    models
}

/// The line under **Where it continues**, for each choice. It is about Claude tabs: a native agent
/// tab's automatic summary is always a compaction in its own session. Short enough for the help
/// slot at the smallest window with Linux's wider UI font (`pages.rs`'s fit test checks all three).
fn continue_help(continue_in: claude_switch_core::compact::ContinueIn) -> &'static str {
    match continue_in {
        claude_switch_core::compact::ContinueIn::FreshSession => "Claude tabs: /clear + note; Chrome tabs stay.",
        claude_switch_core::compact::ContinueIn::SameSession => "Claude tabs: /compact; keeps Chrome tabs, jobs.",
        claude_switch_core::compact::ContinueIn::NewTab => "Claude tabs: a new tab with the handover.",
    }
}

fn focus_texts(st: &AppState) -> Vec<Row> {
    let prefs = &st.config.compact;
    let focus_rows = FocusKind::ALL.into_iter().flat_map(|kind| {
        let (text, reset) = focus_ids(kind);
        let label = match kind {
            FocusKind::Default => "Default focus text",
            FocusKind::Coordination => "Focus for coordination",
            FocusKind::NonCode => "Focus for non-code work",
        };
        let edited = prefs.focus[kind.index()].is_some();
        let help = match (kind, edited) {
            (FocusKind::Default, false) => "Built in. When you give none.",
            (FocusKind::Default, true) => "Yours. When you give none.",
            (FocusKind::Coordination, false) => "Built in. Sessions run by agents.",
            (FocusKind::Coordination, true) => "Yours. Sessions run by agents.",
            (FocusKind::NonCode, false) => "Built in. Sessions with no code edits.",
            (FocusKind::NonCode, true) => "Yours. Sessions with no code edits.",
        };
        [Row::text(text, label, prefs.focus_text(kind)).help(help), Row::action(reset, label, "Reset")]
    });
    focus_rows.collect()
}

fn handovers(st: &AppState) -> Vec<Row> {
    handover_rows(st, claude_points(st))
}

fn handover_rows(st: &AppState, (claude_point, claude_help): (String, String)) -> Vec<Row> {
    let saved = st.config.compact.default_agent.as_deref();
    let names = agent_names(st);
    let labels: Vec<String> = names
        .iter()
        .map(|name| match name {
            None => NO_AGENT.to_owned(),
            Some(name) => st
                .compact
                .settings_agents
                .iter()
                .find(|(found, _)| found == name)
                .map_or_else(|| format!("{name} (missing)"), |(_, label)| label.clone()),
        })
        .collect();
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let value = names.iter().position(|name| name.as_deref() == saved).unwrap_or(0);
    let missing = saved.is_some_and(|saved| !st.compact.settings_agents.iter().any(|(name, _)| name == saved));
    let agent_help = if missing {
        "Missing in every account: launches skip it, with a notice."
    } else {
        "The dialog also offers each project's own agents."
    };
    let model_ids = model_options(st);
    let model_value = model_ids.iter().position(|m| *m == st.config.compact.model).unwrap_or(0);
    let points = auto_points(st);
    let point_labels: Vec<String> = points.iter().map(|p| point_text(*p)).collect();
    let point_labels: Vec<&str> = point_labels.iter().map(String::as_str).collect();
    let point_value = points.iter().position(|p| *p == st.config.compact.auto_point).unwrap_or(0);
    let point_help = match st.config.compact.auto_point {
        HardPoint::Tokens(t) => {
            let small_cap =
                crate::auto_handover::model_window(Some(SHOWN_MODELS[1]), 0, &crate::auto_handover::Limits::default())
                    * u64::from(crate::auto_handover::CLAUDE_PERCENT)
                    / 100;
            if t > small_cap {
                format!(
                    "Never earlier. {} at {}.",
                    crate::auto_handover::model_label(SHOWN_MODELS[1]),
                    crate::auto_handover::tokens_label(small_cap),
                )
            } else {
                "Never earlier.".to_owned()
            }
        }
        HardPoint::Percent(p) => tokens_at(p),
        HardPoint::Claude => "Claude Code's own point.".to_owned(),
    };
    let idle_choices = idle_token_choices(st);
    let idle_labels: Vec<String> =
        idle_choices.iter().map(|&t| format!("{} tokens", crate::auto_handover::tokens_label(t))).collect();
    let idle_labels: Vec<&str> = idle_labels.iter().map(String::as_str).collect();
    let idle_value = idle_choices.iter().position(|&t| t == st.config.compact.idle_tokens).unwrap_or(0);
    let prefs = &st.config.compact;
    // Claude first; the OpenCode models after it (choosing one is a yes to OpenCode).
    let mut writer_labels = vec![claude_switch_core::helpers::CLAUDE_LABEL];
    let writer_names: Vec<_> = model_ids
        .iter()
        .zip(crate::compact_dialog::writer_labels(st, &model_ids))
        .map(|(id, label)| {
            if let Some((endpoint, model)) = crate::compact_dialog::native_writer(id)
                && !crate::native_chat_tab::available_endpoints(&st.config.native_agent.endpoints)
                    .any(|e| e.name == endpoint && e.models.iter().any(|m| m.id == model))
            {
                return format!("{label} (unavailable)");
            }
            label
        })
        .collect();
    writer_labels.extend(writer_names.iter().map(String::as_str));
    let writer_value = if st.config.helpers.handover { model_value + 1 } else { 0 };
    let writer_value = writer_value.min(writer_labels.len() - 1);
    let writer_help = match (st.config.helpers.handover, st.config.helpers.why_claude(&st.config.compact)) {
        (_, Some(_)) => "OpenCode not ready; uses Claude or tab.",
        (true, None) => "Tested when chosen; falls back on error.",
        (false, None) => "Claude Haiku, or the native tab's model.",
    };
    let continue_in = prefs.continue_in();
    let continue_help = continue_help(continue_in);
    vec![
        Row::header("Claude tabs and native tabs"),
        Row::choice(
            SET_AUTO_HANDOVER,
            "Hand over automatically",
            &claude_switch_core::compact::AutoHandover::OPTIONS.map(|(_, _, label)| label),
            st.config.compact.auto.index(),
        )
        .help("Tabs started from now on, same account."),
        Row::choice(SET_AUTO_PERCENT, "Hand over at", &point_labels, point_value).help(point_help),
        Row::choice(SET_HANDOVER_MODEL, "Summary written by", &writer_labels, writer_value).help(writer_help),
        Row::action(EDIT_FOCUS, "What a summary keeps", "Edit texts…"),
        Row::action(FORGET_HANDOVER_CONSENTS, "OpenCode provider consents", "Forget consents"),
        Row::action(TEST_OPENCODE, helper_check(st, false), "Test again"),
        Row::header("Claude tabs only"),
        Row::choice(
            SET_CONTINUE_IN,
            "Where it continues",
            &claude_switch_core::compact::ContinueIn::OPTIONS.map(|(_, _, label)| label),
            continue_in.index(),
        )
        .help(continue_help),
        Row::choice(SET_HANDOVER_AGENT, "New chat starts as", &refs, value).help(if prefs.new_tab {
            agent_help
        } else {
            "New tabs only. This tab keeps its agent."
        }),
        Row::choice(CLAUDE_POINT, "Claude Code's own compaction", &[claude_point.as_str()], 0).help(claude_help),
        Row::choice(
            SET_ROLLOVER_TRIGGER,
            "Automatic handover moment",
            &claude_switch_core::rollover::Mode::OPTIONS.map(|(_, _, label)| label),
            st.config.compact.trigger.index(),
        )
        .help("Agent: at 90%; 1M-context models only."),
        Row::toggle(SET_IDLE_OFFER, "Offer a handover after a long idle", st.config.compact.idle_offer)
            .help("When the prompt cache has expired and the context is large."),
        Row::choice(SET_IDLE_TOKENS, "Idle handover from", &idle_labels, idle_value)
            .help("Minimum context size before offering after an idle period."),
        Row::toggle(
            SET_CLEANUP_HANDED_OVER,
            "Remove a handed-over session once its successor is done",
            st.config.compact.cleanup_handed_over,
        )
        .help("To Recycle Bin when ended or handed over again. Pinned stay."),
    ]
}

pub(super) fn set_handover_agent(st: &mut AppState, name: &str) -> Result<(), claude_switch_core::Refusal> {
    if let crate::source::Source::Real(roots) = &st.source {
        st.config.compact = claude_switch_core::config::update_compact(roots, |prefs| prefs.set_default_agent(name))?;
    } else {
        st.config.compact.set_default_agent(name)?;
    }
    Ok(())
}

fn helper_check(st: &AppState, workers: bool) -> String {
    use crate::helpers_offer::Piece;
    let h = &st.config.helpers;
    let (name, check, piece) = if workers {
        ("claude-workers", h.workers_check.as_ref(), Piece::Workers)
    } else {
        ("OpenCode", h.check.as_ref(), Piece::OpenCode)
    };
    match check {
        _ if st.helper_testing(piece) => format!("{name}: testing…"),
        Some(c) if !workers => {
            let result = if c.ok { "answered" } else { "failed" };
            format!("Last test: {} {result}", c.what)
        }
        Some(c) if c.ok => format!("{name}: answered"),
        Some(_) => format!("{name}: test failed"),
        None => format!("{name}: not tested"),
    }
}

fn workers(st: &AppState) -> Vec<Row> {
    let mut options = vec!["Same account as the session".to_string(), "The next account".to_string()];
    options.extend(st.config.accounts.iter().map(|a| format!("Always {}", a.name)));
    let value = match &st.config.workers {
        WorkersUse::Same => 0,
        WorkersUse::Other => 1,
        WorkersUse::Account(slug) => st.config.accounts.iter().position(|a| &a.slug == slug).map_or(0, |k| k + 2),
    };
    let refs: Vec<&str> = options.iter().map(String::as_str).collect();
    let h = &st.config.helpers;
    let mut rows = vec![
        Row::header("Worker bridge"),
        Row::toggle(SET_USE_WORKERS, "Use claude-workers", h.workers)
            .help("Off: hides the worker settings. Tested when on."),
        Row::action(TEST_WORKERS, helper_check(st, true), "Test again"),
        Row::choice(SET_WORKERS, "Account for Claude workers", &refs, value)
            .help("GPT, OpenCode and API-key workers ignore this."),
        Row::action(SYNC_WORKERS, "Sync bridge account settings", "Sync"),
    ];
    rows.extend(crate::workers_page::rows(st));
    rows
}

fn notifications(st: &AppState) -> Vec<Row> {
    vec![
        Row::toggle(SET_TRAY, "Show tray icon", st.config.notifications.tray_icon),
        Row::toggle(SET_CLOSE_TO_TRAY, "Close to tray", st.config.notifications.close_to_tray)
            .help("Requires the tray icon. Use Quit from its menu to exit."),
    ]
}

/// A credential check can change which endpoints are available while the menu
/// is open. Only interpret the clicked index against the options we displayed.
fn choices_changed(st: &AppState, id: u32, current: &[String]) -> bool {
    let Some(Dialog::Settings(page)) = &st.dialog else { return false };
    !page
        .form
        .rows()
        .iter()
        .any(|row| matches!(row, Row::Choice { id: row_id, options, .. } if *row_id == id && options == current))
}

/// What a settings form's event gave.
fn settings_outcome(st: &mut AppState, o: Outcome) {
    if meaning::outcome(st, &o) {
        return;
    }
    match o {
        Outcome::Action(id @ (EDIT_CHIPS | EDIT_FOCUS | BACK)) => {
            let Some(Dialog::Settings(mut page)) = st.dialog.take_if(|d| matches!(d, Dialog::Settings(_))) else {
                return;
            };
            page.mark_navigation();
            if id == BACK {
                page.form = page_form(st, page_index(page.category()));
            } else {
                page.form = editor_form(st, id);
            }
            st.dialog = Some(Dialog::Settings(page));
        }
        Outcome::Closed => {
            // Before the refreshed lists: a window typed just now belongs to its model's row.
            st.flush_native_window_edits();
            st.dialog = None;
            st.follow_native_settings();
            st.apply_pending_native_model_refreshes();
            if let Some(mut picker) = st.session_after_settings.take() {
                picker.refresh_native_models(st);
                st.dialog = Some(Dialog::NewSession(picker));
            }
        }
        Outcome::Changed { id: SET_BUILD_FOLDERS, value: Value::Text(text) } if !st.config_damaged => {
            // Saved as typed; the page is not rebuilt, so the field keeps its caret.
            st.config.build_folders = build_folders(&text);
            st.save_config();
        }
        Outcome::Action(OPEN_HOUSEKEEPING) => st.ask_housekeeping(),
        Outcome::Changed { id, value: Value::Choice(i) } if crate::workers_page::owns(id) => {
            crate::workers_page::set_estimate(st, id, i)
        }
        Outcome::Action(id) if crate::workers_page::owns(id) => crate::workers_page::apply(st, id),
        Outcome::Action(id) if mcp::is_action(id) => mcp::apply(st, id),
        Outcome::Changed { id, value } if remote::owns(id) => remote::apply(st, id, value),
        Outcome::Changed { id, value } if native_page::owns(id) => native_page::apply(st, id, Some(value)),
        Outcome::Action(id) if native_page::owns(id) => native_page::apply(st, id, None),
        Outcome::Changed { id, value } if chat_page::owns(id) => {
            chat_page::apply(st, id, Some(value));
        }
        Outcome::Changed { id, value } if claude_code::owns(id) => claude_code::apply(st, id, value),
        Outcome::Changed { id, value } if cc_advanced::owns(id) => cc_advanced::apply(st, id, Some(value)),
        Outcome::Action(id) if cc_advanced::owns(id) => cc_advanced::apply(st, id, None),
        Outcome::Action(cc_status::OPEN_USAGE) => {
            settings_event(st, SettingsEvent::Page(page_index(GENERAL)));
        }
        Outcome::Changed { id, value } if cc_status::owns(id) => cc_status::apply(st, id, Some(value)),
        // Read only: its one-choice rows change nothing.
        Outcome::Changed { id, .. } if mcp::owns(id) => {}
        Outcome::Changed { id, value } if cc_updates::owns(id) => cc_updates::apply(st, id, Some(value)),
        Outcome::Action(id) if cc_updates::owns(id) => cc_updates::apply(st, id, None),
        Outcome::Action(id) if chat_page::owns(id) => {
            chat_page::apply(st, id, None);
        }
        Outcome::Changed { id: SET_CHAT_READING, value: Value::Choice(i) } => {
            if let Some(reading) = crate::view::Reading::ALL.get(i) {
                st.win_file.chat_reading = reading.key().to_owned();
                st.save_window();
            }
        }
        Outcome::Action(id) if theme_editor::action(st, id) => {}
        Outcome::Changed { id: SET_RESTORE_TABS, value: Value::Choice(i) } => {
            if let Some(&mode) = crate::winfile::RestoreTabs::ALL.get(i) {
                st.win_file.restore_tabs = mode;
                if mode == crate::winfile::RestoreTabs::Never {
                    st.clear_tab_restore();
                }
                st.save_window();
            }
        }
        Outcome::Action(FORGET_HANDOVER_CONSENTS) => st.forget_handover_consents(),
        Outcome::Changed { id: SET_HANDOVER_AGENT, value: Value::Choice(i) } if !st.config_damaged => {
            let name = agent_names(st).get(i).cloned().flatten().unwrap_or_default();
            if let Err(e) = set_handover_agent(st, &name) {
                st.error("Default agent was not saved", e.to_string());
            }
            refresh_handover_page(st);
        }
        Outcome::Changed { id: SET_AUTO_HANDOVER, value: Value::Choice(i) } if !st.config_damaged => {
            if let Some(&(mode, _, _)) = claude_switch_core::compact::AutoHandover::OPTIONS.get(i) {
                update_handover_prefs(st, |prefs| prefs.auto = mode);
            }
        }
        Outcome::Changed { id: SET_ROLLOVER_TRIGGER, value: Value::Choice(i) } if !st.config_damaged => {
            if let Some(&(mode, _, _)) = claude_switch_core::rollover::Mode::OPTIONS.get(i) {
                update_handover_prefs(st, |prefs| prefs.trigger = mode);
            }
        }
        Outcome::Changed { id: SET_IDLE_OFFER, value: Value::Bool(on) } if !st.config_damaged => {
            update_handover_prefs(st, |prefs| prefs.idle_offer = on);
        }
        Outcome::Changed { id: SET_IDLE_TOKENS, value: Value::Choice(i) } if !st.config_damaged => {
            if let Some(&tokens) = idle_token_choices(st).get(i) {
                update_handover_prefs(st, |prefs| prefs.idle_tokens = tokens);
            }
        }
        Outcome::Changed { id: SET_CLEANUP_HANDED_OVER, value: Value::Bool(on) } if !st.config_damaged => {
            update_handover_prefs(st, |prefs| prefs.cleanup_handed_over = on);
            if on {
                st.handed_over_cleanup.clear_skipped();
                st.start_handed_over_cleanup();
            }
        }
        Outcome::Changed { id: SET_CONTINUE_IN, value: Value::Choice(i) } if !st.config_damaged => {
            if let Some(&(mode, _, _)) = claude_switch_core::compact::ContinueIn::OPTIONS.get(i) {
                let old_global = st.config.compact.continue_in();
                update_handover_prefs(st, |prefs| prefs.set_continue_in(mode));
                let now = std::time::Instant::now();
                let new_global = st.config.compact.continue_in();
                let affected: Vec<u64> = st
                    .tabs
                    .list
                    .iter()
                    .filter(|tab| tab.effective_continue_in(old_global) != tab.effective_continue_in(new_global))
                    .map(|tab| tab.id)
                    .collect();
                for id in affected {
                    st.on_tab_destination_changed(id, now);
                }
            }
        }
        Outcome::Changed { id, value: Value::Text(text) }
            if !st.config_damaged && focus_kind_of(id).is_some_and(|(_, reset)| !reset) =>
        {
            let Some((kind, _)) = focus_kind_of(id) else { return };
            // Saved as typed; the page is not rebuilt, so the field keeps its caret.
            save_handover_prefs(st, |prefs| prefs.set_focus(kind, &text));
        }
        Outcome::Action(id) if !st.config_damaged && focus_kind_of(id).is_some_and(|(_, reset)| reset) => {
            let Some((kind, _)) = focus_kind_of(id) else { return };
            update_handover_prefs(st, |prefs| prefs.set_focus(kind, ""));
        }
        Outcome::Changed { id: SET_AUTO_PERCENT, value: Value::Choice(i) } if !st.config_damaged => {
            if let Some(&point) = auto_points(st).get(i) {
                // Chosen on the new scale: nothing is to be told of the old one
                // (`tell_handover_scale`).
                update_handover_prefs(st, |prefs| {
                    prefs.auto_point = point;
                    prefs.scale_told = true;
                });
            }
        }
        Outcome::Changed { id: SET_HANDOVER_MODEL, value: Value::Choice(0) } if !st.config_damaged => {
            st.set_handover_writer(None);
            refresh_handover_page(st);
        }
        Outcome::Changed { id: SET_HANDOVER_MODEL, value: Value::Choice(i) } if !st.config_damaged => {
            let Some(model) = model_options(st).into_iter().nth(i - 1) else { return };
            let chosen = model.clone();
            let result = match &st.source {
                crate::source::Source::Real(roots) => claude_switch_core::config::update_compact(roots, |prefs| {
                    prefs.model = model;
                    Ok(())
                })
                .map(|prefs| st.config.compact = prefs),
                crate::source::Source::Demo => {
                    st.config.compact.model = model;
                    Ok(())
                }
            };
            match result {
                Err(e) => st.error("Handover model was not saved", e.to_string()),
                Ok(()) => st.set_handover_writer(Some(chosen)),
            }
            refresh_handover_page(st);
        }
        Outcome::Action(SYNC_WORKERS) => st.sync_worker_accounts(),
        Outcome::Changed { id: SET_USE_WORKERS, value: Value::Bool(on) } if !st.config_damaged => {
            st.set_use_workers(on);
            refresh_helper_rows(st);
        }
        Outcome::Action(TEST_WORKERS) => {
            st.test_helper(crate::helpers_offer::Piece::Workers);
            refresh_helper_rows(st);
        }
        Outcome::Action(TEST_OPENCODE) => {
            st.test_helper(crate::helpers_offer::Piece::OpenCode);
            refresh_helper_rows(st);
        }
        Outcome::Changed { id, value } => {
            if st.config_damaged {
                st.dialog = None;
                return;
            }
            match (id, value) {
                (SET_WORKERS, Value::Choice(i)) => {
                    st.config.workers = match i {
                        0 => WorkersUse::Same,
                        1 => WorkersUse::Other,
                        k => st
                            .config
                            .accounts
                            .get(k - 2)
                            .map_or(WorkersUse::Same, |a| WorkersUse::Account(a.slug.clone())),
                    };
                }
                (SET_EMBEDDED, Value::Bool(b)) => st.config.embedded_terminal = b,
                (SET_CLASSIC_VIEW, Value::Bool(b)) => st.config.classic_terminal_view = b,
                (claude_code::SET_KEEP_SHELLS, Value::Bool(b)) => st.config.keep_background_shells = b,
                (SET_TRIM_IDLE, Value::Bool(b)) => st.config.idle_tabs.trim = b,
                (SET_SLEEP_IDLE, Value::Choice(i)) => {
                    if let Some(&minutes) = sleep_choices(st).0.get(i) {
                        st.config.idle_tabs.sleep_minutes = minutes;
                    }
                }
                (SET_SUGGEST_TOPICS, Value::Bool(b)) => st.config.suggest_topics = b,
                (SET_USAGE, Value::Bool(b)) => {
                    if let crate::source::Source::Real(roots) = &st.source
                        && let Err(error) = claude_switch_core::config::set_usage(roots, b)
                    {
                        st.error("Usage setting was not saved", error.to_string());
                        return;
                    }
                    st.apply_committed_usage(b);
                }
                (SET_ATTENTION, Value::Choice(i)) if i < claude_switch_core::config::Attention::OPTIONS.len() => {
                    st.config.notifications.attention = claude_switch_core::config::Attention::OPTIONS[i].0;
                }
                (SET_NATIVE_PREVIEW, Value::Bool(b)) => st.config.notifications.native_preview = b,
                (SET_USAGE_WARNINGS, Value::Bool(b)) => st.config.notifications.usage_warnings = b,
                (SET_TRAY, Value::Bool(b)) => st.config.notifications.tray_icon = b,
                (SET_CLOSE_TO_TRAY, Value::Bool(b)) => st.config.notifications.close_to_tray = b,
                (SET_ARCHIVED, Value::Bool(b)) => {
                    st.config.show_archived = b;
                    st.rebuild_view();
                }
                (SET_WORKERS_SHOWN, Value::Bool(b)) => {
                    st.config.show_workers = b;
                    st.rebuild_view();
                }
                (SET_HIDDEN, Value::Bool(b)) => {
                    st.config.show_hidden = b;
                    if !b && st.filter == crate::list::model::Filter::Hidden {
                        st.filter = Default::default();
                    }
                    st.rebuild_view();
                    if st.selected_session().is_some_and(|s| !st.listed(s)) {
                        st.select_first();
                    }
                }
                (id, Value::Choice(i)) if appearance::choose(st, id, i) => {}
                (SET_THEME, Value::Choice(i)) if i < WINDOW_THEMES.len() => {
                    st.config.window_theme = WINDOW_THEMES[i].0.into();
                }
                (SET_TERM_FONT, Value::Number(n)) => {
                    st.config.terminal_font_size =
                        n.clamp(i32::from(TERMINAL_FONT_MIN), i32::from(TERMINAL_FONT_MAX)) as u8;
                }
                (SET_BACKDROP, Value::Choice(i)) => {
                    st.config.appearance.backdrop = Backdrop::from_index(i).key().into()
                }
                (SET_ACCENT, Value::Choice(i)) if i < ACCENT_SOURCES.len() => {
                    if ACCENT_SOURCES[i].0 == "custom" && st.config.appearance.accent_colour.is_none() {
                        st.config.appearance.accent_colour = Some(termtheme::hex(st.pal().accent));
                    }
                    st.config.appearance.accent_source = ACCENT_SOURCES[i].0.into();
                }
                (SET_REDUCE_MOTION, Value::Bool(b)) => st.config.appearance.reduce_motion = b,
                (SET_SHADOWS, Value::Bool(b)) => st.config.appearance.soft_shadows = b,
                (SET_CURSOR_BLINK, Value::Bool(b)) => st.config.appearance.cursor_blink = b,
                (terminal_appearance::CURSOR, Value::Choice(i)) if i < TerminalCursor::OPTIONS.len() => {
                    st.config.appearance.cursor_shape = TerminalCursor::OPTIONS[i].0;
                }
                (terminal_appearance::OPACITY, Value::Number(n)) => {
                    st.config.appearance.terminal_opacity = terminal_opacity(i64::from(n));
                }
                (SET_CORNERS, Value::Number(n)) => st.config.appearance.corner_radius = n.clamp(0, 16) as u8,
                (id, Value::Text(text)) => {
                    let a = &mut st.config.appearance;
                    let field = match id {
                        SET_ACCENT_COLOUR => &mut a.accent_colour,
                        SET_TERM_BACKGROUND => &mut a.terminal_background,
                        SET_TERM_FOREGROUND => &mut a.terminal_foreground,
                        SET_TERM_ACCENT => &mut a.terminal_accent,
                        _ => return,
                    };
                    let Some(colour) = parse_hex(&text) else { return };
                    *field = Some(termtheme::hex(colour));
                }
                _ => return,
            }
            st.retheme();
            st.save_config();
            if id == SET_WORKERS {
                // Billing and suggestions now share this page. Keep this visit's estimates.
                refresh_helper_rows(st);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{source::Source, term::Term, winfile::WindowFile};

    #[test]
    fn review_native_pages_defer_external_refresh_as_one_group() {
        let scratch = crate::testing::Scratch::created("cs-native-group");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
        let mut other = AppState::new(Source::Real(roots), None, Default::default());
        st.dialog = Some(settings_page(&mut st, Some(NATIVE_AGENT)));
        let old = st.config.native_agent.mcp_imported;
        other.config.native_agent.mcp_imported = !old;
        other.save_config();
        other.drain_config();
        for name in [NATIVE_AGENT, native_page::PERMISSIONS, native_page::TOOLS, native_page::INSTRUCTIONS] {
            settings_event(&mut st, SettingsEvent::Page(page_index(name)));
            st.follow_native_settings();
            st.drain_config();
            assert_eq!(st.config.native_agent.mcp_imported, old, "{name}");
            assert!(st.native_settings_open(), "{name}");
        }
        settings_event(&mut st, SettingsEvent::Page(page_index(GENERAL)));
        st.drain_config();
        assert_eq!(st.config.native_agent.mcp_imported, !old);
    }

    #[test]
    fn review_status_links_to_general() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        cc_status::load(&mut st);
        assert!(
            cc_status::rows(&st)
                .iter()
                .any(|r| matches!(r, Row::Action{id:cc_status::OPEN_USAGE,label,..} if label.contains(GENERAL)))
        );
    }

    #[test]
    fn review_settings_paths_in_readme() {
        let readme = include_str!("../../../../README.md");
        for path in ["Settings › Claude tabs › Updates", "Settings › Native tabs › Models", "Settings → General"]
        {
            assert!(readme.contains(path), "{path}");
        }
    }

    #[test]
    fn review_last_test_names_the_model_even_when_claude_writes() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.config.helpers.handover = false;
        st.record_helper_run("example/model".into(), Ok(()));
        let label = helper_check(&st, false);
        assert!(label.contains("example/model") && !label.contains("writer"));
    }

    #[test]
    fn context_threshold_offers_tokens_first_and_saves_a_choice() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        let options = auto_points(&st);
        assert_eq!(options[0], HardPoint::Tokens(150_000));
        assert_eq!(options.iter().position(|p| *p == st.config.compact.auto_point), Some(2), "250K by default");
        assert_eq!(options.last(), Some(&HardPoint::Claude));
        let forty = options.iter().position(|p| *p == HardPoint::Percent(40)).unwrap();
        settings_outcome(&mut st, Outcome::Changed { id: SET_AUTO_PERCENT, value: Value::Choice(forty) });
        assert_eq!(st.config.compact.auto_point, HardPoint::Percent(40));
        assert_eq!(auto_points(&st), options, "40% is not duplicated when selected");
        st.config.compact.auto_point = HardPoint::Tokens(350_000);
        let with_saved = auto_points(&st);
        assert_eq!(with_saved[4], HardPoint::Tokens(350_000), "a saved count sits in order");
        let fifty = options.iter().position(|p| *p == HardPoint::Percent(50)).unwrap();
        // Set on the new scale: the notice about the old one is not shown (review of 48f632d).
        let scratch = crate::testing::Scratch::new("cs-scale-set");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        std::fs::write(roots.config_file(), r#"{"compact": {"auto": {"mode": "automatic"}}}"#).unwrap();
        st.source = Source::Real(roots.clone());
        st.config.compact = claude_switch_core::config::load(&roots).compact;
        settings_outcome(&mut st, Outcome::Changed { id: SET_AUTO_PERCENT, value: Value::Choice(fifty) });
        assert_eq!((st.config.compact.auto_point, st.config.compact.scale_told), (HardPoint::Percent(50), true));
        assert!(claude_switch_core::config::load(&roots).compact.scale_told, "saved");
        st.info = None;
        st.tell_handover_scale();
        assert!(st.info.is_none(), "nothing to tell");
    }

    #[test]
    fn the_background_shell_row_is_on_the_claude_code_page_and_saves_in_the_config() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        assert!(st.config.keep_background_shells);
        let rows = claude_code::rows(&st);
        assert!(rows.iter().any(|r| r.id() == Some(claude_code::SET_KEEP_SHELLS)));
        assert!(!claude_code::owns(claude_code::SET_KEEP_SHELLS), "it is Switch's own, not a Claude Code setting");
        settings_outcome(&mut st, Outcome::Changed { id: claude_code::SET_KEEP_SHELLS, value: Value::Bool(false) });
        assert!(!st.config.keep_background_shells);
        settings_outcome(&mut st, Outcome::Changed { id: claude_code::SET_KEEP_SHELLS, value: Value::Bool(true) });
        assert!(st.config.keep_background_shells);
    }

    #[test]
    fn build_folders_are_saved_as_typed_and_the_page_opens_from_sessions() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        let typed = Value::Text(" D:\\cargo-build;;E:\\cargo-target \n /data/out ".into());
        settings_outcome(&mut st, Outcome::Changed { id: SET_BUILD_FOLDERS, value: typed });
        assert_eq!(st.config.build_folders, [r"D:\cargo-build", r"E:\cargo-target", "/data/out"]);
        let rows = sessions(&st);
        let form = Form::new("Sessions", rows).single_page();
        let shown = form.value(SET_BUILD_FOLDERS);
        assert!(matches!(shown, Some(Value::Text(t)) if t == r"D:\cargo-build; E:\cargo-target; /data/out"));
        settings_outcome(&mut st, Outcome::Action(OPEN_HOUSEKEEPING));
        assert!(matches!(st.dialog, Some(Dialog::Housekeeping(_))));
    }

    /// Finding: "Set up endpoint…" keeps New session for when Settings closes, not past another
    /// window opened from Settings. A question that leads back to Settings keeps it.
    #[test]
    fn a_new_session_waiting_behind_settings_is_dropped_when_another_window_replaces_settings() {
        use crate::dialogs::newsession::{Kind, NewSession};
        let mut st = AppState::new(Source::Demo, None, Default::default());
        st.config.native_agent.endpoints.clear();
        let now = std::time::Instant::now();
        let set_up = |st: &mut AppState| {
            st.dialog = Some(Dialog::NewSession(Box::new(NewSession::for_kind(st, Kind::Native))));
            crate::dialogs::click(st, now, crate::dialogs::OK, 0.0);
            assert!(matches!(st.dialog, Some(Dialog::Settings(_))));
        };
        set_up(&mut st);
        settings_event(&mut st, SettingsEvent::Form(Outcome::Closed));
        assert!(matches!(st.dialog, Some(Dialog::NewSession(_))), "the same draft is back");

        set_up(&mut st);
        settings_event(&mut st, SettingsEvent::Form(Outcome::Action(OPEN_HOUSEKEEPING)));
        crate::dialogs::click(&mut st, now, crate::dialogs::CANCEL, 0.0);
        assert!(st.dialog.is_none());
        st.dialog = Some(settings_page(&mut st, Some(GENERAL)));
        settings_event(&mut st, SettingsEvent::Form(Outcome::Closed));
        assert!(st.dialog.is_none(), "an old New session window came back");
    }

    #[test]
    fn idle_tab_rows_change_their_settings_and_keep_a_time_set_by_hand() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        assert_eq!(st.config.idle_tabs, Default::default());
        settings_outcome(&mut st, Outcome::Changed { id: SET_TRIM_IDLE, value: Value::Bool(false) });
        settings_outcome(&mut st, Outcome::Changed { id: SET_SLEEP_IDLE, value: Value::Choice(2) });
        assert_eq!((st.config.idle_tabs.trim, st.config.idle_tabs.sleep_minutes), (false, 30));
        st.config.idle_tabs.sleep_minutes = 45;
        let (minutes, at) = sleep_choices(&st);
        assert_eq!(
            (minutes[at], sleep_label(45), sleep_label(120)),
            (45, "After 45 min idle".into(), "After 2 h idle".into())
        );
        assert_eq!(sleep_label(0), "Never");
    }
    fn current(st: &AppState) -> &Settings {
        let Some(Dialog::Settings(settings)) = &st.dialog else { panic!("Settings must be open") };
        settings
    }

    fn navigate(st: &mut AppState, key: KeyName) {
        assert!(super::super::key(st, Instant::now(), &key, Mods::default(), None));
    }

    #[test]
    fn keyboard_enters_an_unselected_palette_row_from_either_end() {
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        for (id, name) in [("user-1", "Evening"), ("user-2", "Midnight")] {
            let mut t = theme_editor::from_base(&termtheme::palettes::DARK_THEMES[0]);
            t.name = name.into();
            st.config.appearance.themes.insert(id.into(), t);
        }
        for (page, second, expected) in [
            ("Appearance", tiles::row_id(true, 1), ["user-1", "user-2", "user-2"]),
            (TERMINAL, tiles::MORE_TERMINAL, ["campbell", "vintage", "custom"]),
        ] {
            st.dialog = Some(settings(&mut st, Some(page)));
            let selected = |st: &AppState| {
                if page == TERMINAL {
                    st.config.terminal_scheme.clone()
                } else {
                    st.config.appearance.dark_theme.clone()
                }
            };
            let before = selected(&st);
            for _ in 0..3 {
                navigate(&mut st, KeyName::Tab);
                if current(&st).form.focus_id() == Some(second) {
                    break;
                }
            }
            assert_eq!(current(&st).form.focus_id(), Some(second));
            navigate(&mut st, KeyName::Enter);
            navigate(&mut st, KeyName::Space);
            assert_eq!(selected(&st), before);
            navigate(&mut st, KeyName::Right);
            assert_eq!(selected(&st), expected[0]);
            navigate(&mut st, KeyName::Right);
            assert_eq!(selected(&st), expected[1]);
            // The first row is now unselected, even though its Form choice still has a value.
            assert!(super::super::key(
                &mut st,
                Instant::now(),
                &KeyName::Tab,
                Mods { shift: true, ..Default::default() },
                None
            ));
            navigate(&mut st, KeyName::Home);
            navigate(&mut st, KeyName::Tab);
            navigate(&mut st, KeyName::Left);
            assert_eq!(selected(&st), expected[2]);
        }
    }

    #[test]
    fn default_accent_keeps_clay_on_builtins_and_uses_the_named_themes_accent() {
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        let mut theme = theme_editor::from_base(&termtheme::palettes::DARK_THEMES[0]);
        let saved = [90, 180, 220];
        theme.accent.0 = saved;
        st.config.appearance.themes.insert("user-1".into(), theme);
        let change = |st: &mut AppState, id, i| settings_outcome(st, Outcome::Changed { id, value: Value::Choice(i) });
        let default = ACCENT_SOURCES.iter().position(|(_, label)| *label == "Default").unwrap();
        change(&mut st, SET_ACCENT, default);
        assert_eq!(st.config.appearance.accent_source, "theme");
        assert_eq!(st.pal().accent, mdshared_ui::gfx::rgb(0xd97757));
        change(&mut st, tiles::row_id(true, 1), 0);
        assert_eq!(st.pal().accent, saved);
    }

    #[test]
    fn the_two_archives_have_distinct_names() {
        let st = AppState::new(Source::Demo, None, WindowFile::default());
        let rows = sessions(&st);
        let desktop = rows.iter().find(|r| r.id() == Some(SET_ARCHIVED)).unwrap();
        assert!(matches!(desktop, Row::Toggle { label, help, .. }
            if label == "Show sessions archived in the desktop app"
                && help == "Claude Desktop's own archive. Switch's Archive is separate."));
        assert_eq!(crate::list::model::Filter::Archived.label(), "Archived here");
    }

    #[test]
    fn chat_width_setting_is_independent_of_markdown_and_round_trips() {
        let mut st = AppState::new(Source::Demo, None, WindowFile::default());
        st.session_view.markdown.reading = crate::view::Reading::Narrow;
        settings_outcome(&mut st, Outcome::Changed { id: SET_CHAT_READING, value: Value::Choice(2) });
        assert_eq!(st.win_file.chat_reading, "wide");
        assert_eq!(st.win_file.markdown_reading, "narrow");
        let restored = crate::winfile::parse(&crate::winfile::to_text(&st.win_file));
        assert_eq!(restored.chat_reading, "wide");
    }

    #[test]
    fn layout_a_opens_general_without_changing_settings() {
        let mut st = AppState::new(Source::Demo, None, WindowFile::default());
        let before = (st.config.clone(), st.win_file.clone());
        let Dialog::Settings(page) = settings_page(&mut st, None) else { unreachable!() };
        assert_eq!(page.category(), "General");
        assert!(st.config == before.0 && st.win_file == before.1);
    }

    #[test]
    fn every_setting_has_exactly_one_page() {
        let mut st = AppState::new(Source::Demo, None, WindowFile::default());
        use claude_switch_core::cc_config::{ENTRIES, Store};
        let entries = |store| {
            ENTRIES
                .iter()
                .enumerate()
                .filter(move |(_, e)| e.store == store)
                .map(|(i, _)| cc_advanced::FIRST + 2 * i as u32)
        };
        let advanced: Vec<u32> = std::iter::once(cc_advanced::SEARCH)
            .chain(entries(Store::Settings))
            .chain([cc_advanced::ACCOUNT])
            .chain(entries(Store::Global))
            .collect();
        // The demo's status: version, sign-in, email, organization, plan, settings, managed,
        // memory, two MCP servers, four counts and two models.
        let status: Vec<u32> = std::iter::once(cc_status::ACCOUNT)
            .chain(cc_status::INFO..cc_status::INFO + 8)
            // The list, a Check, and per server its loading and Remove buttons (`mcp::tests`).
            .chain([mcp::INFO, mcp::ACTION, mcp::INFO + 1])
            .chain(mcp::ACTION + 1..mcp::ACTION + 5)
            .chain([mcp::INFO + 2, mcp::ACTION + 5, mcp::ACTION + 6, mcp::INFO + 3])
            .chain(cc_status::INFO + 8..cc_status::INFO + 14)
            .chain([cc_status::OPEN_USAGE])
            .collect();
        let expected: &[&[u32]] = &[
            &[
                SET_RESTORE_TABS,
                SET_ATTENTION,
                SET_NATIVE_PREVIEW,
                SET_TRAY,
                SET_CLOSE_TO_TRAY,
                SET_USAGE,
                SET_USAGE_WARNINGS,
                SET_CHAT_READING,
                chat_page::SET_SUGGESTIONS,
            ],
            &[
                SET_THEME,
                appearance::SET_DARK_THEME,
                appearance::SET_LIGHT_THEME,
                SET_BACKDROP,
                SET_ACCENT,
                SET_ACCENT_COLOUR,
                SET_REDUCE_MOTION,
                SET_CORNERS,
                SET_SHADOWS,
                theme_editor::EDIT_DARK,
                theme_editor::EDIT_LIGHT,
                theme_editor::IMPORT,
            ],
            &[
                SET_TERM_COLOURS,
                tiles::MORE_TERMINAL,
                SET_TERM_FONT,
                terminal_appearance::CURSOR,
                SET_CURSOR_BLINK,
                terminal_appearance::OPACITY,
                SET_TERM_BACKGROUND,
                SET_TERM_FOREGROUND,
                SET_TERM_ACCENT,
            ],
            &[
                SET_ARCHIVED,
                SET_WORKERS_SHOWN,
                SET_HIDDEN,
                SET_SUGGEST_TOPICS,
                meaning::SET_MEANING,
                meaning::SET_MEANING_MODEL,
                meaning::LIST_MEANING_MODELS,
                meaning::FORGET_MEANING,
                SET_BUILD_FOLDERS,
                OPEN_HOUSEKEEPING,
            ],
            &[
                SET_AUTO_HANDOVER,
                SET_AUTO_PERCENT,
                SET_HANDOVER_MODEL,
                EDIT_FOCUS,
                FORGET_HANDOVER_CONSENTS,
                TEST_OPENCODE,
                SET_CONTINUE_IN,
                SET_HANDOVER_AGENT,
                CLAUDE_POINT,
                SET_ROLLOVER_TRIGGER,
                SET_IDLE_OFFER,
                SET_IDLE_TOKENS,
                SET_CLEANUP_HANDED_OVER,
                SET_DEFAULT_FOCUS,
                RESET_DEFAULT_FOCUS,
                focus_ids(FocusKind::Coordination).0,
                focus_ids(FocusKind::Coordination).1,
                focus_ids(FocusKind::NonCode).0,
                focus_ids(FocusKind::NonCode).1,
            ],
            &[
                SET_EMBEDDED,
                chat_page::SET_ENGINE,
                chat_page::SET_ANSWER_MENUS,
                EDIT_CHIPS,
                chat_page::SET_GOAL_NUDGES,
                chat_page::SET_GOAL_WAIT,
                chat_page::SET_CONTINUE_LIMIT,
                SET_CLASSIC_VIEW,
                SET_TRIM_IDLE,
                SET_SLEEP_IDLE,
                chat_page::CHIP_SLOT,
                chat_page::CHIP_SLOT + 1,
                chat_page::CHIP_SLOT + 2,
                chat_page::CHIP_SLOT + 3,
                chat_page::CHIP_SLOT + 4,
                chat_page::CHIP_SLOT + 5,
                chat_page::CHIP_SLOT + 6,
                chat_page::OWN_COMMAND,
                chat_page::OWN_COMMAND + 1,
                chat_page::OWN_COMMAND + 2,
                chat_page::RESET_CHIPS,
                chat_page::SET_COMPACT_CHIP,
            ],
            &[
                claude_code::SET_MODEL,
                claude_code::SET_EFFORT,
                claude_code::SET_MODE,
                claude_code::SET_THEME,
                claude_code::SET_CHROME,
                claude_code::SET_COMPACT,
                claude_code::SET_VERBOSE,
                claude_code::SET_KEEP_SHELLS,
            ],
            &advanced,
            &status,
            &[
                cc_updates::SET_APP_AT_START,
                cc_updates::CHECK_APP,
                cc_updates::SET_AT_START,
                cc_updates::SET_OWN_COPY,
                cc_updates::FOUND,
                cc_updates::SET_BASE,
                cc_updates::SAVE_BASE,
                cc_updates::RESET_BASE,
                cc_updates::SET_UPDATER_OFF,
                cc_updates::TABS,
            ],
            // Combined inventory for the four Native pages.
            &[
                native_providers::PICK,
                native_page::NEW_NAME,
                native_page::NEW_FORMAT,
                native_page::NEW_URL,
                native_page::ADD,
                native_page::ADD_CHATGPT,
                native_page::SUBAGENT_LIMIT,
                native_page::GOAL_REVIEWER,
                native_page::CARD_REVIEWER,
                native_page::AUTO_TAB,
                native_page::AUTO_WRITABLE_ADD,
                native_page::AUTO_EXTRA_SITE_INPUT,
                native_page::AUTO_EXTRA_SITE_ADD,
                native_instructions::SOURCE,
                native_instructions::CREATE,
                native_instructions::SKILLS,
                native_page::NEW_MCP_NAME,
                native_page::NEW_MCP_COMMAND,
                native_page::ADD_MCP,
                native_page::IMPORT_MCP,
                native_page::NEW_SEARCH_NAME,
                native_page::NEW_SEARCH_KIND,
                native_page::NEW_SEARCH_URL,
                native_page::ADD_SEARCH,
            ],
            &[],
            &[],
            &[],
            &[SET_USE_WORKERS, TEST_WORKERS, SET_WORKERS, SYNC_WORKERS],
            &[remote::ENABLED, remote::PORT, remote::HOSTNAME, remote::TEAM, remote::AUD, remote::EMAILS],
        ];
        {
            let _sb_none = claude_switch_agent::sandbox::testing::SandboxOverride::none();
            let shows_auto_tab = match claude_switch_agent::sandbox::cached_availability() {
                claude_switch_agent::sandbox::Availability::Unchecked => true,
                claude_switch_agent::sandbox::Availability::Unavailable(why) => {
                    claude_switch_agent::sandbox::is_retryable_availability_error(&why)
                }
                claude_switch_agent::sandbox::Availability::Ready => false,
            };
            let shows_auto_writable = native_page::auto_mode_offered();
            assert_eq!(pages().len(), expected.len());
            let before = (st.config.clone(), st.win_file.clone());
            st.dialog = Some(settings_page(&mut st, Some(GENERAL)));
            let mut native_ids = Vec::new();
            for (index, ids) in expected.iter().enumerate() {
                let name = pages()[index].0;
                settings_event(&mut st, SettingsEvent::Page(index));
                assert_eq!(current(&st).category(), name);
                let collect = |st: &AppState| current(st).form.rows().iter().filter_map(Row::id).collect::<Vec<_>>();
                let mut actual = collect(&st);
                if matches!(name, HANDOVERS | CHAT) {
                    settings_outcome(&mut st, Outcome::Action(if name == CHAT { EDIT_CHIPS } else { EDIT_FOCUS }));
                    actual.extend(collect(&st));
                    settings_outcome(&mut st, Outcome::Action(BACK));
                    assert!(actual.starts_with(&collect(&st)));
                }
                assert!(st.config == before.0 && st.win_file == before.1, "{name}");
                if native_page::is_native(name) {
                    let links = [native_page::NEW_PROVIDER, native_page::SERVER, native_page::SEARCH];
                    for link in links {
                        if actual.contains(&link) {
                            settings_outcome(&mut st, Outcome::Action(link));
                            native_ids.extend(collect(&st));
                            settings_outcome(&mut st, Outcome::Action(native_page::BACK));
                            assert_eq!(collect(&st), actual);
                        }
                    }
                    native_ids
                        .extend(actual.into_iter().filter(|id| !links.contains(id) && !native_page::is_note(*id)));
                    assert!(st.config == before.0 && st.win_file == before.1);
                    if name != native_page::INSTRUCTIONS {
                        continue;
                    }
                    actual = std::mem::take(&mut native_ids);
                }
                let ids = if name == native_page::INSTRUCTIONS { expected[page_index(NATIVE_AGENT)] } else { *ids };
                // Mica, Acrylic and the terminal opacity over them are Windows' own, and so is the
                // console window a CLI session can open in instead of a tab. Auto-mode rows follow
                // whether auto mode is offered on this build and whether the sandbox check is pending.
                let ids: Vec<u32> = ids
                    .iter()
                    .copied()
                    .filter(|id| {
                        cfg!(windows) || ![SET_BACKDROP, terminal_appearance::OPACITY, SET_EMBEDDED].contains(id)
                    })
                    .filter(|id| shows_auto_tab || *id != native_page::AUTO_TAB)
                    .filter(|id| {
                        shows_auto_writable && claude_switch_agent::sandbox::SITE_LIST
                            || shows_auto_writable && *id == native_page::AUTO_WRITABLE_ADD
                            || ![
                                native_page::AUTO_WRITABLE_ADD,
                                native_page::AUTO_EXTRA_SITE_INPUT,
                                native_page::AUTO_EXTRA_SITE_ADD,
                            ]
                            .contains(id)
                    })
                    .collect();
                let mut ids = ids;
                if name == crate::workers_page::WORKERS {
                    ids.extend(crate::workers_page::rows(&st).iter().filter_map(Row::id));
                }
                if name == native_page::INSTRUCTIONS {
                    actual.sort_unstable();
                    ids.sort_unstable();
                }
                assert_eq!(actual, ids, "{name}");
            }
        }
        assert_eq!(
            expected.iter().flat_map(|ids| ids.iter()).collect::<std::collections::HashSet<_>>().len(),
            expected.iter().map(|ids| ids.len()).sum::<usize>(),
        );

        // Cover both locked and offered Native agent page states regardless of platform or
        // whether WINDOWS_AUTO_MODE_APPROVED is flipped.
        let native_index = pages().iter().position(|(name, _)| *name == native_page::NATIVE_AGENT).unwrap();
        prepare_page(&mut st, native_index);
        let native_expected = expected[native_index];
        let expected_native = |has_tab: bool, has_add: bool| -> Vec<u32> {
            native_expected
                .iter()
                .copied()
                .filter(|id| has_tab || *id != native_page::AUTO_TAB)
                .filter(|id| {
                    has_add && claude_switch_agent::sandbox::SITE_LIST
                        || has_add && *id == native_page::AUTO_WRITABLE_ADD
                        || ![
                            native_page::AUTO_WRITABLE_ADD,
                            native_page::AUTO_EXTRA_SITE_INPUT,
                            native_page::AUTO_EXTRA_SITE_ADD,
                        ]
                        .contains(id)
                })
                .collect()
        };
        let native_ids = |st: &AppState, offered: bool| -> Vec<u32> {
            native_page::rows_with_auto_offered(st, offered).iter().filter_map(Row::id).collect()
        };

        // Locked build, no saved writable folders: hides AUTO_TAB and AUTO_WRITABLE_ADD.
        {
            let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::unavailable(
                "Auto mode is not available on Windows yet",
            );
            assert_eq!(native_ids(&st, false), expected_native(false, false));
        }
        // Locked build with a saved folder: shows Remove so it can still be cleaned up, not Add.
        {
            let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::unavailable(
                "Auto mode is not available on Windows yet",
            );
            let mut with_saved = AppState::new(Source::Demo, Some(true), WindowFile::default());
            with_saved.config.native_agent.auto_writable.push("C:\\cache\\cargo".into());
            prepare_page(&mut with_saved, native_index);
            let ids = native_ids(&with_saved, false);
            assert!(ids.contains(&native_page::AUTO_WRITABLE_REMOVE));
            assert!(!ids.contains(&native_page::AUTO_WRITABLE_ADD));
        }
        // Offered build, sandbox Ready: shows AUTO_WRITABLE_ADD (no Check button when ready).
        {
            let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::availability(
                claude_switch_agent::sandbox::Availability::Ready,
            );
            assert_eq!(native_ids(&st, true), expected_native(false, true));
        }
        // Offered build, sandbox Unchecked (Windows with approval flag true before first check):
        // shows both AUTO_TAB ("Check") and AUTO_WRITABLE_ADD.
        {
            let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::availability(
                claude_switch_agent::sandbox::Availability::Unchecked,
            );
            assert_eq!(native_ids(&st, true), expected_native(true, true));
        }
        // Offered build where sandbox check failed permanently: still shows AUTO_WRITABLE_ADD.
        {
            let _sb = claude_switch_agent::sandbox::testing::SandboxOverride::unavailable(
                "Windows sandbox policy check failed: outside file was modified",
            );
            assert_eq!(native_ids(&st, true), expected_native(false, true));
        }
    }

    #[test]
    fn advanced_page_searches_saves_and_resets_to_claude_codes_default() {
        use claude_switch_core::cc_config::ENTRIES;
        let mut st = AppState::new(Source::Demo, Some(true), WindowFile::default());
        st.dialog = Some(settings(&mut st, Some(cc_advanced::ADVANCED)));
        let ids = |st: &AppState| current(st).form.rows().iter().filter_map(Row::id).collect::<Vec<_>>();
        let all = ids(&st).len();
        assert_eq!(all, ENTRIES.len() + 2, "search, account and one row per entry");
        let at = |key: &str| cc_advanced::FIRST + 2 * ENTRIES.iter().position(|e| e.key == key).unwrap() as u32;

        // The search filters by label, key or help, case aside.
        settings_outcome(&mut st, Outcome::Changed { id: cc_advanced::SEARCH, value: Value::Text("GITIGNORE".into()) });
        assert_eq!(ids(&st), [cc_advanced::SEARCH, cc_advanced::ACCOUNT, at("respectGitignore")]);
        settings_outcome(&mut st, Outcome::Changed { id: cc_advanced::SEARCH, value: Value::Text("baseref".into()) });
        assert_eq!(ids(&st), [cc_advanced::SEARCH, at("worktree.baseRef")]);
        settings_outcome(&mut st, Outcome::Changed { id: cc_advanced::SEARCH, value: Value::Text("zzz".into()) });
        assert_eq!(ids(&st), [cc_advanced::SEARCH]);
        settings_outcome(&mut st, Outcome::Changed { id: cc_advanced::SEARCH, value: Value::Text(String::new()) });
        assert_eq!(ids(&st).len(), all);

        // A change marks the row as set and offers a Reset back to Claude Code's default.
        let tips = at("spinnerTipsEnabled");
        settings_outcome(&mut st, Outcome::Changed { id: tips, value: Value::Bool(false) });
        let rows = current(&st).form.rows();
        let i = rows.iter().position(|r| r.id() == Some(tips)).unwrap();
        assert!(matches!(&rows[i + 1], Row::Action { id, label, .. } if *id == tips + 1 && label.ends_with(": On")));
        settings_outcome(&mut st, Outcome::Action(tips + 1));
        assert_eq!(ids(&st).len(), all, "reset: the key is gone again");
        assert!(format!("{:?}", current(&st).form.rows().iter().find(|r| r.id() == Some(tips))).contains("· default"));
    }

    #[test]
    fn advanced_page_never_overwrites_a_value_changed_meanwhile_and_is_read_only_while_claude_code_runs() {
        use claude_switch_core::Roots;
        use claude_switch_core::cc_config::ENTRIES;
        let scratch = crate::testing::Scratch::new("cs-settings-advanced-test");
        let folder = scratch.to_path_buf();
        let roots = Roots { home: folder.join("home"), appdata: folder.join("appdata") };
        let mut st = AppState::new(Source::Real(roots.clone()), None, WindowFile::default());
        let claude_json = roots.home.join(".claude.json");
        std::fs::create_dir_all(&roots.home).unwrap();
        std::fs::write(&claude_json, r#"{"numStartups":3}"#).unwrap();
        st.dialog = Some(settings(&mut st, Some(cc_advanced::ADVANCED)));
        cc_advanced::wait(&mut st);
        let at = |key: &str| cc_advanced::FIRST + 2 * ENTRIES.iter().position(|e| e.key == key).unwrap() as u32;

        // Changed by Claude Code after the page read it: refused, the file keeps its value.
        std::fs::write(&claude_json, r#"{"numStartups":3,"showTurnDuration":false}"#).unwrap();
        settings_outcome(&mut st, Outcome::Changed { id: at("showTurnDuration"), value: Value::Bool(true) });
        cc_advanced::wait(&mut st);
        assert!(st.info.take().is_some(), "the refusal is shown");
        let now: serde_json::Value = serde_json::from_slice(&std::fs::read(&claude_json).unwrap()).unwrap();
        assert_eq!(now["showTurnDuration"], false);
        // The page read it again: now the change goes through and keeps the other keys.
        settings_outcome(&mut st, Outcome::Changed { id: at("showTurnDuration"), value: Value::Bool(true) });
        cc_advanced::wait(&mut st);
        assert!(st.info.is_none());
        let now: serde_json::Value = serde_json::from_slice(&std::fs::read(&claude_json).unwrap()).unwrap();
        assert_eq!(now, serde_json::json!({"numStartups": 3, "showTurnDuration": true}));

        // A running Claude Code of the account (this test's process) makes its rows read-only.
        let pid = std::process::id();
        let sessions = roots.home.join(".claude").join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(
            sessions.join(format!("{pid}.json")),
            serde_json::json!({"pid": pid, "sessionId": "0b4f5a64-1c0e-4a43-9a43-1f4c2b1f8f10", "cwd": "C:/x"})
                .to_string(),
        )
        .unwrap();
        settings_outcome(&mut st, Outcome::Action(cc_advanced::RECHECK));
        cc_advanced::wait(&mut st);
        let row = current(&st).form.rows().iter().find(|r| r.id() == Some(at("copyOnSelect"))).cloned();
        let Some(Row::Choice { options, help, .. }) = row else { panic!("a read-only row is a single choice") };
        assert_eq!((options.as_slice(), help.contains("Close")), (&["On".to_owned()][..], true));
        settings_outcome(&mut st, Outcome::Changed { id: at("copyOnSelect"), value: Value::Choice(0) });
        cc_advanced::wait(&mut st);
        let now: serde_json::Value = serde_json::from_slice(&std::fs::read(&claude_json).unwrap()).unwrap();
        assert!(now.get("copyOnSelect").is_none(), "nothing written while it runs");
    }

    #[test]
    fn changing_the_worker_account_refreshes_the_displayed_advice_immediately() {
        let mut st = AppState::new(Source::Demo, None, WindowFile::default());
        st.usage.seed_notification_demo();
        st.config.workers = WorkersUse::Account("work".into());
        st.dialog = Some(settings_page(&mut st, Some(crate::workers_page::WORKERS)));
        let shows = |st: &AppState, text: &str| {
            current(st).form.rows().iter().any(|row| match row {
                Row::Action { label, .. } | Row::Toggle { label, .. } => label.contains(text),
                _ => false,
            })
        };
        assert!(shows(&st, "Week 27% used"));
        assert!(shows(&st, "Routine build: cc-fable"));
        let main = st.config.accounts.iter().position(|a| a.slug == "main").unwrap() + 2;
        let select = |i| Outcome::Changed { id: SET_WORKERS, value: Value::Choice(i) };
        settings_outcome(&mut st, select(main));
        assert!(shows(&st, "Routine build: gpt-6.2-astra"));
        assert!(!shows(&st, "Week 27% used"));
        settings_outcome(&mut st, select(1));
        assert!(shows(&st, "Routine build: cc-fable"));
        assert!(shows(&st, "no current usage reading in Switch"));
    }

    #[test]
    fn status_page_reads_the_account_and_links_to_usage() {
        let mut st = AppState::new(Source::Demo, Some(true), WindowFile::default());
        st.dialog = Some(settings(&mut st, Some(cc_status::STATUS)));
        let text = format!("{:?}", current(&st).form.rows());
        assert!(text.contains("Sign-in method") && text.contains("Days active"), "{text}");
        settings_outcome(&mut st, Outcome::Action(cc_status::OPEN_USAGE));
        assert_eq!(current(&st).category(), GENERAL);
    }

    #[test]
    fn the_claude_code_page_shows_defaults_in_the_demo_and_keeps_an_unknown_saved_value() {
        let mut st = AppState::new(Source::Demo, Some(true), WindowFile::default());
        st.dialog = Some(settings(&mut st, Some(claude_code::CLAUDE_CODE)));
        let rows = current(&st).form.rows();
        let model = rows.iter().find(|r| r.id() == Some(claude_code::SET_MODEL)).unwrap();
        assert!(format!("{model:?}").contains("Claude Code's default"), "{model:?}");
        // A change in the demo saves nothing and keeps the page open.
        claude_code::apply(&mut st, claude_code::SET_EFFORT, Value::Choice(3));
        assert!(matches!(st.dialog, Some(Dialog::Settings(_))));
    }

    #[test]
    fn handover_agent_is_a_choice_of_real_agents_with_a_missing_saved_name_marked() {
        let mut st = AppState::new(Source::Demo, None, WindowFile::default());
        st.config.compact.set_default_agent("deepseek-flash").unwrap();
        st.dialog = Some(settings(&mut st, Some(HANDOVERS)));
        let labels = |st: &AppState| match current(st).form.rows().iter().find(|r| r.id() == Some(SET_HANDOVER_AGENT)) {
            Some(Row::Choice { label, options, value, .. }) => (label.clone(), options.clone(), *value),
            _ => panic!("agent row must be a choice"),
        };
        let (label, options, value) = labels(&st);
        assert_eq!(label, "New chat starts as");
        assert_eq!(options[0], NO_AGENT);
        assert!(options.iter().any(|o| o.starts_with("main-reviewer (")), "{options:?}");
        assert_eq!(options[value], "deepseek-flash (missing)");
        let main = options.iter().position(|o| o.starts_with("main-reviewer")).unwrap();
        settings_outcome(&mut st, Outcome::Changed { id: SET_HANDOVER_AGENT, value: Value::Choice(main) });
        assert_eq!(st.config.compact.default_agent.as_deref(), Some("main-reviewer"));
        let (_, options, value) = labels(&st);
        assert!(!options.iter().any(|o| o.contains("missing")), "the page is rebuilt");
        assert!(options[value].starts_with("main-reviewer"));
        settings_outcome(&mut st, Outcome::Changed { id: SET_HANDOVER_AGENT, value: Value::Choice(0) });
        assert!(st.config.compact.default_agent.is_none());
        assert_eq!(current(&st).category(), HANDOVERS);
    }

    #[test]
    fn where_it_continues_and_the_default_focus_are_saved_and_reset() {
        let mut st = AppState::new(Source::Demo, None, WindowFile::default());
        st.dialog = Some(settings(&mut st, Some(HANDOVERS)));
        let ids: Vec<_> = current(&st).form.rows().iter().filter_map(Row::id).collect();
        assert_eq!(ids[..2], [SET_AUTO_HANDOVER, SET_AUTO_PERCENT]);
        assert_eq!(current(&st).form.value(SET_CONTINUE_IN), Some(Value::Choice(0)), "this tab fresh by default");
        settings_outcome(&mut st, Outcome::Changed { id: SET_CONTINUE_IN, value: Value::Choice(1) });
        assert_eq!(st.config.compact.continue_in(), claude_switch_core::compact::ContinueIn::SameSession);
        assert!(!st.config.compact.new_tab && st.config.compact.compact_in_place);
        settings_outcome(&mut st, Outcome::Changed { id: SET_CONTINUE_IN, value: Value::Choice(2) });
        assert_eq!(st.config.compact.continue_in(), claude_switch_core::compact::ContinueIn::NewTab);
        assert!(st.config.compact.new_tab && !st.config.compact.compact_in_place);
        settings_outcome(&mut st, Outcome::Action(EDIT_FOCUS));
        let Some(Value::Text(text)) = current(&st).form.value(SET_DEFAULT_FOCUS) else { panic!("a text row") };
        assert_eq!(text, FocusKind::Default.built_in());
        settings_outcome(
            &mut st,
            Outcome::Changed { id: SET_DEFAULT_FOCUS, value: Value::Text("Keep the plan.".into()) },
        );
        assert_eq!(st.config.compact.focus_text(FocusKind::Default), "Keep the plan.");
        settings_outcome(&mut st, Outcome::Action(RESET_DEFAULT_FOCUS));
        assert_eq!(st.config.compact.focus_text(FocusKind::Default), FocusKind::Default.built_in());
        let Some(Value::Text(text)) = current(&st).form.value(SET_DEFAULT_FOCUS) else { panic!("a text row") };
        assert_eq!(text, FocusKind::Default.built_in(), "the field shows the reset text");
        let (coordination, reset) = focus_ids(FocusKind::Coordination);
        settings_outcome(&mut st, Outcome::Changed { id: coordination, value: Value::Text("Workers first.".into()) });
        assert_eq!(st.config.compact.focus_text(FocusKind::Coordination), "Workers first.");
        assert_eq!(st.config.compact.focus_text(FocusKind::Default), FocusKind::Default.built_in(), "only that kind");
        settings_outcome(&mut st, Outcome::Action(reset));
        assert_eq!(st.config.compact.focus_text(FocusKind::Coordination), FocusKind::Coordination.built_in());
        let Some(Value::Text(text)) = current(&st).form.value(focus_ids(FocusKind::NonCode).0) else { panic!() };
        assert!(text.starts_with("No code here."));
    }

    fn open_before_sign_out(page: &str) -> AppState {
        let scratch = crate::testing::Scratch::created("choices-before-sign-out");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let keys = claude_switch_core::secret::testing::Keys::new(&roots);
        let mut st = AppState::new(Source::Demo, None, WindowFile::default());
        st.config.native_agent.endpoints = crate::native_chat_tab::signed_out_first();
        let name = keys.endpoint("pending");
        st.config.native_agent.endpoints[0].name = name.clone();
        st.dialog = Some(settings_page(&mut st, Some(page)));
        assert!(crate::chatgpt_login::read(&roots, &name).unwrap().is_none());
        st
    }

    #[test]
    fn signed_out_plan_cannot_redirect_a_reviewer_click() {
        let mut st = open_before_sign_out(NATIVE_AGENT);
        let pick = || Outcome::Changed { id: native_page::GOAL_REVIEWER, value: Value::Choice(1) };
        settings_outcome(&mut st, pick());
        assert!(st.config.native_agent.goal_reviewer.is_none());
        settings_outcome(&mut st, pick());
        assert_eq!(st.config.native_agent.goal_reviewer, Some(("gateway".into(), "local".into())));
    }

    #[test]
    fn signed_out_plan_cannot_redirect_a_permission_reviewer_click() {
        let mut st = open_before_sign_out(native_page::PERMISSIONS);
        let pick = |c| Outcome::Changed { id: native_page::CARD_REVIEWER, value: Value::Choice(c) };
        settings_outcome(&mut st, pick(1));
        assert!(st.config.native_agent.card_reviewer.is_none());
        settings_outcome(&mut st, pick(1));
        let picked = st.config.native_agent.card_reviewer.clone().map(|(name, _, model)| (name, model));
        assert_eq!(picked, Some(("gateway".into(), "local".into())));
        settings_outcome(&mut st, pick(0));
        assert!(st.config.native_agent.card_reviewer.is_none());
    }

    #[test]
    fn signed_out_plan_cannot_redirect_a_meaning_click() {
        use claude_switch_core::meaning::Engine;
        let mut st = open_before_sign_out(SESSIONS);
        let pick = || Outcome::Changed { id: meaning::SET_MEANING_MODEL, value: Value::Choice(1) };
        settings_outcome(&mut st, pick());
        assert_eq!(st.config.meaning.engine, Engine::Claude);
        settings_outcome(&mut st, pick());
        assert_eq!(st.config.meaning.engine, Engine::Native { endpoint: "gateway".into(), model: "local".into() });
    }

    #[test]
    fn signed_out_plan_saved_as_writer_is_marked_without_replacing_it() {
        let mut st = AppState::new(Source::Demo, None, WindowFile::default());
        st.config.native_agent.endpoints = crate::native_chat_tab::signed_out_first();
        let name = st.config.native_agent.endpoints[0].name.clone();
        let saved = format!("native:{name}\tplan-model");
        st.config.compact.model = saved.clone();
        st.config.helpers.handover = true;
        st.dialog = Some(settings_page(&mut st, Some(HANDOVERS)));
        let Some(Row::Choice { options, value, .. }) =
            current(&st).form.rows().iter().find(|r| r.id() == Some(SET_HANDOVER_MODEL))
        else {
            panic!("missing writer")
        };
        assert!(options[*value].contains("plan-model") && options[*value].contains("unavailable"));
        assert_eq!(st.config.compact.model, saved);
    }

    /// A floating alias saved as the writer is still named, selected and not called unavailable.
    #[test]
    fn a_native_writer_is_named_as_in_the_picker_and_a_saved_alias_stays() {
        let mut st = AppState::new(Source::Demo, None, WindowFile::default());
        st.config.native_agent.endpoints = crate::native_chat_tab::listed_endpoints();
        st.config.helpers.handover = true;
        for (model, name) in [("opus", "opus · Claude"), ("gpt-6-luna", "gpt-6-luna · Codex")] {
            st.config.compact.model = format!("native:Gateway\t{model}");
            st.dialog = Some(settings_page(&mut st, Some(HANDOVERS)));
            let row = current(&st).form.rows().iter().find(|r| r.id() == Some(SET_HANDOVER_MODEL)).cloned();
            let Some(Row::Choice { options, value, .. }) = row else { panic!("missing writer") };
            assert_eq!(options[value], format!("{name} · Gateway (native agent)"));
        }
    }

    #[test]
    fn summary_model_row_names_the_saved_model_and_offers_listed_ones() {
        let mut st = AppState::new(Source::Demo, None, WindowFile::default());
        st.config.compact.model = "deepseek/deepseek-flash".into();
        st.dialog = Some(settings(&mut st, Some(HANDOVERS)));
        let row = current(&st).form.rows().iter().find(|r| r.id() == Some(SET_HANDOVER_MODEL)).cloned();
        let Some(Row::Choice { label, options, .. }) = row else { panic!("model row must be a choice") };
        assert_eq!(label, "Summary written by");
        assert_eq!(options, [claude_switch_core::helpers::CLAUDE_LABEL, "deepseek/deepseek-flash"]);
        settings_outcome(&mut st, Outcome::Changed { id: SET_HANDOVER_MODEL, value: Value::Choice(3) });
        assert_eq!(st.config.compact.model, "deepseek/deepseek-flash", "an index outside the list changes nothing");
    }

    #[test]
    fn handover_page_shows_three_continue_choices_updated_point_labels_and_claude_compaction_row() {
        use claude_switch_core::Roots;
        let scratch = crate::testing::Scratch::created("cs-settings-handover-rows");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.home.join(".claude")).unwrap();
        std::fs::write(roots.home.join(".claude.json"), r#"{"autoCompactEnabled":false}"#).unwrap();
        std::fs::write(roots.home.join(".claude").join("settings.json"), r#"{"autoCompactWindow":400000}"#).unwrap();
        let mut st = AppState::new(Source::Real(roots.clone()), None, WindowFile::default());
        st.dialog = Some(settings(&mut st, Some(HANDOVERS)));

        let row_of = |st: &AppState, id: u32| current(st).form.rows().iter().find(|r| r.id() == Some(id)).cloned();
        let Some(Row::Choice { options, help, .. }) = row_of(&st, SET_CONTINUE_IN) else { panic!() };
        assert_eq!(options, ["This tab, fresh session", "This tab, same session", "A new tab"]);
        assert!(help.contains("Claude tabs") && help.contains("/clear") && help.contains("Chrome tabs"), "{help}");
        // About Claude tabs only: a native agent tab always compacts in its own session.
        for (choice, _, _) in claude_switch_core::compact::ContinueIn::OPTIONS {
            assert!(continue_help(choice).starts_with("Claude tabs:"), "{}", continue_help(choice));
        }
        settings_outcome(&mut st, Outcome::Changed { id: SET_CONTINUE_IN, value: Value::Choice(1) });
        let Some(Row::Choice { help, .. }) = row_of(&st, SET_CONTINUE_IN) else { panic!() };
        assert!(help.contains("/compact") && help.contains("Chrome tabs"), "{help}");

        let Some(Row::Choice { options, help, .. }) = row_of(&st, SET_AUTO_PERCENT) else { panic!() };
        assert!(options.iter().any(|o| o == "1M tokens"), "{options:?}");
        assert!(options.iter().any(|o| o == "40% of the tab's model context"), "{options:?}");
        assert_eq!(options.last().map(String::as_str), Some("Just before Claude Code would compact"));
        assert!(help.contains("Never earlier.") && help.contains("Sonnet 4.6 at 190K."), "{help}");

        // Off in `.claude.json` with 400K window in `settings.json`: no account name or email in text.
        let Some(Row::Choice { label, options, help, .. }) = row_of(&st, CLAUDE_POINT) else { panic!() };
        assert_eq!(label, "Claude Code's own compaction");
        assert_eq!(options, ["Off"]);
        assert!(help.starts_with("Off in Claude Code"), "{help}");
        assert!(help.contains("367K") && help.contains("in this account's 400K window"), "{help}");
        assert!(!help.contains(&st.current().name), "no account name in help: {help}");

        // Switched On in `.claude.json` with no custom window: defaults wording.
        std::fs::write(roots.home.join(".claude.json"), r#"{"autoCompactEnabled":true}"#).unwrap();
        std::fs::write(roots.home.join(".claude").join("settings.json"), "{}").unwrap();
        refresh_handover_page(&mut st);
        let Some(Row::Choice { options, help, .. }) = row_of(&st, CLAUDE_POINT) else { panic!() };
        assert_eq!(options, ["On"]);
        assert!(help.starts_with("Compacts at 367K") && help.contains("its defaults"), "{help}");
    }

    #[test]
    fn arrows_and_tab_separate_navigation_from_controls_and_reopen_remembers_page() {
        let mut st = AppState::new(Source::Demo, None, WindowFile::default());
        st.dialog = Some(settings(&mut st, None));
        assert_eq!(current(&st).category(), GENERAL);
        navigate(&mut st, KeyName::Down);
        assert_eq!(current(&st).category(), "Appearance");
        navigate(&mut st, KeyName::Down);
        assert_eq!(current(&st).category(), TERMINAL);
        navigate(&mut st, KeyName::Down);
        assert_eq!(current(&st).category(), "Sessions");
        assert!(current(&st).form.value(SET_TERM_FONT).is_none());
        navigate(&mut st, KeyName::Tab);
        assert_eq!(current(&st).form.focus_id(), Some(SET_ARCHIVED));
        let archived = st.config.show_archived;
        navigate(&mut st, KeyName::Space);
        assert_ne!(st.config.show_archived, archived);
        navigate(&mut st, KeyName::Down);
        assert_eq!(current(&st).form.focus_id(), Some(SET_WORKERS_SHOWN));
        navigate(&mut st, KeyName::Up);
        assert_eq!(current(&st).form.focus_id(), Some(SET_ARCHIVED));
        super::super::key(&mut st, Instant::now(), &KeyName::Tab, Mods { shift: true, ..Mods::default() }, None);
        navigate(&mut st, KeyName::Down);
        assert_eq!(current(&st).category(), HANDOVERS);
        navigate(&mut st, KeyName::Down);
        assert_eq!(current(&st).category(), CHAT);
        navigate(&mut st, KeyName::Escape);
        assert!(st.dialog.is_none());
        st.dialog = Some(settings(&mut st, None));
        assert_eq!(current(&st).category(), CHAT);
        st.dialog = Some(settings(&mut st, Some(crate::workers_page::WORKERS)));
        assert_eq!(current(&st).category(), crate::workers_page::WORKERS);
        navigate(&mut st, KeyName::Escape);
        st.dialog = Some(settings(&mut st, None));
        assert_eq!(current(&st).category(), crate::workers_page::WORKERS);
    }

    #[test]
    fn switching_pages_reads_the_merged_config_without_writing_navigation_or_republishing_preferences() {
        use claude_switch_core::{Roots, config};

        let scratch = crate::testing::Scratch::new("cs-settings-pages-test");

        let folder = scratch.to_path_buf();
        let roots = Roots { home: folder.join("home"), appdata: folder.join("appdata") };
        let mut st = AppState::new(Source::Real(roots.clone()), None, WindowFile::default());
        st.dialog = Some(settings(&mut st, Some("Sessions")));
        navigate(&mut st, KeyName::Down);
        navigate(&mut st, KeyName::Up);
        assert!(!roots.config_file().exists(), "navigation must not save");

        let mut elsewhere = config::load(&roots);
        elsewhere.terminal_font_size = 21;
        config::save(&roots, &elsewhere).unwrap();
        config::set_usage(&roots, false).unwrap();
        config::update_compact(&roots, |compact| {
            compact.model = "fixture/model".into();
            compact.consents.insert("fixture".into());
            Ok(())
        })
        .unwrap();

        // An independent field is merged; the next page is built from the merged values.
        navigate(&mut st, KeyName::Tab);
        navigate(&mut st, KeyName::Space);
        let saved = config::load(&roots);
        assert_ne!(saved.show_archived, elsewhere.show_archived);
        st.dialog = Some(settings(&mut st, Some(TERMINAL)));
        assert_eq!(current(&st).form.value(SET_TERM_FONT), Some(Value::Number(21)));
        navigate(&mut st, KeyName::Home);
        assert_eq!(current(&st).form.value(SET_USAGE), Some(Value::Bool(false)));
        let compact = config::load(&roots).compact;
        assert_eq!(compact.model, "fixture/model");
        assert!(compact.consents.contains("fixture"));

        // A subsequent conflicting write still uses the window baseline and is refused.
        elsewhere = config::load(&roots);
        elsewhere.terminal_font_size = 22;
        config::save(&roots, &elsewhere).unwrap();
        st.dialog = Some(settings(&mut st, Some(TERMINAL)));
        navigate(&mut st, KeyName::Tab);
        navigate(&mut st, KeyName::Down);
        navigate(&mut st, KeyName::Left);
        assert_eq!(config::load(&roots).terminal_font_size, 22);
        assert_eq!(st.config.terminal_font_size, 22);
    }

    #[test]
    fn appearance_changes_apply_to_hidden_tabs_and_the_flag_still_wins() {
        for forced in [None, Some(true)] {
            let mut st = AppState::new(Source::Demo, forced, WindowFile::default());
            settings_outcome(&mut st, Outcome::Changed { id: SET_THEME, value: Value::Choice(1) });
            assert_eq!(st.config.window_theme, "light");
            assert_eq!(st.pal().dark, forced.unwrap_or(false));
            settings_outcome(
                &mut st,
                Outcome::Changed { id: SET_TERM_COLOURS, value: Value::Choice(preset_index("black")) },
            );
            assert_eq!(st.config.terminal_scheme, "black");

            let ids = ["a", "b"].map(|label| {
                let new =
                    crate::tabs::NewTab { label: label.into(), color: st.pal().muted, session: None, account: None };
                st.tabs.open(new, Term::empty(st.grid))
            });
            st.show_sessions();
            let area = Rect::new(0.0, 80.0, 760.0, 400.0);
            st.layout_terminals(area, area, 1.0);
            let before = st.grid;
            settings_outcome(&mut st, Outcome::Changed { id: SET_TERM_FONT, value: Value::Number(24) });
            st.layout_terminals(area, area, 1.0);
            assert!(st.grid.0 < before.0 && st.grid.1 < before.1);
            for id in ids {
                let screen = &st.tabs.get(id).unwrap().term.screen;
                assert_eq!((screen.cols(), screen.rows()), (usize::from(st.grid.0), usize::from(st.grid.1)));
            }
        }
    }

    #[test]
    fn global_continue_in_change_invalidates_stamp_and_resets_hints_for_affected_tabs() {
        use crate::tabs::NewTab;
        use claude_switch_core::compact::ContinueIn;
        use claude_switch_core::rollover::Hint;

        let scratch = crate::testing::Scratch::created("cs-settings-continue-in");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let mut st = AppState::new(Source::Real(roots.clone()), Some(false), WindowFile::default());
        st.config.compact.set_continue_in(ContinueIn::FreshSession);
        let s_follow = "aaaaaaaa-0000-4000-8000-0000000000d1";
        let s_override = "aaaaaaaa-0000-4000-8000-0000000000d2";
        let follow = st.tabs.open(
            NewTab {
                label: "follow".into(),
                color: [0; 3],
                session: Some(s_follow.into()),
                account: Some("main".into()),
            },
            Term::empty((8, 4)),
        );
        let overridden = st.tabs.open(
            NewTab {
                label: "override".into(),
                color: [0; 3],
                session: Some(s_override.into()),
                account: Some("main".into()),
            },
            Term::empty((8, 4)),
        );
        {
            let t = st.tabs.get_mut(follow).unwrap();
            t.resume_id = Some(s_follow.into());
            t.auto.set_stamp_and_told_for_test(s_follow, 200, 2);
        }
        {
            let t = st.tabs.get_mut(overridden).unwrap();
            t.resume_id = Some(s_override.into());
            t.auto.set_continue_in(Some(ContinueIn::NewTab));
            t.auto.set_stamp_and_told_for_test(s_override, 200, 2);
        }
        let dir = crate::rollover_hook::state_dir(&roots).unwrap();
        crate::rollover_hook::leave(&dir, s_follow, Hint::Line, "old line").unwrap();
        crate::rollover_hook::leave(&dir, s_follow, Hint::Ask, "40 in-place").unwrap();
        crate::rollover_hook::leave(&dir, s_override, Hint::Line, "keep line").unwrap();

        let same_idx = ContinueIn::OPTIONS.iter().position(|(m, _, _)| *m == ContinueIn::SameSession).unwrap();
        settings_outcome(&mut st, Outcome::Changed { id: SET_CONTINUE_IN, value: Value::Choice(same_idx) });

        let t_follow = st.tabs.get(follow).unwrap();
        assert!(!t_follow.auto.has_stamp_for_test(), "affected tab stamp invalidated");
        assert_eq!(t_follow.auto.told_stage_for_test(), None, "affected tab told reset");
        assert!(!crate::rollover_hook::waiting(&dir, s_follow, Hint::Line), "old hook line removed");
        assert!(!crate::rollover_hook::waiting(&dir, s_follow, Hint::Ask), "old hook ask removed");

        let t_over = st.tabs.get(overridden).unwrap();
        assert!(t_over.auto.has_stamp_for_test(), "overridden tab stamp preserved");
        assert_eq!(t_over.auto.told_stage_for_test(), Some(2), "overridden tab told preserved");
        assert!(crate::rollover_hook::waiting(&dir, s_override, Hint::Line), "overridden tab hook preserved");
    }
}
