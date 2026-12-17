use std::cell::RefCell;

use mdshared_ui::anim::pop;
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::host::Cx;
use mdshared_ui::notice::{bar_button, bar_button_w};
use mdshared_ui::overlay::{Bubble, TOAST_H, TOAST_RISE};

use crate::state::{AppState, Msg, Target};
use crate::winfile::RestoreTabs;

use super::TOAST_PREFIX;

impl AppState {
    pub fn draw_tab_restore(&mut self, p: &mut Painter, top: f32, w: f32) -> f32 {
        let retry = self.restore.pending.is_empty();
        let n = if retry { self.restore.retry_count() } else { self.restore.pending.len() };
        if n == 0
            || self.restore.started
            || (self.win_file.restore_tabs == RestoreTabs::Never && !retry)
            || (self.win_file.restore_tabs == RestoreTabs::Always && !retry && !self.autosave.unread)
            || !self.scanned
        {
            return top;
        }
        let tabs = if n == 1 { "tab" } else { "tabs" };
        let r = Rect::new(0.0, top, w, 38.0);
        let pal = *self.pal();
        p.fill(r, pal.bar);
        p.fill(Rect::new(r.x, r.bottom() - p.px(), r.w, p.px()), pal.line);
        let mut x = r.right() - 12.0;
        // Inspect exactly the rows begin_tab_restore will take, including manual retries.
        let choices = self
            .restore
            .pending
            .iter()
            .chain(&self.restore.deferred)
            .chain(&self.restore.kept)
            .take(n)
            .filter(|row| row.can_choose_opencode_mode())
            .count();
        let mut buttons = vec![("Dismiss", Target::DismissTabs, false)];
        if choices == 0 {
            buttons.push(("Reopen", Target::RestoreTabs, true));
        } else {
            let (chat_label, terminal_label) = if choices == n {
                (crate::actions::OPEN_CHAT_LABEL, "Open in terminal")
            } else {
                ("Reopen · OpenCode in chat", "Reopen · OpenCode in terminal")
            };
            for primary in [false, true] {
                let chat = self.config.opencode_chat == primary;
                buttons.push((
                    if chat { chat_label } else { terminal_label },
                    Target::RestoreOpenCode { chat },
                    primary,
                ));
            }
        }
        for (label, target, primary) in buttons {
            x -= bar_button_w(p, label);
            let rect = bar_button(
                p,
                &pal,
                x,
                r.cy(),
                label,
                primary,
                self.hover == Some(target),
                self.pressed == Some(target),
            );
            self.hits.push((rect, target));
            x -= 8.0;
        }
        p.text(
            Face::Ui,
            12.5,
            14.0,
            r.cy(),
            &if retry { format!("Recover {n} saved {tabs}") } else { format!("Reopen {n} {tabs} from last time") },
            pal.muted,
            (x - 14.0).max(0.0),
        );
        r.bottom()
    }
}

#[cfg(test)]
#[test]
#[ignore = "writes demo window screenshots of OpenCode entry points"]
fn opencode_actions_shots_entries() {
    use crate::view::chat::readme_shots::{self as shots, Size};
    use mdshared_ui::gfx::Gfx;
    use std::path::PathBuf;
    use std::time::Instant;

    let dir = std::env::var_os("OC_ACTIONS_SHOTS")
        .map(|dir| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(dir))
        .unwrap_or_else(|| std::env::temp_dir().join("claude-switch-opencode-actions-shots"));
    std::fs::create_dir_all(&dir).unwrap();
    let size = Size { w: 1024.0, h: 680.0, scale: 1.25 };
    for (theme, dark) in [("light", false), ("dark", true)] {
        let mut st = shots::window(dark);
        let folder = st.sessions[0].cwd.clone();
        let id = st.open_opencode_tab(&folder, crate::opencode_tab::Start::Session("ses_tiles".into())).unwrap();
        st.show_tab(crate::tabs::SESSIONS);
        let now = Instant::now();
        for name in ["new-tab", "terminal-menu", "reopen"] {
            if name == "reopen" {
                st.config.opencode_chat = !dark;
                let mut row = super::Entry::opencode(folder.clone(), true);
                row.opencode_companion = Some("ses_prev".into());
                st.restore.pending.push_back(row);
            }
            let mut bmp = shots::settled_at(&mut st, now, size);
            match name {
                "new-tab" => st.main_menu(st.rect_of(Target::MenuButton).unwrap()),
                "terminal-menu" => st.tab_menu(id, st.rect_of(Target::Tab(id)).unwrap()),
                _ => {}
            }
            if let Some((_, mut menu)) = st.menu.take() {
                let mut gfx = Gfx::new();
                menu.draw(&mut Painter::new(&mut bmp, &mut gfx, size.scale), st.pal(), size.w, size.h);
            }
            bmp.write_png(&dir.join(format!("opencode-{name}-{theme}.png"))).unwrap();
        }
    }
}

fn height(p: &mut Painter, text: &str, window: Rect) -> f32 {
    if text.starts_with(TOAST_PREFIX) {
        let w = window.w - 68.0;
        (p.paragraph_height_wrapped(Face::Ui, 13.0, w, text, Wrap::Anywhere) + 20.0)
            .clamp(TOAST_H, (window.h - 120.0).max(TOAST_H))
    } else {
        TOAST_H
    }
}

pub fn draw_toasts(st: &mut AppState, cx: &mut Cx<'_, Msg>, p: &mut Painter, window: Rect) {
    let pal = *st.pal();
    let cards = crate::windowlook::Cards::for_frame(st, p);
    let frames = {
        // The toolkit asks for a pure height callback; the painter caches text shaping.
        let measure = RefCell::new(&mut *p);
        st.toasts.frame(cx.anim(), "toasts", |text| height(&mut measure.borrow_mut(), text, window), 8.0)
    };
    for shown in frames {
        let mut b = Bubble::toast(p, shown.item, window);
        b.rect.y -= shown.lift;
        if shown.item.starts_with(TOAST_PREFIX) {
            let h = height(p, shown.item, window);
            b.rect = Rect::new(window.x + 16.0, b.rect.bottom() - h, window.w - 32.0, h);
        }
        pop(p, b.bounds(), shown.t, (0.0, TOAST_RISE), |p| {
            cards.draw(p, b.rect, pal.popup, |p| {
                if shown.item.starts_with(TOAST_PREFIX) {
                    let r = b.rect;
                    p.shadow(r, 8.0, pal.dark);
                    p.frame(r, 8.0, pal.popup, pal.popup_line);
                    let inset = p.clip(r.inset(8.0));
                    p.paragraph_wrapped(
                        Face::Ui,
                        13.0,
                        r.x + 18.0,
                        r.y + 10.0,
                        r.w - 36.0,
                        shown.item,
                        pal.text,
                        Wrap::Anywhere,
                    );
                    p.restore(inset);
                } else {
                    b.draw(p, &pal);
                }
            })
        });
        let bounds = b.presence_bounds().inset(-8.0);
        st.animation.moving_overlay(bounds);
    }
}
