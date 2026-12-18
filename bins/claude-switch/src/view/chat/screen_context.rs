//! A transient, literal excerpt of the assistant prose before a waiting terminal card. It is
//! not a transcript item: it cannot become a prompt, a link, a branch point or input to the CLI.
use claude_switch_core::transcript::{ItemId, ItemKind};
use mdshared_term::Screen;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::theme::{DARK, Palette};

use super::{Chat, Gate, question::screens, submission::screen::prompt_mark, terminal_card};
use crate::view::{model::Model, text::TextLayout};

const LOOK_ROWS: usize = 48;
const MAX_ROWS: usize = 10;
const MAX_CHARS: usize = 1600;
const TRANSCRIPT_BYTES: usize = 16_384;
const LABEL: &str = "From terminal · Not yet in transcript";
const PAD: f32 = 12.0;
const HEAD: f32 = 20.0;
const SIZE: f32 = 13.0;

#[derive(Default)]
pub(super) struct Context {
    seen: Option<Seen>,
    covered: Option<Covered>,
    rect: Rect,
    height: f32,
}

struct Seen {
    excerpt: String,
    key: String,
    generation: u64,
    prompt: Option<u64>,
    revision: u64,
    covered: bool,
    boundary: usize,
}

/// Evidence from the transcript, not from a particular reading of the terminal. A redraw can
/// briefly lose the card, and a resize can expose more or fewer rows of the same block.
struct Covered {
    generation: u64,
    prompt: Option<u64>,
    assistant: ItemId,
    key: String,
}

impl Context {
    pub(super) fn boundary(&self) -> Option<usize> {
        self.seen.as_ref().map(|seen| seen.boundary)
    }

    pub(super) fn text(&self) -> Option<&str> {
        self.seen.as_ref().filter(|seen| !seen.covered).map(|seen| seen.excerpt.as_str())
    }
}

/// A latest assistant block visible above the card's rule. Echoed prompts have their own
/// column-zero mark and can only end the search. Don't copy the user echo, tool output, the
/// working line, the question itself, or a tail whose starting bullet has scrolled away.
fn excerpt(screen: &Screen, boundary: usize) -> Option<String> {
    let mut start = None;
    for row in (boundary.saturating_sub(LOOK_ROWS)..boundary).rev() {
        let ch = screen.cell(row, 0).ch;
        if prompt_mark(ch) {
            break;
        }
        if terminal_card::BULLETS.contains(&ch) && screen.cell(row, 1).ch == ' ' {
            let raw = screen.row_text(row);
            let text = raw.trim_start_matches(ch).trim();
            if status(text) {
                break;
            }
            let result = (row + 1..boundary)
                .map(|r| screen.row_text(r))
                .find(|line| !line.trim().is_empty())
                .is_some_and(|line| line.trim_start().starts_with('⎿'));
            if !text.is_empty() && !terminal_card::call_shape(text) && !result {
                start = Some((row, text.to_owned()));
                break;
            }
        }
    }
    let (first, text) = start?;
    let mut out = Vec::new();
    let mut left = MAX_CHARS;
    let mut clipped = false;
    let append = |out: &mut Vec<String>, left: &mut usize, clipped: &mut bool, row: &str| {
        if out.len() >= MAX_ROWS || *left == 0 {
            *clipped |= !row.is_empty();
            return;
        }
        let mut clean = row.chars().filter(|&c| {
            !c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        });
        let line: String = clean.by_ref().take(*left).collect();
        *left -= line.chars().count();
        *clipped |= clean.next().is_some();
        out.push(line);
    };
    append(&mut out, &mut left, &mut clipped, &text);
    for row in first + 1..boundary {
        let raw = screen.row_text(row);
        let text = raw.trim();
        if !text.is_empty()
            && (!raw.starts_with("  ")
                || text.starts_with('⎿')
                || terminal_card::starts(screen, row)
                || crate::view::working::working_row(text))
        {
            break;
        }
        append(&mut out, &mut left, &mut clipped, text);
    }
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    let mut out = out.join("\n");
    if clipped {
        out.push('…');
    }
    (!out.is_empty()).then_some(out)
}

fn status(text: &str) -> bool {
    matches!(text, "Updated plan" | "Answered Claude's questions:" | "Declined to answer Claude's questions:")
        || text.strip_prefix("Agent \"").is_some_and(|agent| agent.rsplit_once("\" was ").is_some())
}

/// Whitespace, terminal wrapping, curly quotes and simple Markdown punctuation can differ.
fn words(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// The terminal draws a wrapped table row one *visual* line at a time; the transcript has the
/// whole first cell before the next. Read between box-drawing separators in cell order too.
fn table_words(text: &str) -> Option<String> {
    if !text.contains('│') {
        return None;
    }
    let mut out = String::new();
    let mut cells: Vec<String> = Vec::new();
    let mut wrapped = false;
    for line in text.lines() {
        let parts = line.strip_prefix('│').and_then(|line| line.strip_suffix('│'));
        if let Some(parts) = parts {
            let parts: Vec<_> = parts.split('│').map(words).collect();
            if cells.len() == parts.len() {
                wrapped = true;
                for (cell, part) in cells.iter_mut().zip(parts) {
                    cell.push_str(&part);
                }
                continue;
            }
            out.extend(cells.drain(..));
            cells = parts;
        } else {
            out.extend(cells.drain(..));
            out.push_str(&words(line));
        }
    }
    out.extend(cells);
    wrapped.then_some(out)
}

fn transcript_has(markdown: &str, keys: &[&str]) -> bool {
    let contains = |haystack: String| keys.iter().any(|key| !key.is_empty() && haystack.contains(key));
    let has = |slice: &str| {
        contains(words(slice))
        // Parsing discards fence info strings and link destinations, and reads table cells
        // without markup. Only the transcript is parsed here, never the screen text.
        || contains(words(&mdshared_md_core::parse(slice).text))
    };
    // Bound both lookups, including when rechecking a remembered item after a redraw.
    let head = markdown.floor_char_boundary(TRANSCRIPT_BYTES.min(markdown.len()));
    let tail = markdown.ceil_char_boundary(markdown.len().saturating_sub(TRANSCRIPT_BYTES));
    has(&markdown[..head]) || tail > 0 && has(&markdown[tail..])
}

fn reconcile(context: &mut Context, model: &Model, boundary: usize, excerpt: String) {
    let raw = words(&excerpt);
    let key = table_words(&excerpt).unwrap_or_else(|| raw.clone());
    let (generation, prompt, revision) = (model.chat.generation, model.chat.prompt, model.revision);
    if let Some(old) = context.seen.as_mut()
        && (old.generation, old.prompt, old.revision, &old.key) == (generation, prompt, revision, &key)
    {
        old.excerpt = excerpt;
        old.boundary = boundary;
        return;
    }
    let turn = prompt.map_or(0, |at| at.saturating_add(1));
    let mut current = model
        .items
        .range(ItemId { offset: turn, block: 0 }..)
        .rev()
        .take(64)
        .filter_map(|(id, item)| match &item.kind {
            ItemKind::Assistant { markdown, .. } => Some((*id, markdown.as_str())),
            _ => None,
        })
        .take(8);
    let remembered = context.covered.as_ref().is_some_and(|covered| {
        (covered.generation, covered.prompt) == (generation, prompt)
            && model.items.get(&covered.assistant).is_some_and(|item| match &item.kind {
                // A longer or changed screen reading may be new prose, not just reflow.
                ItemKind::Assistant { markdown, .. } => covered.key == key || transcript_has(markdown, &[&key, &raw]),
                _ => false,
            })
    });
    // Search by position within this turn. A record arriving after the excerpt appeared may
    // describe earlier prose, even when it was appended at a larger byte offset.
    let covered = if remembered {
        true
    } else if !key.is_empty()
        && let Some((assistant, _)) = current.find(|(_, markdown)| transcript_has(markdown, &[&key, &raw]))
    {
        context.covered = Some(Covered { generation, prompt, assistant, key: key.clone() });
        true
    } else {
        false
    };
    context.seen = Some(Seen { excerpt, key, generation, prompt, revision, covered, boundary });
}

pub(super) fn observe(chat: &mut Chat, model: &Model, screen: &Screen) -> bool {
    let waiting = !chat.identity_unverified
        && model.error.is_none()
        && model.agent.is_none()
        && chat.last_gate != Some(Gate::Ended)
        && !screen.modes().alt_screen
        && (chat.question.has_screen_context(model) || terminal_card::waiting(chat));
    let before = chat.screen_context.text().map(str::to_owned);
    if chat.screen_context.covered.as_ref().is_some_and(|covered| {
        (covered.generation, covered.prompt) != (model.chat.generation, model.chat.prompt)
            || !model.items.contains_key(&covered.assistant)
    }) {
        chat.screen_context.covered = None;
    }
    let found = waiting
        .then(|| screens::context_boundary(screen))
        .flatten()
        .and_then(|top| excerpt(screen, top).map(|text| (top, text)));
    if let Some((top, text)) = found {
        reconcile(&mut chat.screen_context, model, top, text);
    } else {
        chat.screen_context.seen = None;
    }
    before.as_deref() != chat.screen_context.text()
}

/// A small strip at the end of the reading column, directly above the waiting card. It never
/// takes the whole conversation's room; remaining text can be read in the terminal.
pub(super) fn place(chat: &mut Chat, scale: f32) {
    let context = &mut chat.screen_context;
    context.rect = Rect::default();
    if !chat.question.visible() && !chat.terminal_card.shown() {
        return;
    }
    let Some(text) = context.text() else { return };
    let room = &mut chat.layout.conversation;
    let frame = chat.layout.box_frame;
    let width = frame.w - 2.0 * PAD;
    let max = (room.h * 0.55).min(180.0);
    if width <= 0.0 || max < HEAD + 19.0 {
        return;
    }
    let height = TextLayout::new(text, &DARK, scale, width, SIZE, None, false).height();
    let h = (HEAD + height + 6.0).min(max);
    context.height = height;
    context.rect = Rect::new(frame.x, room.bottom() - h, frame.w, h);
    room.h = (room.h - h - 6.0).max(0.0);
}

pub(super) fn draw(context: &Context, p: &mut Painter, pal: &Palette) {
    let r = context.rect;
    let Some(text) = context.text().filter(|_| r.h > 0.0) else { return };
    let width = r.w - 2.0 * PAD;
    let x = r.x + PAD;
    p.text(Face::Ui, 11.0, x, r.y + 9.0, LABEL, pal.muted, width);
    let layout = TextLayout::new(text, pal, p.scale, width, SIZE, None, false);
    let y = r.y + HEAD;
    let more = layout.height().max(context.height) > r.h - HEAD;
    let foot = if more && r.h >= HEAD + 36.0 { 16.0 } else { 0.0 };
    let clip = p.clip(Rect::new(x, y, width, (r.bottom() - y - foot).max(0.0)));
    layout.draw(p, x, y, None, pal);
    p.restore(clip);
    if foot > 0.0 {
        p.text(Face::Ui, 11.0, x, r.bottom() - foot / 2.0, "More in the terminal", pal.muted, width);
    }
}

#[cfg(test)]
mod tests {
    use claude_switch_core::transcript::Item;

    use super::screens::recorded::{FORM_FOUR_SCREEN, PERM_BASH, recorded};
    use super::*;

    fn model() -> Model {
        let temp = std::env::temp_dir();
        let mut model = Model::new(crate::view::model::Source::File(temp.join("screen-context.jsonl")), temp, || {});
        model.chat.prompt = Some(10);
        model
    }

    fn put(model: &mut Model, offset: u64, kind: ItemKind) {
        model.items.insert(ItemId { offset, block: 0 }, Item { timestamp: None, kind });
        model.revision += 1;
    }

    #[test]
    fn recorded_status_bullets_stop_the_search_and_tool_results_are_not_prose() {
        use super::screens::recorded::{AGENTS_CLOSED, ASK_MULTI, MULTI_REVIEW, PLAN};
        for (fixture, status) in [
            (PLAN, "Updated plan"),
            (MULTI_REVIEW, "Answered Claude's questions:"),
            (ASK_MULTI, "Declined to answer Claude's questions:"),
            (AGENTS_CLOSED, "Agent \"Second pinger\" was stopped by user"),
        ] {
            let label = format!("● {status}");
            // Use the recorded status row, with prose before it. End just after the bullet so
            // rejecting its result row alone (or skipping it to older prose) cannot pass.
            let prefix = format!("\n\n{label}");
            let fixture = fixture.replacen(&prefix, &format!("\n● Earlier prose\n{label}"), 1);
            let row = fixture.lines().skip(1).position(|row| row == label).unwrap();
            let screen = recorded(&fixture);
            assert!(excerpt(&screen, row + 1).is_none(), "{status}");
        }
        let plan = recorded(PLAN);
        assert!(excerpt(&plan, screens::context_boundary(&plan).unwrap()).is_none());
        let unknown = PLAN.replace("● Updated plan", "● Earlier prose\n\n● Tool status without a call shape\n");
        let screen = recorded(&unknown);
        assert_eq!(excerpt(&screen, screens::context_boundary(&screen).unwrap()).as_deref(), Some("Earlier prose"));
    }

    #[test]
    fn compares_the_transcripts_rendered_fences_reference_links_and_wrapped_table_cells() {
        for (markdown, text) in [
            ("Run:\n```bash\nls\n```\nThen check the output.", "Run:\nls\nThen check the output."),
            ("Read [the manual][ref] first.\n\n[ref]: https://example.invalid", "Read the manual first."),
            (
                "Results:\n\n| Name | Value |\n|---|---|\n| First cell | Second cell |",
                "Results:\n┌───────┬────────┐\n│ Name  │ Value  │\n├───────┼────────┤\n\
                 │ First │ Second │\n│ cell  │ cell   │\n└───────┴────────┘",
            ),
        ] {
            let mut context = Context::default();
            let mut model = model();
            put(&mut model, 12, ItemKind::Assistant { thought: false, markdown: markdown.into() });
            reconcile(&mut context, &model, 10, text.into());
            assert!(context.text().is_none(), "already recorded: {markdown}");
        }
    }

    #[test]
    fn a_late_record_for_earlier_prose_does_not_replace_the_visible_excerpt() {
        let screen = recorded(FORM_FOUR_SCREEN);
        let mut chat = Chat::default();
        let mut model = model();
        put(&mut model, 12, ItemKind::Assistant { thought: false, markdown: "Some other prose.".into() });
        chat.sync_question(&model, std::path::Path::new("."), &screen);
        assert!(observe(&mut chat, &model, &screen));
        let text = chat.screen_context.text().unwrap().to_owned();
        for offset in [11, 30] {
            // An earlier response loaded into the model or written late to the file.
            put(
                &mut model,
                offset,
                ItemKind::Assistant { thought: false, markdown: "An earlier part of the answer.".into() },
            );
            assert!(!observe(&mut chat, &model, &screen));
            assert_eq!(chat.screen_context.text(), Some(text.as_str()));
        }
    }

    #[test]
    fn a_confirmed_match_survives_a_half_drawn_screen_and_a_changed_excerpt_but_not_a_new_turn() {
        let fixture = FORM_FOUR_SCREEN.replace("  A separate input meter would make comparisons easier.\n", "");
        let screen = recorded(&fixture);
        let mut chat = Chat::default();
        let mut model = model();
        chat.sync_question(&model, std::path::Path::new("."), &screen);
        assert!(observe(&mut chat, &model, &screen));
        put(
            &mut model,
            12,
            ItemKind::Assistant {
                thought: false,
                markdown: "**The meters currently read the signal after processing.**\n\
                           A separate input meter would make comparisons easier."
                    .into(),
            },
        );
        assert!(observe(&mut chat, &model, &screen));
        assert!(chat.screen_context.text().is_none());
        let half_drawn = recorded(&fixture.replace("Enter to select · Tab/Arrow keys to navigate · Esc to cancel", ""));
        observe(&mut chat, &model, &half_drawn);
        assert!(chat.screen_context.seen.is_none());
        assert_eq!(chat.screen_context.covered.as_ref().unwrap().assistant.offset, 12);
        // The new screen exposes a further row. The known block doesn't reappear just because
        // this reading's key is longer than the last one, even when the item is beyond the scan.
        for offset in 20..90 {
            put(&mut model, offset, ItemKind::Assistant { thought: false, markdown: "Other recorded prose.".into() });
        }
        let resized = FORM_FOUR_SCREEN
            .replace("cursor 19 80", "cursor 19 80\n@size 110 40")
            .replace(&"─".repeat(100), &"─".repeat(110));
        let taller = recorded(&resized);
        assert_ne!(screen.cols(), taller.cols());
        assert!(!observe(&mut chat, &model, &taller));
        assert!(chat.screen_context.text().is_none());

        model.chat.prompt = Some(40);
        assert!(observe(&mut chat, &model, &taller));
        assert!(chat.screen_context.text().is_some());
    }

    #[test]
    fn a_remembered_match_does_not_hide_new_prose_starting_with_the_same_word() {
        let mut context = Context::default();
        let mut model = model();
        put(&mut model, 12, ItemKind::Assistant { thought: false, markdown: "Done.".into() });
        reconcile(&mut context, &model, 10, "Done.".into());
        assert!(context.text().is_none());
        let fresh = "Done with the first part; now I need your input.";
        reconcile(&mut context, &model, 10, fresh.into());
        assert_eq!(context.text(), Some(fresh));
    }

    #[test]
    fn only_assistant_prose_is_shown_until_the_transcript_catches_up() {
        let screen = recorded(FORM_FOUR_SCREEN);
        let mut chat = Chat::default();
        let mut model = model();
        let want = "The meters currently read the signal after processing.\nA separate input meter would make comparisons easier.";
        put(
            &mut model,
            12,
            ItemKind::Assistant { thought: false, markdown: "An earlier paragraph from the same turn.".into() },
        );
        chat.sync_question(&model, std::path::Path::new("."), &screen);
        assert!(observe(&mut chat, &model, &screen));
        assert_eq!(chat.screen_context.text(), Some(want));

        // Delayed queue/progress records aren't the missing assistant text, even if a prompt
        // happens to contain the same words. The screen never changes the conversation model.
        put(
            &mut model,
            20,
            ItemKind::Prompt {
                text: want.into(),
                uuid: None,
                pastes: Vec::new(),
                pictures: Vec::new(),
                synthetic: false,
                queued: true,
            },
        );
        assert!(!observe(&mut chat, &model, &screen));
        assert_eq!(chat.screen_context.text(), Some(want));
        let markdown = "The **meters** currently read the signal after processing. \
                        A separate [input meter](https://example.invalid/meters) would make comparisons easier.";
        put(&mut model, 24, ItemKind::Assistant { thought: false, markdown: markdown.into() });
        assert!(observe(&mut chat, &model, &screen));
        assert_eq!(chat.screen_context.text(), None);
        let later_page = recorded(&FORM_FOUR_SCREEN.replace("☐ Pre-DSP tap", "☒ Pre-DSP tap"));
        assert!(!observe(&mut chat, &model, &later_page), "screen redraws don't bring the excerpt back");
        assert_eq!(model.items.len(), 3);
    }

    #[test]
    fn text_already_in_the_transcript_is_not_repeated_and_the_strip_ends_with_the_card() {
        let screen = recorded(FORM_FOUR_SCREEN);
        let mut chat = Chat::default();
        let mut model = model();
        put(&mut model, 8, ItemKind::Assistant { thought: false, markdown: "A prior turn.".into() });
        put(
            &mut model,
            12,
            ItemKind::Assistant {
                thought: false,
                markdown: "# The meters currently read the signal after processing.\n\n\
                           A separate **input** meter would make comparisons easier."
                    .into(),
            },
        );
        chat.sync_question(&model, std::path::Path::new("."), &screen);
        assert!(!observe(&mut chat, &model, &screen));
        assert_eq!(chat.screen_context.text(), None);
        model.items.remove(&ItemId { offset: 12, block: 0 });
        model.chat.generation += 1;
        assert!(observe(&mut chat, &model, &screen));
        let idle = recorded(super::screens::recorded::PLAIN_IDLE);
        chat.sync_question(&model, std::path::Path::new("."), &idle);
        assert!(observe(&mut chat, &model, &idle));
        assert_eq!(chat.screen_context.text(), None);
    }

    #[test]
    fn a_screen_permission_card_can_show_plain_context_but_not_the_echo_or_tool_rows() {
        let fixture = PERM_BASH.replace(
            "● Bash(mkdir probe_dir_one)",
            "● **Literal** [text](https://example.invalid) <tag>\n\n● Bash(mkdir probe_dir_one)",
        );
        let screen = recorded(&fixture);
        let mut chat = Chat::default();
        let model = model();
        chat.sync_question(&model, std::path::Path::new("."), &screen);
        assert!(chat.question.prompt_answers());
        assert!(observe(&mut chat, &model, &screen));
        assert_eq!(chat.screen_context.text(), Some("**Literal** [text](https://example.invalid) <tag>"));

        let echo = recorded(&fixture.replace("● **Literal**", "❯ **Literal**"));
        assert!(observe(&mut chat, &model, &echo));
        assert_eq!(chat.screen_context.text(), None);
    }

    #[test]
    fn excerpts_are_bounded_and_unsafe_directional_controls_are_removed() {
        let fixture = format!("cursor 21 0\n@size 200 40\n● Plain \u{202e}text\n{}", "  some text\n".repeat(20));
        let screen = recorded(&fixture);
        let text = excerpt(&screen, 21).unwrap();
        assert_eq!(text.lines().count(), MAX_ROWS);
        assert!(text.starts_with("Plain text\n") && text.ends_with('…'));
        let line = "x".repeat(MAX_CHARS + 10);
        let fixture = format!("cursor 1 0\n@size {} 2\n● {line}", line.len() + 2);
        let text = excerpt(&recorded(&fixture), 1).unwrap();
        assert_eq!(text.chars().count(), MAX_CHARS + 1);
        assert!(text.ends_with('…'));
    }
}
