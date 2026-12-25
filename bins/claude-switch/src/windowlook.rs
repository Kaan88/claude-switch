//! Host appearance and short-lived popup motion. Terminal opacity is independent of the chrome veil.

use mdshared_app::backdrop::Backdrop;
use mdshared_ui::anim::{AsId, Id, Policy, document};
use mdshared_ui::appearance::Appearance;
use mdshared_ui::chrome::TITLE_H;
use mdshared_ui::gfx::{Painter, Rect, Rgb, rgb};
use mdshared_ui::host::Cx;
use mdshared_ui::menu::{Look, Menu};
use mdshared_ui::theme::Palette;
use mdshared_ui::tokens::{ACCENT_CONTRAST, accented, legible};

use crate::dialogs;
use crate::state::{AppState, Msg};
mod overlay;
pub(crate) use overlay::Cards;

/// `base` (one of `termtheme::palettes`) with Claude's clay as its own accent, then the accent
/// the appearance asks for put in: clay stays available on every palette.
pub fn palette(base: &Palette, look: &Appearance, system: Option<Rgb>) -> Palette {
    // The lighter clay target does not clear 4.5:1 on the light title and selected surfaces.
    let clay = rgb(if base.dark { 0xd97757 } else { 0x923d23 });
    let ratio = if crate::termtheme::palettes::of(base).high_contrast { 7.0 } else { ACCENT_CONTRAST };
    look.palette(&accented(base, legible(clay, base.page, ratio)), system, None)
}

pub fn apply(st: &AppState, cx: &mut Cx<'_, Msg>) {
    cx.set_dark(st.pal().dark);
    cx.set_backdrop(Backdrop::parse(&st.config.appearance.backdrop).unwrap_or_default(), st.pal());
    cx.set_backdrop_veil(Some(217)); // At most 15% compositor colour in frosted chrome.
    cx.anim().set_policy(if st.high_contrast { Policy::Never } else { st.appearance.motion.policy() });
}

fn popup<T: Clone + PartialEq>(
    cx: &mut Cx<'_, Msg>,
    p: &mut Painter,
    window: Rect,
    pal: &Palette,
    menu: &mut Menu<T>,
    style: (Look, bool),
    (id, switches): (impl AsId, &[(T, bool)]),
) -> Rect {
    let id = Id::new(id);
    let (look, hc) = style;
    menu.set_look(look);
    menu.set_high_contrast(hc);
    let t = cx.anim().value_from(id, 0.0_f32, 1.0, document::MENU.enter);
    if t < 1.0 {
        menu.draw_entering_with(p, window, t, mdshared_ui::menu::Entrance::Drop, |p, m| {
            m.draw_in(p, pal, window);
            menu_switches(p, pal, m, switches);
        });
        menu.presence_bounds()
    } else {
        menu.draw_in_animated(p, pal, window, cx.anim(), id);
        menu_switches(p, pal, menu, switches);
        menu.drawn_bounds()
    }
}

fn menu_switches<T: Clone + PartialEq>(p: &mut Painter, pal: &Palette, menu: &Menu<T>, switches: &[(T, bool)]) {
    use mdshared_ui::toggle::{self, Toggle};
    if switches.is_empty() {
        return;
    }
    let clip = p.clip(menu.rect().inset(1.0));
    for (i, item) in menu.items.iter().enumerate() {
        if let Some((_, on)) = switches.iter().find(|(id, _)| id == &item.id) {
            let row = menu.row_rect(i);
            // Keep a column for Ctrl+D and Delete to the right of the switch.
            let r = Rect::new(
                row.right() - 64.0 - toggle::TOGGLE_W,
                row.cy() - toggle::TOGGLE_H / 2.0,
                toggle::TOGGLE_W,
                toggle::TOGGLE_H,
            );
            toggle::draw_toggle(
                p,
                pal,
                r,
                &Toggle::new(*on),
                toggle::Look { hovered: menu.hover == Some(i), disabled: !item.enabled, ..Default::default() },
            );
        }
    }
    p.restore(clip);
}

/// The tooltip that shows now, if any.
pub fn draw_tip(st: &AppState, p: &mut Painter, window: Rect) {
    // A menu row's tip is drawn above its menu (`draw_menu_tip`).
    if let Some(over) = st.tip.shown().filter(|o| !matches!(o.key, crate::state::Target::MenuItem(_))) {
        let pal = *st.pal();
        // A shortcut at the end, "Read the sessions again (F5)", stands apart in the muted ink.
        if let Some((label, keys)) = split_shortcut(&over.text).filter(|_| static_tip(&over.text)) {
            let tip = mdshared_ui::overlay::Bubble::tip_shortcut(p, label, keys, over.anchor, window.w, window.h);
            Cards::for_frame(st, p).draw(p, tip.rect(), pal.popup, |p| tip.draw(p, &pal));
            return;
        }
        let tip = mdshared_ui::overlay::Bubble::tip(p, &over.text, over.anchor, window.w, window.h);
        Cards::for_frame(st, p).draw(p, tip.rect, pal.popup, |p| tip.draw(p, &pal));
    }
}

/// Width a menu row's tooltip wraps at: its texts explain a choice in a few sentences.
const MENU_TIP_W: f32 = 380.0;

/// The tooltip of a popup menu's row, drawn over the menu, wrapped.
fn draw_menu_tip(st: &mut AppState, p: &mut Painter, window: Rect) {
    let Some(over) = st.tip.shown().filter(|o| matches!(o.key, crate::state::Target::MenuItem(_))) else { return };
    let pal = *st.pal();
    let tip = mdshared_ui::overlay::Bubble::tip_wrapped(p, &over.text, over.anchor, window.w, window.h, MENU_TIP_W);
    Cards::for_frame(st, p).draw(p, tip.rect(), pal.popup, |p| tip.draw(p, &pal));
    st.animation.overlay(tip.bounds());
}

/// Whether `text` is one of the app's own tooltips with a shortcut, never a tip that shows
/// user data (a folder named "Report (F1)" keeps its brackets).
pub fn static_tip(text: &str) -> bool {
    use crate::state::Target;
    use crate::termfind::FindControl;
    let bar = [
        Target::Refresh,
        Target::NewSession,
        Target::SearchInConversations,
        Target::SearchConversation,
        Target::SessionToggle,
    ]
    .into_iter()
    .filter_map(crate::topbar::tip_of);
    let find = [
        FindControl::Case,
        FindControl::Word,
        FindControl::Regex,
        FindControl::Previous,
        FindControl::Next,
        FindControl::Close,
    ]
    .into_iter()
    .filter_map(crate::termfind::tip_of);
    bar.chain(find).any(|tip| tip == text)
}

/// A tooltip's text and the shortcut in brackets at its end ("Match case (Alt+C)"), when it
/// ends with one: one word that is a key or a chord. Sentences in brackets stay in the text.
pub fn split_shortcut(text: &str) -> Option<(&str, &str)> {
    let open = text.strip_suffix(')')?.rfind(" (")?;
    let keys = &text[open + 2..text.len() - 1];
    let key = keys.rsplit('+').next().unwrap_or(keys);
    let chord = keys.contains('+') && ["Ctrl+", "Alt+", "Shift+"].iter().any(|m| keys.starts_with(m));
    let named = ["Enter", "Esc", "Escape", "Tab", "Space", "Delete"].contains(&key)
        || key.strip_prefix('F').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    (!keys.contains(' ') && (chord || named)).then(|| (&text[..open], keys))
}

pub fn draw_overlays(st: &mut AppState, cx: &mut Cx<'_, Msg>, p: &mut Painter, window: Rect) {
    crate::usage_ui::draw_popup(st, p, window, cx.now());
    let pal = *st.pal();
    let mut look = st.appearance.menu_look();
    look.soft_shadow = !st.high_contrast;
    look.shadow &= !st.high_contrast;
    let cards = Cards::for_frame(st, p);
    let style = (cards.menu(look), st.high_contrast);
    if let Some(menu) = st.accounts_dd.menu_mut() {
        let bounds = popup(cx, p, window, &pal, menu, style, ("accounts-menu", &[]));
        st.animation.moving_overlay(bounds);
    }
    // A field's menu over a dialog belongs above it.
    let over_dialog = st.dialog.is_some();
    let switches = matches!(st.menu, Some((crate::state::MenuKind::Row, _))).then(|| st.row_switches());
    let switches = switches.as_ref().map_or(&[][..], |rows| rows.as_slice());
    if !over_dialog && let Some((kind, menu)) = &mut st.menu {
        let bounds = popup(cx, p, window, &pal, menu, style, (("popup", *kind), switches));
        st.animation.moving_overlay(bounds);
        draw_menu_tip(st, p, window);
    }
    let t = if st.dialog.is_some() {
        st.animation.regions.push(window);
        cx.anim().value_from("dialog-enter", 0.0_f32, 1.0, document::DIALOG.enter)
    } else {
        1.0
    };
    dialogs::draw(st, cx, p, window, t);
    // Nothing of Settings shows while it is peeked through, its tooltips included.
    if over_dialog && !st.settings_peeking() {
        draw_tip(st, p, window);
    }
    if over_dialog && let Some((kind, menu)) = &mut st.menu {
        let bounds = popup(cx, p, window, &pal, menu, style, (("popup", *kind), switches));
        st.animation.moving_overlay(bounds);
        draw_menu_tip(st, p, window);
    }
    if let Some(crate::dialogs::Dialog::Compact(dialog)) = &mut st.dialog
        && let Some(bounds) = dialog.draw_summary_menu(p, &pal, window)
    {
        st.animation.overlay(bounds);
    }
    if let Some(palette) = &mut st.palette {
        let t = cx.anim().value_from("palette-enter", 0.0_f32, 1.0, document::MENU.enter);
        if palette.edit_menu_open() {
            // The field's popup can extend beyond the palette card (even on a translucent terminal).
            palette.draw_presence(p, &pal, window, TITLE_H, true, t);
            if let Some(bounds) = palette.edit_menu_bounds() {
                st.animation.overlay(bounds);
            }
        } else {
            let r = palette.layout(window, TITLE_H);
            mdshared_ui::anim::pop(p, r.inset(-18.0), t, (0.0, -mdshared_ui::menu::MENU_DROP), |p| {
                cards.draw(p, r, pal.popup_line, |p| palette.draw(p, &pal, window, TITLE_H, true));
            });
        }
        if t < 1.0 {
            st.animation.moving_overlay(palette.presence_bounds());
        } else {
            st.animation.overlay(palette.rect().inset(-18.));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdshared_ui::{appearance::AccentFrom, cover::contrast, gfx::mix, theme};

    #[test]
    fn a_tooltip_shortcut_at_the_end_is_split_off() {
        assert_eq!(split_shortcut("Read the sessions again (F5)"), Some(("Read the sessions again", "F5")));
        assert_eq!(split_shortcut("Toggle session view (Ctrl+Shift+E)"), Some(("Toggle session view", "Ctrl+Shift+E")));
        assert_eq!(split_shortcut("Match case (Alt+C)"), Some(("Match case", "Alt+C")));
        assert_eq!(split_shortcut("Close (Escape)"), Some(("Close", "Escape")));
        assert_eq!(split_shortcut("Next match, below (Shift+Enter)"), Some(("Next match, below", "Shift+Enter")));
        assert_eq!(split_shortcut("* Brewing... (Escape to interrupt)"), None);
        assert_eq!(split_shortcut("Switch Chat / Terminal (F6 works while this list is open)"), None);
        assert_eq!(split_shortcut("Sessions (archived)"), None);
        assert_eq!(split_shortcut("No brackets"), None);
        assert_eq!(split_shortcut("(F5)"), None, "nothing before the shortcut");
        assert!(static_tip("Read the sessions again (F5)") && static_tip("Match case (Alt+C)"));
        assert!(!static_tip(r"D:\work\Report (F1)"), "a folder's name is user data");
        assert!(split_shortcut(r"D:\work\Report (F1)").is_some(), "which split_shortcut alone would cut");
    }

    #[test]
    fn a_menu_switch_keeps_the_row_label_and_shortcut_in_place() {
        use mdshared_text::Bitmap;
        use mdshared_ui::{
            gfx::{Face, Gfx},
            menu::Item,
        };
        let window = Rect::new(0.0, 0.0, 320.0, 220.0);
        let pal = theme::DARK;
        let mut bmp = Bitmap::new(320, 220);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let mut m = Menu::new(
            vec![Item::new(1, "Pinned").hint("Ctrl+D"), Item::new(2, "Session hidden").hint("Delete")],
            16.0,
            16.0,
            false,
        )
        .min_width(244.0);
        m.draw_in(&mut p, &pal, window);
        let before = p.bmp.pixels.clone();
        menu_switches(&mut p, &pal, &m, &[(1, true), (2, false)]);
        let mut changed = [false; 2];
        for (i, item) in m.items.iter().enumerate() {
            let r = m.row_rect(i);
            let label_end = r.x + 10.0 + p.measure(Face::Ui, m.look().text, &item.label);
            let hint_left = r.right() - 10.0 - p.measure(Face::Ui, 12.0, &item.hint);
            for y in r.y as usize..r.bottom() as usize {
                for x in r.x as usize..r.right() as usize {
                    let off = (y * 320 + x) * 4;
                    if before[off..off + 4] != p.bmp.pixels[off..off + 4] {
                        assert!(x as f32 > label_end && (x as f32) < hint_left);
                        changed[i] = true;
                    }
                }
            }
        }
        assert_eq!(changed, [true, true]);
        if let Some(dir) = std::env::var_os("CS_THEME_SHOTS") {
            p.bmp.write_png(&std::path::Path::new(&dir).join("menu-switches.png")).unwrap();
        }
    }

    #[test]
    fn clay_is_readable_on_light_surfaces_and_its_button_label_is_readable_in_both_themes() {
        let light = palette(&theme::LIGHT, &Appearance::DEFAULT, None);
        for surface in [
            light.page,
            light.title,
            light.bar,
            light.pane,
            light.field,
            light.popup,
            light.hover,
            light.press,
            light.on,
        ] {
            assert!(contrast(light.accent, surface) >= 4.5, "{surface:?}");
        }
        let dark = palette(&theme::DARK, &Appearance::DEFAULT, None);
        assert_eq!(dark.accent, rgb(0xd97757));
        assert_ne!(light.selection, theme::LIGHT.selection);
        for pal in [light, dark] {
            for t in [0.0, 0.1, 0.2] {
                assert!(contrast(mix(pal.accent, pal.popup, t), pal.on_accent) >= 4.5);
            }
        }
    }

    #[test]
    fn clay_reads_on_every_palette_surface_and_high_contrast_holds_seven_to_one() {
        use crate::termtheme::palettes::{DARK_THEMES, LIGHT_THEMES};
        for t in DARK_THEMES.iter().chain(LIGHT_THEMES) {
            let pal = palette(&t.palette, &Appearance::DEFAULT, None);
            let ratio = if t.high_contrast { 7.0 } else { 4.5 };
            assert!(contrast(pal.accent, pal.page) >= ratio, "{}", t.id);
            for surface in [pal.title, pal.bar, pal.pane, pal.field, pal.popup] {
                assert!(contrast(pal.accent, surface) >= 3.0, "{} {surface:?}", t.id);
            }
            assert!(contrast(pal.accent, pal.on_accent) >= 4.5, "{}", t.id);
            assert!(contrast(pal.text, pal.selection) >= 3.0, "{}", t.id);
            // The same hue on every palette: red leads.
            assert!(pal.accent[0] > pal.accent[1] && pal.accent[1] > pal.accent[2] / 2, "{} {:?}", t.id, pal.accent);
        }
    }

    #[test]
    fn a_saved_custom_accent_wins() {
        let custom = rgb(0x004080);
        let mut look = Appearance::DEFAULT;
        look.accent = AccentFrom::Custom(custom);
        assert_eq!(palette(&theme::LIGHT, &look, None).accent, custom);
    }
}
