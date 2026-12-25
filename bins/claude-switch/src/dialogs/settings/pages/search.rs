//! Keep the search box and its results separate from the live page and its settings IDs.
use super::*;
use mdshared_ui::settings::Row;
use mdshared_ui::textfield::{FieldArea, FieldColors, FieldHit, FieldInput, TextField};

pub(super) const FIELD: u32 = u32::MAX;

#[derive(Clone)]
pub(super) enum Detail {
    Native(native_page::SearchPanel),
    Editor(u32),
}

#[derive(Clone)]
pub(super) struct Target {
    pub page: usize,
    pub row: u32,
    pub detail: Option<Detail>,
}

pub(super) struct Search {
    pub field: TextField,
    pub input: FieldInput,
    pub focused: bool,
    pub results: Option<Form>,
    pub jump: Option<Target>,
    targets: Vec<Target>,
    query: String,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            field: crate::fieldmouse::undoable(),
            input: FieldInput::new().undo_rows(true),
            focused: false,
            results: None,
            jump: None,
            targets: Vec::new(),
            query: String::new(),
        }
    }
}

impl Layout {
    pub(super) fn search_box(&self) -> Rect {
        Rect::new(self.rail.x + 9., self.rail.y + 10., self.rail.w - 18., 29.)
    }

    pub(super) fn search_area(&self) -> FieldArea {
        let r = self.search_box();
        FieldArea::new(
            r,
            FieldHit { area: Rect::new(r.x + 23., r.y, r.w - 28., r.h), face: Face::Ui, size: 12., scale: self.scale },
        )
    }
}

impl Settings {
    /// Account lookups can change the available actions without changing the query.
    pub(crate) fn refresh_search(&mut self, st: &AppState) {
        if self.search.results.is_some() {
            self.search.query.clear();
            self.search.update(st);
            // A held result may have moved or disappeared.
            self.form_held = false;
        }
    }
}

impl Search {
    pub fn draw_field(&mut self, p: &mut Painter, st: &AppState, layout: &Layout, anim: &mut Animator) {
        let pal = st.pal();
        let r = layout.search_box();
        p.frame(r, 5., pal.bar, if self.focused { pal.accent } else { pal.popup_line });
        p.icon(mdshared_ui::glyph::SEARCH, 13., r.x + 13., r.cy(), pal.muted);
        let colors = FieldColors { text: pal.text, placeholder: pal.muted, selection: pal.selection, caret: pal.text };
        self.field.draw_blinking(
            p,
            anim,
            "settings-search",
            st.blink,
            layout.search_area().text().area,
            Face::Ui,
            12.,
            &colors,
            "Search settings",
            self.focused,
        );
    }

    pub fn update(&mut self, st: &AppState) {
        let query = self.field.text().trim().to_lowercase();
        if query == self.query {
            return;
        }
        self.query = query;
        self.targets.clear();
        if self.query.is_empty() {
            self.results = None;
            return;
        }
        let mut rows = Vec::new();
        let mut descriptions = Vec::new();
        let mut heading = None;
        // Only names and descriptions are searchable. Never read a text field's value.
        for (page, &(name, build)) in pages().iter().enumerate() {
            let title = rail_label(name).0;
            let scope = group(name).unwrap_or(title);
            let mut entries: Vec<_> = if native_page::is_native(name) {
                native_page::index_rows(st, name)
                    .into_iter()
                    .map(|(row, panel)| (row, panel.map(Detail::Native)))
                    .collect()
            } else {
                let rows = if name == super::super::CLAUDE_CODE {
                    super::super::claude_code::index_rows(st)
                } else if name == super::super::HANDOVERS {
                    // The live compaction point reads both account files. Only the label is indexed.
                    super::super::handover_rows(st, Default::default())
                } else if name == super::super::cc_advanced::ADVANCED {
                    super::super::cc_advanced::index_rows()
                } else {
                    build(st)
                };
                rows.into_iter().map(|row| (row, None)).collect()
            };
            let editor = match name {
                super::super::HANDOVERS => Some((super::super::EDIT_FOCUS, super::super::focus_texts(st))),
                super::super::CHAT => Some((super::super::EDIT_CHIPS, super::super::chat_page::chips(st))),
                _ => None,
            };
            if let Some((action, rows)) = editor {
                entries.extend(rows.into_iter().map(|row| (row, Some(Detail::Editor(action)))));
            }
            for (row, detail) in entries {
                let Some(id) = row.id().filter(|&id| !is_note(id)) else { continue };
                let (label, help) = match row {
                    Row::Toggle { label, help, .. }
                    | Row::Choice { label, help, .. }
                    | Row::Text { label, help, .. }
                    | Row::Number { label, help, .. } => (label, help),
                    Row::Action { label, button, .. } => (format!("{label} · {button}"), String::new()),
                    Row::Header(_) => continue,
                };
                if label.is_empty() {
                    continue;
                }
                let aliases = match id {
                    super::super::EDIT_FOCUS => "summary text focus coordination non-code",
                    super::super::EDIT_CHIPS => "compact own commands reorder chips",
                    native_page::IMPORT_MCP => "OpenCode import",
                    _ => "",
                };
                let text = format!("{scope} {title} {label} {help} {aliases}").to_lowercase();
                if !self.query.split_whitespace().all(|word| text.contains(word)) {
                    continue;
                }
                if heading != Some(scope) {
                    heading = Some(scope);
                    rows.push(Row::header(scope));
                }
                self.targets.push(Target { page, row: id, detail });
                let key = self.targets.len() as u32;
                rows.push(Row::action(key, label, "Go to"));
                descriptions.push((key, if scope == title { title.to_owned() } else { format!("{scope} › {title}") }));
            }
        }
        let count = self.targets.len();
        let summary = match count {
            0 => "No settings match.".into(),
            1 => "1 setting matches.".into(),
            n => format!("{n} settings match."),
        };
        rows.insert(0, Row::header(summary));
        let mut form = Form::new("Search", rows).single_page();
        for (id, path) in descriptions {
            form.describe_action(id, path);
        }
        if count > 0 {
            form.focus_row(1);
        }
        self.results = Some(form);
    }

    pub fn event(&mut self, outcome: Outcome) -> SettingsEvent {
        if let Outcome::Action(id) = outcome {
            if let Some(target) = self.targets.get(id as usize - 1) {
                self.jump = Some(target.clone());
                return SettingsEvent::Page(target.page);
            }
            return SettingsEvent::Form(Outcome::Redraw);
        }
        SettingsEvent::Form(outcome)
    }

    pub fn key(&mut self, key: &KeyName, mods: Mods, text: Option<&str>) -> SettingsEvent {
        if *key == KeyName::Escape {
            *self = Self::default();
        } else if let Some(form) = self.results.as_mut()
            && matches!(key, KeyName::Enter | KeyName::Down | KeyName::Up | KeyName::Tab)
        {
            if *key == KeyName::Enter {
                if let Some(id) = form.focus_id() {
                    return self.event(Outcome::Action(id));
                }
                if form.focus_on_close() && !self.focused {
                    return SettingsEvent::Form(Outcome::Closed);
                }
                return SettingsEvent::Form(Outcome::Redraw);
            }
            if self.focused && matches!(key, KeyName::Tab | KeyName::Down) {
                self.focused = false;
                form.focus_row(1);
            } else {
                self.focused = false;
                let backward = *key == KeyName::Up || mods.shift;
                if (backward && form.focus_id() == Some(1)) || (!backward && form.focus_on_close()) {
                    self.focused = true;
                } else {
                    let o = form.key(&KeyName::Tab, Mods { shift: backward, ..Mods::default() }, None);
                    return self.event(o);
                }
            }
        } else if self.focused {
            self.field.handle_key(key, mods, text, true);
        } else if let Some(form) = &mut self.results {
            let outcome = form.key(key, mods, text);
            return self.event(outcome);
        }
        SettingsEvent::Form(Outcome::Redraw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;
    use mdshared_text::Bitmap;
    use std::time::Duration;

    fn frame(st: &AppState, page: &mut Settings, gfx: &mut Gfx, width: u32, height: u32) -> Bitmap {
        let mut bmp = Bitmap::new(width, height);
        let mut anim = Animator::new();
        anim.begin_frame(Instant::now());
        page.draw(
            &mut Painter::new(&mut bmp, gfx, 1.),
            st,
            Rect::new(0., 0., width as f32, height as f32),
            1.,
            &mut anim,
        );
        anim.end_frame();
        bmp
    }

    #[test]
    fn search_does_not_read_claude_settings_as_the_query_changes() {
        use super::super::super::claude_code;
        let st = AppState::new(Source::Demo, Some(true), Default::default());
        let mut search = Search::default();
        let before = claude_code::reads();
        for query in ["claude", "claude model"] {
            search.field.set_text(query);
            search.update(&st);
            assert!(!search.targets.is_empty());
        }
        assert_eq!(claude_code::reads(), before);
    }

    #[test]
    fn double_click_on_an_expanding_group_does_not_open_the_row_underneath() {
        use crate::dialogs::settings::{CHAT, page_index};
        let st = AppState::new(Source::Demo, Some(true), Default::default());
        let mut gfx = Gfx::new();
        let mut page = Settings::new(&st, page_index(CHAT));
        frame(&st, &mut page, &mut gfx, 760, 480);
        let r = page.category_rect(page_index(native_page::NATIVE_AGENT));
        page.press(r.cx(), r.cy(), Mods::default(), 1);
        let SettingsEvent::Page(index) = page.release(r.cx(), r.cy()) else { panic!("group navigation") };
        page.show_page(&st, index);
        frame(&st, &mut page, &mut gfx, 760, 480);
        assert!(!r.contains(page.category_rect(index).cx(), page.category_rect(index).cy()));
        page.press(r.cx(), r.cy(), Mods::default(), 2);
        assert!(!matches!(page.release(r.cx(), r.cy()), SettingsEvent::Page(_)));
    }

    #[test]
    fn double_click_on_go_to_does_not_press_the_destination_form() {
        use crate::dialogs::settings::{GENERAL, page_index};
        let st = AppState::new(Source::Demo, Some(true), Default::default());
        let mut gfx = Gfx::new();
        let mut page = Settings::new(&st, page_index(GENERAL));
        page.search.field.set_text("build folders");
        frame(&st, &mut page, &mut gfx, 760, 480);
        let results = page.search.results.as_ref().unwrap();
        let row = results.rows().iter().position(|r| r.id() == Some(1)).unwrap();
        let r = results.control_rect(row);
        page.pointer_press(r.cx(), r.cy(), Mods::default(), 1, Instant::now(), &mut gfx, 1.);
        let SettingsEvent::Page(dest) = page.release(r.cx(), r.cy()) else { panic!("Go to") };
        page.show_page(&st, dest);
        frame(&st, &mut page, &mut gfx, 760, 480);
        page.pointer_press(r.cx(), r.cy(), Mods::default(), 2, Instant::now(), &mut gfx, 1.);
        assert!(!page.form_held, "the second press reached the new page");
        assert!(matches!(page.release(r.cx(), r.cy()), SettingsEvent::Form(Outcome::None)));
        page.pointer_press(r.cx(), r.cy(), Mods::default(), 1, Instant::now(), &mut gfx, 1.);
        assert!(page.form_held, "another click starts a new sequence");
    }

    #[test]
    fn double_click_on_open_does_not_press_a_provider_control() {
        use crate::dialogs::{
            Dialog,
            settings::{settings_event, settings_page},
        };
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        st.config.native_agent.endpoints = vec![claude_switch_core::config::Endpoint {
            name: "Studio".into(),
            base_url: "https://example.invalid/v1".into(),
            ..Default::default()
        }];
        let Dialog::Settings(mut page) = settings_page(&mut st, Some(native_page::NATIVE_AGENT)) else {
            unreachable!()
        };
        let mut gfx = Gfx::new();
        frame(&st, &mut page, &mut gfx, 760, 480);
        let (row, id) = page
            .form
            .rows()
            .iter()
            .enumerate()
            .find_map(|(row, item)| match item {
                Row::Action { id, label, .. } if label == "Studio" => Some((row, *id)),
                _ => None,
            })
            .expect("provider row");
        let r = page.form.control_rect(row);
        st.dialog = Some(Dialog::Settings(page));
        settings_event(&mut st, SettingsEvent::Form(Outcome::Action(id)));
        let Some(Dialog::Settings(mut page)) = st.dialog.take() else { unreachable!() };
        frame(&st, &mut page, &mut gfx, 760, 480);
        assert!(page.form.footer_action_rect().w > 0.);
        page.pointer_press(r.cx(), r.cy(), Mods::default(), 2, Instant::now(), &mut gfx, 1.);
        assert!(!page.form_held, "the second press reached provider details");
        assert!(matches!(page.release(r.cx(), r.cy()), SettingsEvent::Form(Outcome::None)));
    }

    #[test]
    fn same_query_refresh_drops_the_vanished_provider() {
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        st.config.native_agent.endpoints = vec![claude_switch_core::config::Endpoint {
            name: "Studio".into(),
            base_url: "https://example.invalid/v1".into(),
            ..Default::default()
        }];
        native_page::sync_endpoint_rows(&mut st);
        let mut page = Settings::new(&st, 0);
        page.search.field.set_text("Studio cold cache");
        page.search.update(&st);
        assert!(!page.search.targets.is_empty());
        st.config.native_agent.endpoints.clear();
        page.refresh_search(&st);
        assert!(page.search.targets.is_empty());
        assert_eq!(page.search.field.text(), "Studio cold cache");
    }

    fn search_destination(query: &str) -> Row {
        use crate::dialogs::settings::{GENERAL, page_index, prepare_page};
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        st.config.native_agent.endpoints = vec![claude_switch_core::config::Endpoint {
            name: "Studio".into(),
            base_url: "https://example.invalid/v1".into(),
            ..Default::default()
        }];
        native_page::sync_endpoint_rows(&mut st);
        let mut page = Settings::new(&st, page_index(GENERAL));
        page.search.field.set_text(query);
        page.search.update(&st);
        let SettingsEvent::Page(index) = page.search.event(Outcome::Action(1)) else { panic!("no result for {query}") };
        prepare_page(&mut st, index);
        page.reveal_search_result(&mut st, index);
        page.show_page(&st, index);
        frame(&st, &mut page, &mut Gfx::new(), 760, 480);
        let focused = page.form.focus_id().expect("result did not focus a control");
        page.form.rows().iter().find(|r| r.id() == Some(focused)).unwrap().clone()
    }

    #[test]
    fn search_opens_the_focus_editor_at_the_default_text() {
        assert_eq!(search_destination("Default focus text").id(), Some(super::super::super::SET_DEFAULT_FOCUS));
    }
    #[test]
    fn search_opens_the_chip_editor_at_restore_defaults() {
        assert_eq!(search_destination("Restore defaults").id(), Some(super::super::super::chat_page::RESET_CHIPS));
    }
    #[test]
    fn search_opens_the_chip_editor_at_the_compact_choice() {
        assert_eq!(
            search_destination("Compact chip runs").id(),
            Some(super::super::super::chat_page::SET_COMPACT_CHIP)
        );
    }
    #[test]
    fn search_opens_the_provider_at_its_cold_wait() {
        assert!(matches!(search_destination("cold cache"),Row::Choice{label,..} if label.contains("cold cache")));
    }
    #[test]
    fn search_opens_tools_at_import() {
        assert_eq!(search_destination("OpenCode import").id(), Some(native_page::IMPORT_MCP));
    }

    #[test]
    fn settings_search_edits_drag_menu_escape_and_enter_go_to_the_setting() {
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        st.config.build_folders = vec!["not-a-search-term".into()];
        let mut page = Settings::new(&st, super::super::super::page_index(super::super::super::GENERAL));
        let mut gfx = Gfx::new();
        let mods = Mods::default();
        let now = Instant::now();
        frame(&st, &mut page, &mut gfx, 760, 480);
        let r = page.layout.search_box();
        let (x, y) = (r.x + 28., r.cy());
        assert_eq!(page.text_row_at(x, y), Some(FIELD));
        page.pointer_press(x, y, mods, 1, now, &mut gfx, 1.);
        page.text_release(x, y, now, &mut gfx);
        assert_eq!(page.focused_text_id(), Some(FIELD));
        page.key(&st.config, &KeyName::Char('b'), mods, Some("build folders"));
        frame(&st, &mut page, &mut gfx, 760, 480);
        assert!(!page.peeking());
        let time = now + Duration::from_secs(1);
        page.pointer_press(x, y, mods, 1, time, &mut gfx, 1.);
        page.text_motion(r.right() + 10., y, time, &mut gfx);
        assert!(page.search.field.has_selection());
        page.cancel_text();
        assert!(!page.search.input.is_dragging());
        assert!(page.text_menu(x, y).unwrap().iter().any(|i| i.id == MenuAction::Copy && i.enabled));
        page.key(&st.config, &KeyName::Escape, mods, None);
        assert!(page.search.results.is_none() && page.rail_focus);
        page.key(&st.config, &KeyName::Char('f'), Mods { ctrl: true, ..mods }, None);
        page.key(&st.config, &KeyName::Char('n'), mods, Some("not-a-search-term"));
        frame(&st, &mut page, &mut gfx, 760, 480);
        assert!(page.search.targets.is_empty(), "values must stay private");
        page.key(&st.config, &KeyName::Char('f'), Mods { ctrl: true, ..mods }, None);
        page.key(&st.config, &KeyName::Char('b'), mods, Some("build folders"));
        frame(&st, &mut page, &mut gfx, 760, 480);
        page.key(&st.config, &KeyName::Down, mods, None);
        let SettingsEvent::Page(dest) = page.key(&st.config, &KeyName::Enter, mods, None) else {
            panic!("missing result")
        };
        page.show_page(&st, dest);
        frame(&st, &mut page, &mut gfx, 760, 480);
        assert_eq!(page.category(), super::super::super::SESSIONS);
        assert_eq!(page.form.focus_id(), Some(super::super::super::SET_BUILD_FOLDERS));
        assert!(page.search.results.is_none());
    }

    #[test]
    fn global_search_reveals_an_advanced_setting_hidden_by_its_page_filter() {
        use crate::dialogs::settings::{GENERAL, cc_advanced, page_index};
        let mut st = AppState::new(Source::Demo, Some(true), Default::default());
        st.cc_page.search = "unrelated local filter".into();
        let mut page = Settings::new(&st, page_index(GENERAL));
        page.search.field.set_text(claude_switch_core::cc_config::ENTRIES[0].key);
        page.search.update(&st);
        let advanced = page_index(cc_advanced::ADVANCED);
        let at = page
            .search
            .targets
            .iter()
            .position(|target| target.page == advanced && target.row == cc_advanced::FIRST)
            .expect("advanced entry missing");
        assert_eq!(st.cc_page.search, "unrelated local filter");
        let SettingsEvent::Page(dest) = page.search.event(Outcome::Action(at as u32 + 1)) else {
            panic!("missing jump")
        };
        page.reveal_search_result(&mut st, dest);
        page.show_page(&st, dest);
        frame(&st, &mut page, &mut Gfx::new(), 760, 480);
        assert_eq!(page.form.focus_id(), Some(cc_advanced::FIRST));
        assert!(st.cc_page.search.is_empty());
    }

    #[test]
    fn workflow_search_finds_all_three_claude_settings() {
        use crate::dialogs::settings::{GENERAL, cc_advanced, page_index};
        let st = AppState::new(Source::Demo, Some(true), Default::default());
        let mut page = Settings::new(&st, page_index(GENERAL));
        page.search.field.set_text("workflow");
        page.search.update(&st);
        for key in ["enableWorkflows", "workflowKeywordTriggerEnabled", "workflowSizeGuideline"] {
            let index = claude_switch_core::cc_config::ENTRIES.iter().position(|e| e.key == key).unwrap();
            let row = cc_advanced::FIRST + 2 * index as u32;
            assert!(
                page.search.targets.iter().any(|t| t.page == page_index(cc_advanced::ADVANCED) && t.row == row),
                "{key}"
            );
        }
    }

    #[test]
    fn active_group_is_expanded_and_a_click_on_another_group_opens_it() {
        let st = AppState::new(Source::Demo, Some(false), Default::default());
        let mut gfx = Gfx::new();
        let mut page = Settings::new(&st, pages().iter().position(|(n, _)| *n == super::super::super::CHAT).unwrap());
        frame(&st, &mut page, &mut gfx, 760, 480);
        let slot = page.layout.entries.iter().position(|e| e.parent == Some("Native tabs")).unwrap();
        let r = page.layout.rect(slot);
        page.press(r.cx(), r.cy(), Mods::default(), 1);
        let SettingsEvent::Page(dest) = page.release(r.cx(), r.cy()) else { panic!("group click") };
        page.show_page(&st, dest);
        frame(&st, &mut page, &mut gfx, 760, 480);
        assert_eq!(page.category(), super::super::super::NATIVE_AGENT);
        for e in &page.layout.entries {
            if e.parent.is_none() {
                assert_ne!(group(pages()[e.page].0), Some("Claude tabs"));
            }
        }
    }

    #[test]
    fn every_settings_page_and_search_in_both_themes() {
        use crate::dialogs::{
            Dialog,
            settings::{
                CHAT, EDIT_CHIPS, EDIT_FOCUS, GENERAL, HANDOVERS, NATIVE_AGENT, native_page, page_index, prepare_page,
                settings_event,
            },
        };
        use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};
        let Some(dir) = std::env::var_os("CS_SETTINGS_SHOTS").map(std::path::PathBuf::from) else { return };
        let mut gfx = Gfx::new();
        for (theme, dark) in [("dark", true), ("light", false)] {
            let mut st = AppState::new(Source::Demo, Some(dark), Default::default());
            st.config.native_agent.endpoints = [
                "Office gateway",
                "Personal gateway",
                "Local models",
                "Test gateway",
                "Work",
                "Home",
                "Development",
                "QA",
                "Staging",
                "Review",
                "Research",
            ]
            .into_iter()
            .map(|name| Endpoint {
                name: name.into(),
                base_url: "https://gateway.example.org/v1".into(),
                format: NativeFormat::Anthropic,
                models: ["sonnet", "opus", "haiku", "sonnet[1m]"]
                    .into_iter()
                    .map(|id| NativeModel {
                        id: id.into(),
                        window: claude_switch_core::config::ModelWindow {
                            reported: Some(200_000),
                            ..Default::default()
                        },
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            })
            .collect();
            st.config.native_agent.mcp.push(claude_switch_core::config::NativeMcpServer {
                name: "Project notes".into(),
                command: "/usr/bin/node".into(),
                args: vec!["/opt/project/notes.js".into(), "--port".into(), "8081".into()],
                ..Default::default()
            });
            st.config.native_agent.search.push(claude_switch_core::config::SearchProvider {
                name: "Local search".into(),
                kind: claude_switch_core::config::SearchKind::SearXng,
                base_url: "http://localhost:8888".into(),
                key_env: None,
            });
            for label in pages().iter().map(|p| p.0).chain([
                "Search",
                "Chips",
                "Focus texts",
                "Provider detail",
                "Add provider",
                "Server command",
            ]) {
                native_page::reset_panel(&mut st);
                let page_name = match label {
                    "Search" => GENERAL,
                    "Server command" => native_page::TOOLS,
                    "Chips" => CHAT,
                    "Focus texts" => HANDOVERS,
                    "Provider detail" | "Add provider" => NATIVE_AGENT,
                    _ => label,
                };
                let index = page_index(page_name);
                prepare_page(&mut st, index);
                match label {
                    "Provider detail" => native_page::show_provider(&mut st, 0),
                    "Add provider" => native_page::show_add(&mut st),
                    "Server command" => native_page::show_command(&mut st, "Project notes"),
                    _ => {}
                }
                let slug = label.replace(" › ", "-").replace(' ', "-").to_lowercase();
                for (w, h) in [(760, 480), (1280, 800)] {
                    let mut page = Settings::new(&st, index);
                    if matches!(label, "Chips" | "Focus texts") {
                        st.dialog = Some(Dialog::Settings(Box::new(page)));
                        let action = if label == "Chips" { EDIT_CHIPS } else { EDIT_FOCUS };
                        settings_event(&mut st, SettingsEvent::Form(Outcome::Action(action)));
                        let Some(Dialog::Settings(editor)) = st.dialog.take() else { panic!("editor did not open") };
                        page = *editor;
                    }
                    if label == "Search" {
                        page.search.focused = true;
                        page.search.field.set_text("idle");
                    }
                    let bmp = frame(&st, &mut page, &mut gfx, w, h);
                    let path = dir.join(format!("layout-a-{slug}-{theme}-{w}.png"));
                    bmp.write_png(&path).unwrap();
                }
            }
        }
    }
}
