//! Agents › Other jobs. The worker scan owns the inventory and the order.
//! Retain only the identities on the painted page across refreshes.
use std::collections::HashMap;
use std::path::Path;

use claude_switch_core::bridge::{Job, folders::same_dir};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::overlay::draw_dialog_button;
use mdshared_ui::theme::Palette;

use crate::state::{AppState, Target};
use crate::tabs::Tab;
use crate::worker_details::JobKey;

#[derive(Default)]
pub(crate) struct OtherJobs {
    first: usize,
    per_page: usize,
    total: usize,
    wheel_remainder: f32,
    next_token: u64,
    visible: Vec<(u64, JobKey)>,
}

impl AppState {
    pub(crate) fn open_other_jobs(&mut self) {
        self.tab_pointer_lost(self.tabs.active);
        self.tabs.worker_details = false;
        self.tabs.other_jobs.get_or_insert_with(Default::default);
        self.poll_workers();
    }

    pub(crate) fn choose_other_job(&mut self, token: u64) {
        if self.tabs.worker_details {
            return;
        }
        let Some(page) = &self.tabs.other_jobs else { return };
        if let Some((_, key)) = page.visible.iter().find(|(id, _)| *id == token) {
            let (dir, job) = key.clone();
            self.open_other_job(&job, &dir);
        }
    }

    pub(crate) fn wheel_other_jobs(&mut self, dy: f32) {
        use mdshared_ui::host::WHEEL_LINE;
        let Some(list) = &mut self.tabs.other_jobs else { return };
        let delta = list.wheel_remainder + dy;
        list.wheel_remainder = delta % WHEEL_LINE;
        let pages = (delta.abs() / WHEEL_LINE) as usize;
        list.turn(delta < 0., pages);
    }

    pub(crate) fn page_other_jobs(&mut self, next: bool) {
        if let Some(list) = &mut self.tabs.other_jobs {
            list.wheel_remainder = 0.;
            list.turn(next, 1);
        }
    }
}

impl OtherJobs {
    fn turn(&mut self, next: bool, pages: usize) {
        if pages == 0 || self.per_page == 0 {
            return;
        }
        let rows = self.per_page.saturating_mul(pages);
        self.first = if next {
            let last = self.total.saturating_sub(1) / self.per_page * self.per_page;
            self.first.saturating_add(rows).min(last)
        } else {
            self.first.saturating_sub(rows)
        };
    }
}

/// Native rows can point at an exact folder. A row that only knows an ID
/// cannot open either job when two folders use it, so keep both accessible.
fn other_jobs<'a>(jobs: &'a [Job], chat: Option<&Tab>, reachable: impl Fn(&Path) -> bool) -> Vec<&'a Job> {
    let mut rows: HashMap<&str, (Option<&Path>, usize)> = HashMap::new();
    if let Some(tab) = chat {
        if let Some(native) = &tab.opencode_chat {
            for run in native.agent_workers() {
                rows.entry(&run.job).or_insert((run.state.as_ref().map(|job| job.dir.as_path()), 0));
            }
        } else if let Some(pane) = &tab.pane {
            for task in &pane.model.mcp_tasks {
                if super::chat::side::worker_job(task) {
                    rows.insert(&task.job, (None, 0));
                }
            }
        }
    }
    for job in jobs {
        if let Some((_, count)) = rows.get_mut(job.id.as_str())
            && reachable(&job.dir)
        {
            *count += 1;
        }
    }
    jobs.iter()
        .filter(|job| match rows.get(job.id.as_str()) {
            None => true,
            Some((Some(dir), _)) => !same_dir(&job.dir, dir) || !reachable(&job.dir),
            Some((None, count)) => *count != 1 || !reachable(&job.dir),
        })
        .collect()
}

pub(super) fn link(p: &mut Painter, pal: &Palette, r: Rect, hot: bool) {
    draw_dialog_button(p, pal, r, "Other jobs ›", false, hot, false);
}

pub(crate) fn draw(st: &mut AppState, p: &mut Painter, area: Rect) {
    let pal = *st.pal();
    let chat = st.tabs.active.and_then(|id| st.tabs.get(id));
    let jobs = other_jobs(st.workers.inventory(), chat, |dir| st.workers.reachable_from_chat(dir));
    let back = if chat.is_some() { "‹ Back" } else { "‹ Sessions" };
    let Some(page) = &mut st.tabs.other_jobs else { return };
    let clip = p.clip(area);
    let left = area.x + 12.;
    let width = (area.w - 24.).max(0.);
    let mut button = |p: &mut Painter, r: Rect, label: &str, target| {
        draw_dialog_button(p, &pal, r, label, false, st.hover == Some(target), st.pressed == Some(target));
        st.hits.push((r, target));
    };
    button(p, Rect::new(left, area.y + 6., 104., 30.), back, Target::WorkerBack);
    p.text(Face::Semibold, 16., left + 118., area.y + 21., "Agents › Other jobs", pal.text, (width - 118.).max(0.));
    let body = area.y + 46.;
    let row_h = 58.;
    page.per_page = (((area.h - 90.) / row_h) as usize).max(1);
    page.total = jobs.len();
    page.first = page.first.min(page.total.saturating_sub(1)) / page.per_page * page.per_page;
    let end = (page.first + page.per_page).min(page.total);
    let old = std::mem::take(&mut page.visible);
    if jobs.is_empty() {
        let message = if st.workers.error.is_some() {
            "Could not read worker jobs."
        } else if !st.workers.scanned {
            "Looking for jobs…"
        } else {
            "No other jobs."
        };
        p.text(Face::Ui, 14., left, body + 24., message, pal.muted, width);
    } else if page.total > page.per_page {
        let y = area.bottom() - 38.;
        if page.first > 0 {
            button(p, Rect::new(left, y, 98., 30.), "Previous", Target::OtherJobsPage(false));
        }
        if end < page.total {
            button(p, Rect::new(area.right() - 110., y, 98., 30.), "Next", Target::OtherJobsPage(true));
        }
        let range = format!("{}–{end} of {}", page.first + 1, page.total);
        p.text(Face::Ui, 12., left + 110., y + 15., &range, pal.muted, (width - 220.).max(0.));
    }
    for (i, job) in jobs[page.first..end].iter().enumerate() {
        let key = (job.dir.clone(), job.id.clone());
        // A rescan can move a different job under a held press.
        let token = match old.get(i) {
            Some((token, previous)) if *previous == key => *token,
            _ => {
                page.next_token += 1;
                page.next_token
            }
        };
        page.visible.push((token, key));
        let target = Target::OtherJob(token);
        let r = Rect::new(left, body + i as f32 * row_h, width, row_h - 4.);
        let hot = st.hover == Some(target);
        p.rbox(r, 5., if hot { pal.hover } else { pal.pane });
        let text = r.x + 110.;
        let room = (r.w - 122.).max(0.);
        p.text(
            Face::Semibold,
            12.,
            r.x + 10.,
            r.cy(),
            job.state_word(),
            if job.live() { pal.accent } else { pal.muted },
            96.,
        );
        p.text(Face::Semibold, 14., text, r.y + 16., job.name(), if hot { pal.accent } else { pal.text }, room);
        let detail = format!("{} · {}", job.id, job.dir.display());
        p.text(Face::Ui, 12., text, r.y + 37., &detail, pal.muted, room);
        st.hits.push((r, target));
    }
    p.restore(clip);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::chat::side::tests::mcp_task;
    use claude_switch_core::transcript::McpStatus;
    use mdshared_text::bitmap::Bitmap;
    use mdshared_ui::gfx::Gfx;

    #[test]
    fn other_jobs_turns_one_page_per_accumulated_wheel_notch() {
        use mdshared_ui::host::WHEEL_LINE;
        let mut app = AppState::new(crate::source::Source::Demo, None, Default::default());
        app.tabs.other_jobs = Some(OtherJobs { per_page: 3, total: 17, ..Default::default() });
        let first = |app: &AppState| app.tabs.other_jobs.as_ref().unwrap().first;
        for _ in 0..3 {
            app.wheel_other_jobs(-WHEEL_LINE / 4.);
            assert_eq!(first(&app), 0);
        }
        app.wheel_other_jobs(-WHEEL_LINE / 2.);
        assert_eq!(first(&app), 3);
        app.wheel_other_jobs(-WHEEL_LINE * 0.75);
        assert_eq!(first(&app), 6);
        app.wheel_other_jobs(WHEEL_LINE / 2.);
        app.wheel_other_jobs(-WHEEL_LINE / 2.);
        assert_eq!(first(&app), 6);
        app.wheel_other_jobs(WHEEL_LINE);
        assert_eq!(first(&app), 3);
        app.wheel_other_jobs(-WHEEL_LINE * 2.);
        assert_eq!(first(&app), 9);
    }

    #[test]
    fn other_jobs_excludes_only_jobs_that_a_chat_can_open() {
        let mut app = AppState::new(crate::source::Source::Demo, None, Default::default());
        let demo = crate::demo::Transcript::new_chat().unwrap();
        let mut pane = app.new_session_pane(crate::view::model::Source::File(demo.path().into()), demo.cwd().into());
        let mut task = mcp_task(4, "kjob", McpStatus::Running, None);
        task.name = "workers/run".into();
        pane.model.mcp_tasks = vec![task];
        let id = app.tabs.open(
            crate::tabs::NewTab { label: "Chat".into(), color: [0; 3], session: None, account: None },
            crate::term::Term::empty((70, 24)),
        );
        app.tabs.get_mut(id).unwrap().pane = Some(pane);
        let make = |id: &str, dir: &str| {
            Job::parse(id, serde_json::json!({"id": id}).to_string().as_bytes(), Path::new(dir), 1).unwrap()
        };
        let jobs = [make("job_4", "a"), make("job_5", "a"), make("job_4", "b")];
        let unique = other_jobs(&jobs[..2], app.tabs.shown(), |_| true);
        let elsewhere = other_jobs(&jobs[..2], app.tabs.shown(), |dir| dir != Path::new("a"));
        assert_eq!(elsewhere.len(), 2, "a row cannot open the job in another session’s private folder");
        assert_eq!(unique.len(), 1);
        assert_eq!(unique[0].id, "job_5");
        assert_eq!(other_jobs(&jobs, app.tabs.shown(), |_| true).len(), 3, "ambiguous rows cannot open either job");
        let mixed = other_jobs(&jobs, app.tabs.shown(), |dir| dir == Path::new("a"));
        assert_eq!(mixed.len(), 2, "the chat can still open the unique local match");
        assert_eq!(mixed[1].dir, Path::new("b"));
        assert_eq!(other_jobs(&jobs, None, |_| true).len(), 3);
    }

    #[test]
    fn other_jobs_pages_and_opens_the_exact_folder_then_returns_to_the_list() {
        let mut app = AppState::new(crate::source::Source::Demo, None, Default::default());
        app.workers = crate::worker_details::WorkerDetails::demo();
        app.open_other_jobs();
        let start = std::time::Instant::now();
        while !app.workers.scanned {
            assert!(start.elapsed().as_secs() < 10);
            std::thread::sleep(std::time::Duration::from_millis(10));
            app.take_workers();
        }
        let mut bmp = Bitmap::new(700, 220);
        let mut gfx = Gfx::new();
        let mut paint = |app: &mut AppState| {
            app.hits.clear();
            draw(app, &mut Painter::new(&mut bmp, &mut gfx, 1.), Rect::new(0., 0., 700., 220.));
            app.hits
                .iter()
                .find_map(|(_, t)| match t {
                    Target::OtherJob(token) => Some(*token),
                    _ => None,
                })
                .unwrap()
        };
        let first = paint(&mut app);
        assert_eq!(app.tabs.other_jobs.as_ref().unwrap().visible[0].1.1, "job_k3x_5-lint");
        app.page_other_jobs(true);
        let next = paint(&mut app);
        app.choose_other_job(first);
        assert!(!app.tabs.worker_details, "a stale click cannot open another row");
        let expected = app.tabs.other_jobs.as_ref().unwrap().visible[0].1.clone();
        app.choose_other_job(next);
        assert!(app.tabs.worker_details);
        assert_eq!(app.workers.selected.as_ref(), Some(&expected.1));
        assert_eq!(app.workers.selected_dir.as_ref(), Some(&expected.0));
        app.workers_activate(Target::WorkerBack);
        assert!(!app.tabs.worker_details);
        assert!(app.tabs.workers_shown());
        assert_eq!(paint(&mut app), next);
    }
}
