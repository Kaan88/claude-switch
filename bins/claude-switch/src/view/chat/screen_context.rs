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
    rect: Rect,
    height: f32,
}

struct Seen {
    excerpt: String,
    key: String,
    generation: u64,
    prompt: Option<u64>,
    revision: u64,
    assistant: Option<ItemId>,
    covered: bool,
    boundary: usize,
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
            if !text.is_empty() && !terminal_card::call_shape(text) {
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

/// Whitespace, terminal wrapping, curly quotes and simple Markdown punctuation can differ.
fn words(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).collect()
}

fn transcript_has(markdown: &str, key: &str) -> bool {
    words(markdown).contains(key)
        // Link destinations do not appear in the rendered terminal text. Only the transcript
        // is parsed here, never the screen text.
        || markdown.contains("](") && words(&mdview_core::parse(markdown).text).contains(key)
}

fn reconcile(context: &mut Context, model: &Model, boundary: usize, excerpt: String) {
    let key = words(&excerpt);
    let (generation, prompt, revision) = (model.chat.generation, model.chat.prompt, model.revision);
    let mut same = context.seen.as_mut().filter(|old| old.generation == generation && old.key == key);
    if let Some(old) = same.as_mut()
        && old.prompt == prompt
        && (old.covered || old.revision == revision)
    {
        old.excerpt = excerpt;
        old.boundary = boundary;
        return;
    }
    let turn = prompt.map_or(0, |at| at.saturating_add(1));
    let newer = model
        .items
        .range(ItemId { offset: turn, block: 0 }..)
        .rev()
        .take(64)
        .filter_map(|(id, item)| match &item.kind {
            ItemKind::Assistant { markdown } => Some((*id, markdown.as_str())),
            _ => None,
        })
        .take(8);
    let mut assistant = None;
    let mut matched = false;
    for (id, markdown) in newer {
        assistant.get_or_insert(id);
        // Bound the comparison as well as the terminal excerpt. Check both ends of a long
        // transcript block; the excerpt starts at a visible bullet, not arbitrary scrollback.
        let head = markdown.floor_char_boundary(TRANSCRIPT_BYTES.min(markdown.len()));
        let tail = markdown.ceil_char_boundary(markdown.len().saturating_sub(TRANSCRIPT_BYTES));
        if !key.is_empty()
            && (transcript_has(&markdown[..head], &key) || tail > 0 && transcript_has(&markdown[tail..], &key))
        {
            matched = true;
            break;
        }
    }
    let same = context.seen.as_ref().filter(|old| old.generation == generation && old.key == key);
    // The file can add text with different formatting, or several assistant blocks, alongside
    // the call. Any newer assistant item of the current turn replaces this same screen excerpt;
    // prompt, tool, queue and notice records alone don't. Don't resurrect it on a page change.
    let covered = matched || same.is_some_and(|old| !old.covered && assistant > old.assistant);
    context.seen = Some(Seen { excerpt, key, generation, prompt, revision, assistant, covered, boundary });
}

pub(super) fn observe(chat: &mut Chat, model: &Model, screen: &Screen) -> bool {
    let waiting = !chat.identity_unverified
        && model.error.is_none()
        && model.agent.is_none()
        && chat.last_gate != Some(Gate::Ended)
        && !screen.modes().alt_screen
        && (chat.question.has_screen_context(model) || terminal_card::waiting(chat));
    let before = chat.screen_context.text().map(str::to_owned);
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
    fn only_assistant_prose_is_shown_until_the_transcript_catches_up() {
        let screen = recorded(FORM_FOUR_SCREEN);
        let mut chat = Chat::default();
        let mut model = model();
        let want = "The meters currently read the signal after processing.\nA separate input meter would make comparisons easier.";
        put(&mut model, 12, ItemKind::Assistant { markdown: "An earlier paragraph from the same turn.".into() });
        chat.sync_question(&model, std::path::Path::new("."), &screen);
        assert!(observe(&mut chat, &model, &screen));
        assert_eq!(chat.screen_context.text(), Some(want));

        // Delayed queue/progress records aren't the missing assistant text, even if a prompt
        // happens to contain the same words. The screen never changes the conversation model.
        put(
            &mut model,
            20,
            ItemKind::Prompt { text: want.into(), pictures: Vec::new(), synthetic: false, queued: true },
        );
        assert!(!observe(&mut chat, &model, &screen));
        assert_eq!(chat.screen_context.text(), Some(want));
        let markdown = "The **meters** currently read the signal after processing. \
                        A separate [input meter](https://example.invalid/meters) would make comparisons easier.";
        put(&mut model, 24, ItemKind::Assistant { markdown: markdown.into() });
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
        put(&mut model, 8, ItemKind::Assistant { markdown: "A prior turn.".into() });
        put(
            &mut model,
            12,
            ItemKind::Assistant {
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
