//! Start a native tab in a separate Git checkout. The window remains responsive while Git runs.

#[cfg(test)]
use std::path::PathBuf;
use std::time::Instant;

use claude_switch_core::housekeeping::{CreatedWorktree, add_worktree, check_worktree_name};
use mdshared_app::job::Job;

use super::NativeTab;
use crate::dialogs::{Dialog, NameFor, name_dialog};
use crate::state::AppState;

pub(crate) type Jobs = Vec<Job<Result<(CreatedWorktree, NativeTab), String>>>;

const SUBMODULE_NOTICE: &str = "Initialize submodules from this worktree.\ngit submodule update --init --recursive";

fn name_dialog_for(tab: u64, name: &str) -> Dialog {
    name_dialog("New native tab in a worktree", name, NameFor::NativeWorktree(tab))
}

impl AppState {
    pub(crate) fn ask_native_worktree(&mut self, tab: u64) {
        let id = crate::opencode_chat::new_session_id();
        let name = format!("native-{}", &id[id.len() - 6..]);
        self.dialog = Some(name_dialog_for(tab, &name));
    }

    pub(crate) fn start_native_worktree(&mut self, tab: u64, name: &str) -> Result<(), String> {
        check_worktree_name(name)?;
        let from = self.tabs.get(tab).ok_or("The source tab was closed.")?;
        let folder = from.folder.clone().ok_or("The tab has no working folder.")?;
        let old = from.native.clone().ok_or("The source is not a native tab.")?;
        let native = NativeTab { scheduled: None, session: crate::opencode_chat::new_session_id(), ..old };
        if self.source.is_demo() {
            let worktree = folder.join(".claude").join("worktrees").join(name);
            self.finish_native_worktree(CreatedWorktree { path: worktree, has_submodules: false }, native);
            return Ok(());
        }
        let name = name.to_owned();
        let job = Job::start(self.wake_fn(), move |_, _| {
            let new_folder = add_worktree(&folder, &name).map_err(|e| e.to_string())?;
            Ok((new_folder, native))
        })
        .map_err(|err| err.to_string())?;
        self.native_worktrees.push(job);
        Ok(())
    }

    pub(super) fn take_native_worktrees(&mut self) -> bool {
        let jobs = std::mem::take(&mut self.native_worktrees);
        let mut changed = false;
        for job in jobs {
            if job.running() {
                self.native_worktrees.push(job);
                continue;
            }
            changed = true;
            match job.take() {
                Some(Ok((folder, native))) => self.finish_native_worktree(folder, native),
                Some(Err(why)) => self.error("Could not create the worktree", why),
                None => self.error("Could not create the worktree", "The Git job ended early.".into()),
            }
        }
        changed
    }

    fn finish_native_worktree(&mut self, worktree: CreatedWorktree, native: NativeTab) {
        match self.open_native_agent_tab(&worktree.path, Some(native), None) {
            Ok(id) => {
                if worktree.has_submodules
                    && let Some(pane) = self.tabs.get_mut(id).and_then(|tab| tab.opencode_chat.as_mut())
                {
                    pane.draft_notice(SUBMODULE_NOTICE);
                }
                self.autosave_soon(Instant::now());
            }
            Err(why) => self.error("Worktree created. Could not open a native tab", why),
        }
    }
}

#[cfg(test)]
#[test]
#[ignore = "writes offscreen native worktree dialog screenshots"]
fn native_worktree_shots() {
    use crate::opencode_chat_tab::DrawCtx;
    use crate::view::chat::readme_shots::{Size, settled_at, window};
    use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::{Gfx, Painter, Rect};

    let dir = std::env::var_os("OC_PANELS_SHOTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("claude-switch-opencode-panels-shots"));
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, dark) in [("dark", true), ("light", false)] {
        for (size, width) in [("wide", 1280.), ("narrow", 480.)] {
            let mut st = window(dark);
            st.dialog = Some(name_dialog_for(1, "native-b4f37a"));
            let bmp = settled_at(&mut st, Instant::now(), Size { w: width, h: 720., scale: 1. });
            bmp.write_png(&dir.join(format!("native-worktree-{theme}-{size}.png"))).unwrap();

            st.dialog = None;
            st.config.native_agent.endpoints = vec![Endpoint {
                name: "Fixture".into(),
                format: NativeFormat::Anthropic,
                base_url: "http://127.0.0.1:9".into(),
                key_env: None,
                env_origin_unverified: false,
                chatgpt: false,
                provider: None,
                cold_minutes: None,
                speed_tiers: Default::default(),
                models: vec![NativeModel {
                    id: "fixture".into(),
                    window: Default::default(),
                    efforts: Vec::new(),
                    image_input: None,
                    gateway_provider: None,
                    default_effort: None,
                }],
            }];
            let checkout = tempfile::tempdir().unwrap();
            st.finish_native_worktree(
                CreatedWorktree { path: checkout.path().to_owned(), has_submodules: true },
                NativeTab {
                    scheduled: None,
                    session: "worktree-fixture".into(),
                    endpoint: "Fixture".into(),
                    model: "fixture".into(),
                    effort: None,
                    mode: super::NativeMode::NEW_TAB,
                    network: false,
                },
            );
            let pal = *st.pal();
            let scheme = crate::termtheme::scheme("auto", &pal);
            let tab = st.tabs.shown_mut().expect("the new native tab");
            assert!(tab.native.is_some());
            let pane = tab.opencode_chat.as_mut().expect("the native chat pane");
            let now = Instant::now();
            pane.drain(now);
            let ctx = DrawCtx {
                now,
                mouse: (-1., -1.),
                focused: true,
                usage_open: false,
                motion: false,
                blink: None,
                diff: crate::view::look::Diff::from_ansi(&scheme.ansi),
                scheme,
                reading: Default::default(),
                high_contrast: false,
            };
            let mut bmp = Bitmap::new(width as u32, 720);
            let mut gfx = Gfx::new();
            let mut painter = Painter::new(&mut bmp, &mut gfx, 1.);
            pane.draw(&mut painter, &pal, Rect::new(0., 0., width, 720.), ctx);
            bmp.write_png(&dir.join(format!("native-submodule-notice-{theme}-{size}.png"))).unwrap();
        }
    }
}

#[cfg(test)]
#[test]
fn cold_chatgpt_worktree_keeps_its_mode() {
    super::tests::cold_mode("worktree", |st, folder, native, _| {
        st.finish_native_worktree(CreatedWorktree { path: folder.into(), has_submodules: false }, native);
    });
}
