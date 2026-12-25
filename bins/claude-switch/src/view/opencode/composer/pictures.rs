//! A dropped file is a snapshot too. Never ask the server to open a local path.
use super::{Composer, ComposerAction};
use crate::view::{
    Wake,
    chat::clipboard::{
        self, LoadingPicture, Thumbnail, budget,
        worker::{FULL, Lane, Task},
    },
    draft_pictures,
};
use claude_switch_core::transcript::Picture;
use mdshared_text::image::{self, Format};
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::theme::Palette;
use std::io::Read;
use std::path::{Path, PathBuf};

const BAD_FILE: &str = "Chat couldn’t read this picture. Choose a PNG, JPEG, WebP or GIF file.";
const LOADING: &str = "Wait for the pictures to finish loading.";
const FAILED: &str = "Remove or repaste the picture Chat couldn’t prepare.";

/// The confirmation owns the exact draft it previews. Only visible rows
/// hold thumbnail jobs, which are cancelled on scroll or dismissal.
pub(crate) struct ReviewDraft {
    pub draft: super::DraftText,
    visible: std::collections::HashMap<usize, Chip>,
}

impl Clone for ReviewDraft {
    fn clone(&self) -> Self {
        Self::new(self.draft.clone())
    }
}

impl std::fmt::Debug for ReviewDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReviewDraft").field("pictures", &self.draft.prompt.pictures.len()).finish()
    }
}

impl ReviewDraft {
    pub fn new(draft: super::DraftText) -> Self {
        Self { draft, visible: Default::default() }
    }

    const ROW: f32 = 48.;

    fn columns(width: f32) -> usize {
        (width / 72.).floor().max(1.) as usize
    }

    pub fn height(&self, width: f32) -> f32 {
        self.draft.prompt.pictures.len().div_ceil(Self::columns(width)) as f32 * Self::ROW
    }

    pub fn draw(&mut self, p: &mut Painter, pal: &Palette, area: Rect, scroll: f32, wake: Wake) {
        let columns = Self::columns(area.w);
        let pictures = &self.draft.prompt.pictures;
        let start = (scroll / Self::ROW).floor() as usize * columns;
        let end = (((scroll + area.h) / Self::ROW).ceil() as usize * columns).min(pictures.len());
        self.visible.retain(|i, _| (start..end).contains(i));
        for i in start..end {
            let chip = self.visible.entry(i).or_insert_with(|| Chip {
                returned: None,
                bytes: 0,
                charge: None,
                state: State::Restored(pictures[i].clone()),
            });
            let x = area.x + (i % columns) as f32 * 72.;
            let y = area.y + (i / columns) as f32 * Self::ROW - scroll;
            let _ = chip.poll(None);
            chip.draw(Some(wake.clone()), p, pal, Rect::new(x, y, 66., 42.));
        }
    }
}

pub(super) struct Chip {
    pub(super) returned: Option<std::sync::Arc<()>>,
    bytes: usize,
    charge: Option<budget::Charge<'static>>,
    state: State,
}

impl Chip {
    /// Whether it came back with the message or pictures that `group` stands for.
    pub(super) fn in_group(&self, group: &std::sync::Arc<()>) -> bool {
        self.returned.as_ref().is_some_and(|g| std::sync::Arc::ptr_eq(g, group))
    }
}

enum Classified {
    Picture(Picture, Thumbnail),
    File(PathBuf),
}

enum State {
    Clipboard(LoadingPicture),
    Classifying(PathBuf, Task<Classified>),
    Preparing(Task<(Picture, Thumbnail)>),
    Restored(Picture),
    Restoring(Picture, Task<Thumbnail>),
    Ready(Picture, Option<Thumbnail>),
    Unavailable,
    Failed,
}

fn preview(pic: &Picture) -> Result<Thumbnail, &'static str> {
    let data = pic.bytes().ok_or(BAD_FILE)?;
    if let Some((w, h)) = image::dimensions(data) {
        check_size(w, h)?;
    }
    let im = crate::view::pictures::decode_inline(data).map_err(|_| BAD_FILE)?;
    check_size(im.width, im.height)?;
    let im = im.scaled_to_fit(96, 96).ok_or(BAD_FILE)?;
    Ok(Thumbnail { rgba: im.rgba, w: im.width, h: im.height })
}

fn check_size(w: u32, h: u32) -> Result<(), &'static str> {
    if w.max(h) > clipboard::MAX_DIM {
        return Err(clipboard::PICTURE_DIMENSIONS);
    }
    if !clipboard::valid_dimensions(w, h) {
        return Err(clipboard::PICTURE_SIZE);
    }
    Ok(())
}

fn load_file(path: &Path, size: usize) -> Result<(Picture, Thumbnail), &'static str> {
    let file = std::fs::File::open(path).map_err(|_| BAD_FILE)?;
    let mut data = Vec::new();
    file.take(size as u64 + 1).read_to_end(&mut data).map_err(|_| BAD_FILE)?;
    if data.len() != size {
        return Err(BAD_FILE);
    }
    let mime = match image::sniff(&data) {
        Format::Png => "image/png",
        Format::Jpeg => "image/jpeg",
        Format::Gif => "image/gif",
        Format::WebP => "image/webp",
        _ => return Err(BAD_FILE),
    };
    let pic = Picture::inline(mime, data);
    let thumb = preview(&pic)?;
    Ok((pic, thumb))
}

fn classify_native_file(path: &Path) -> Result<Classified, &'static str> {
    let Ok(meta) = path.metadata() else {
        return Ok(Classified::File(path.to_path_buf()));
    };
    if !meta.is_file() {
        return Ok(Classified::File(path.to_path_buf()));
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return Ok(Classified::File(path.to_path_buf()));
    };
    let mut header = [0u8; 32];
    let Ok(n) = file.read(&mut header) else {
        return Ok(Classified::File(path.to_path_buf()));
    };
    if !matches!(image::sniff(&header[..n]), Format::Png | Format::Jpeg | Format::Gif | Format::WebP) {
        return Ok(Classified::File(path.to_path_buf()));
    }
    if meta.len() > clipboard::MAX_PICTURE_BYTES as u64 {
        return Err(clipboard::PICTURE_SIZE);
    }
    let (pic, thumb) = load_file(path, meta.len() as usize)?;
    Ok(Classified::Picture(pic, thumb))
}

impl Chip {
    pub(super) fn unavailable() -> Self {
        Self { returned: None, bytes: 0, charge: None, state: State::Unavailable }
    }

    pub(super) fn is_unavailable(&self) -> bool {
        matches!(self.state, State::Unavailable)
    }

    pub(super) fn is_failed(&self) -> bool {
        matches!(self.state, State::Failed)
    }

    pub(super) fn fail_if_pending(&mut self) -> bool {
        if self.picture().is_none() && !matches!(self.state, State::Unavailable | State::Failed) {
            self.state = State::Failed;
            self.bytes = 0;
            self.charge = None;
            return true;
        }
        false
    }

    pub(super) fn restored(pic: &Picture) -> Self {
        let bytes = pic.bytes().map_or(0, <[u8]>::len);
        Self {
            returned: None,
            bytes,
            charge: budget::DRAFT_PICTURES.reserve(bytes),
            state: State::Restored(pic.clone()),
        }
    }

    pub(super) fn picture(&self) -> Option<&Picture> {
        match &self.state {
            State::Ready(pic, _) | State::Restored(pic) | State::Restoring(pic, _) => Some(pic),
            _ => None,
        }
    }

    pub(super) fn draw(
        &mut self,
        wake: Option<Wake>,
        p: &mut mdshared_ui::gfx::Painter,
        pal: &mdshared_ui::theme::Palette,
        card: mdshared_ui::gfx::Rect,
    ) -> mdshared_ui::gfx::Rect {
        self.request_preview(wake);
        let (thumb, label) = match &self.state {
            State::Ready(_, thumb) => (thumb.as_ref(), "Picture"),
            State::Unavailable => (None, "Missing"),
            State::Failed => (None, "Failed"),
            _ => (None, "Loading…"),
        };
        draft_pictures::draw(p, pal, card, thumb, label)
    }

    fn request_preview(&mut self, wake: Option<Wake>) {
        // Returning a queued prompt or switching tabs never waits for decoding.
        if let State::Restored(pic) = &self.state {
            let image = pic.clone();
            self.state = match Task::start(Lane::Preview, wake, move || preview(&image)) {
                Ok(task) => State::Restoring(pic.clone(), task),
                Err(FULL) => return, // Retry on the next visible paint.
                Err(_) => State::Ready(pic.clone(), None),
            };
        }
    }

    pub(super) fn classifying_path(&self) -> Option<&Path> {
        match &self.state {
            State::Classifying(path, _) => Some(path.as_path()),
            _ => None,
        }
    }

    pub(super) fn poll(&mut self, wake: Option<Wake>) -> Result<bool, &'static str> {
        self.poll_with_file(wake, None).map(|(changed, _)| changed)
    }

    fn poll_with_file(
        &mut self,
        wake: Option<Wake>,
        room: Option<usize>,
    ) -> Result<(bool, Option<PathBuf>), &'static str> {
        let (pic, thumb) = match &self.state {
            State::Restoring(pic, task) => {
                let Some(result) = task.take() else { return Ok((false, None)) };
                self.state = State::Ready(pic.clone(), result.ok());
                return Ok((true, None));
            }
            State::Clipboard(loading) => {
                let Some(result) = loading.task.take() else { return Ok((false, None)) };
                let picture = result?;
                self.state = State::Preparing(Task::start(Lane::Preview, wake, move || {
                    let data = picture.to_png().ok_or(FAILED)?;
                    Ok((Picture::inline("image/png", data), picture.thumbnail.ok_or(FAILED)?))
                })?);
                return Ok((true, None));
            }
            State::Classifying(_, task) => {
                let Some(result) = task.take() else { return Ok((false, None)) };
                match result? {
                    Classified::File(path) => return Ok((true, Some(path))),
                    Classified::Picture(pic, thumb) => (pic, thumb),
                }
            }
            State::Preparing(task) => {
                let Some(result) = task.take() else { return Ok((false, None)) };
                result?
            }
            _ => return Ok((false, None)),
        };
        let bytes = pic.bytes().unwrap().len();
        if let Some(room) = room
            && bytes > room
        {
            return Err(clipboard::DRAFT_SIZE);
        }
        self.bytes = bytes;
        if self.charge.is_none() {
            self.charge = Some(budget::DRAFT_PICTURES.reserve(self.bytes).ok_or(budget::APP_SIZE)?);
        }
        self.state = State::Ready(pic, Some(thumb));
        Ok((true, None))
    }
}

/// Takes what the workers found out about `pictures`: a dropped file that is no picture moves to
/// `files`, and one that cannot be used fails, with the reason. The box's own draft and those set
/// aside go through here alike.
pub(super) fn collect(
    pictures: &mut Vec<Chip>,
    files: &mut Vec<PathBuf>,
    wake: Option<&Wake>,
) -> (bool, Option<&'static str>) {
    let (mut changed, mut failed) = (false, None);
    let mut i = 0;
    while i < pictures.len() {
        let room = matches!(pictures[i].state, State::Classifying(..)).then(|| {
            let used: usize = pictures.iter().enumerate().filter(|&(j, _)| j != i).map(|(_, p)| p.bytes).sum();
            clipboard::MAX_DRAFT_BYTES.saturating_sub(used)
        });
        match pictures[i].poll_with_file(wake.cloned(), room) {
            Ok((ready, Some(file))) => {
                pictures.remove(i);
                if !files.contains(&file) {
                    files.push(file);
                }
                changed |= ready;
            }
            Ok((ready, None)) => {
                changed |= ready;
                i += 1;
            }
            Err(error) => {
                pictures[i].state = State::Failed;
                pictures[i].bytes = 0;
                pictures[i].charge = None;
                failed = Some(error);
                changed = true;
                i += 1;
            }
        }
    }
    (changed, failed)
}

impl Composer {
    fn append_chip(&mut self, chip: Chip) {
        self.end_recall();
        self.pictures.push(chip);
        self.cards.invalidate();
        self.last_page();
        self.limit_notice = None;
    }

    pub(super) fn remove_picture(&mut self, i: usize) -> ComposerAction {
        if i < self.pictures.len() {
            self.end_recall();
            self.pictures.remove(i);
            self.cards.invalidate();
            self.limit_notice = None;
        }
        ComposerAction::Redraw
    }

    pub(super) fn remove_file(&mut self, i: usize) -> ComposerAction {
        if i < self.attached_files.len() {
            self.end_recall();
            self.attached_files.remove(i);
            self.cards.invalidate();
            self.limit_notice = None;
        }
        ComposerAction::Redraw
    }

    pub(in crate::view::opencode) fn attach_files(&mut self, files: &[PathBuf]) {
        let mut left_out = 0;
        let mut why = "";
        for path in files {
            if self.native {
                // Keep all filesystem metadata/open/header sniffing off the UI thread.
                if crate::view::attach::paths(std::slice::from_ref(path)).is_empty() {
                    (left_out, why) = (left_out + 1, "A file path could not be attached.");
                    continue;
                }
                if self.attached_files.contains(path)
                    || self.pictures.iter().any(|p| p.classifying_path() == Some(path.as_path()))
                {
                    continue;
                }
                let cloned = path.clone();
                match Task::start(Lane::Preview, self.wake.clone(), move || classify_native_file(&cloned)) {
                    Ok(task) => self.append_chip(Chip {
                        returned: None,
                        bytes: 0,
                        charge: None,
                        state: State::Classifying(path.clone(), task),
                    }),
                    Err(error) => (left_out, why) = (left_out + 1, error),
                }
                continue;
            }
            let add = || {
                let room = clipboard::draft_room(self.pictures.iter().map(|p| p.bytes))?;
                let meta = path.metadata().map_err(|_| BAD_FILE)?;
                if !meta.is_file() {
                    return Err(BAD_FILE);
                }
                if meta.len() > clipboard::MAX_PICTURE_BYTES as u64 {
                    return Err(clipboard::PICTURE_SIZE);
                }
                let bytes = meta.len() as usize;
                if bytes > room {
                    return Err(clipboard::DRAFT_SIZE);
                }
                let charge = budget::DRAFT_PICTURES.reserve(bytes).ok_or(budget::APP_SIZE)?;
                let path = path.clone();
                let task = Task::start(Lane::Preview, self.wake.clone(), move || load_file(&path, bytes))?;
                Ok(Chip { returned: None, bytes, charge: Some(charge), state: State::Preparing(task) })
            };
            match add() {
                Ok(chip) => self.append_chip(chip),
                Err(error) => {
                    self.set_notice(error);
                    break;
                }
            }
        }
        // Said once all are through: attaching the next file clears the notice.
        match left_out {
            0 => {}
            1 => self.set_notice(format!("One file was left out. {why}")),
            n => self.set_notice(format!("{n} files were left out. {why}")),
        }
    }

    pub(in crate::view::opencode) fn paste_picture(&mut self, only: bool) -> ComposerAction {
        let wake = self.wake.clone();
        self.read_picture(only, |room| clipboard::read_picture(room, wake))
    }

    fn read_picture(
        &mut self,
        only: bool,
        read: impl FnOnce(usize) -> Result<Option<LoadingPicture>, &'static str>,
    ) -> ComposerAction {
        match draft_pictures::read(self.pictures.iter().map(|p| p.bytes), only, read, |p| p.bytes) {
            Ok(Some(loading)) => self.append_chip(Chip {
                returned: None,
                bytes: loading.bytes,
                charge: None,
                state: State::Clipboard(loading),
            }),
            Ok(None) => (),
            Err(error) => self.set_notice(error),
        }
        ComposerAction::Redraw
    }

    #[cfg(test)]
    pub(in crate::view::opencode) fn add_controlled_picture_for_test(
        &mut self,
        bytes: usize,
        task: Task<clipboard::Picture>,
    ) {
        self.append_chip(Chip {
            returned: None,
            bytes,
            charge: None,
            state: State::Clipboard(LoadingPicture { bytes, task }),
        });
    }

    pub(in crate::view::opencode) fn collect_pictures(&mut self) -> bool {
        let mut changed = self.recall.collect_saved_pictures(self.wake.as_ref());
        let (own, error) = collect(&mut self.pictures, &mut self.attached_files, self.wake.as_ref());
        changed |= own;
        if let Some(error) = error {
            self.limit_notice = Some(error.into());
        }
        if changed {
            if self.limit_notice() == Some(LOADING) && self.picture_issue().is_none() {
                self.limit_notice = None;
            }
            self.cards.invalidate();
        }
        changed
    }

    pub(in crate::view::opencode) fn unsaved_pictures(&self) -> bool {
        self.pictures.iter().any(|p| p.picture().is_none() && !matches!(p.state, State::Unavailable | State::Failed))
            || self.recall.has_unsaved_pictures()
    }

    /// Marks any still-loading picture tasks as failed with `reason` so opening cannot hang if a
    /// clipboard/image worker never settles (B3b). Returns `true` when any pending picture failed.
    pub(in crate::view::opencode) fn fail_pending_pictures(&mut self, reason: &str) -> bool {
        let mut changed = false;
        for chip in &mut self.pictures {
            if chip.picture().is_none() && !matches!(chip.state, State::Unavailable | State::Failed) {
                chip.state = State::Failed;
                chip.bytes = 0;
                chip.charge = None;
                changed = true;
            }
        }
        if self.recall.fail_pending_pictures() {
            changed = true;
        }
        if changed {
            self.limit_notice = Some(reason.into());
            self.cards.invalidate();
        }
        changed
    }

    #[cfg(test)]
    pub(in crate::view::opencode) fn inject_pending_picture(
        &mut self,
        bytes: usize,
    ) -> std::sync::mpsc::Sender<Result<Picture, &'static str>> {
        let (tx, rx) = std::sync::mpsc::channel::<Result<Picture, &'static str>>();
        let task = Task::start(Lane::Preview, self.wake.clone(), move || {
            let pic = rx.recv().map_err(|_| FAILED)??;
            Ok((pic, Thumbnail { rgba: vec![255, 0, 0, 255], w: 1, h: 1 }))
        })
        .expect("start test picture task");
        self.append_chip(Chip { returned: None, bytes, charge: None, state: State::Preparing(task) });
        tx
    }

    pub(in crate::view::opencode) fn picture_issue(&self) -> Option<&'static str> {
        if self.pictures.iter().any(|p| matches!(p.state, State::Failed | State::Unavailable)) {
            return Some(FAILED);
        }
        if self.unsaved_pictures() {
            return Some(LOADING);
        }
        if self.pictures.len() > clipboard::MAX_PICTURES {
            return Some(clipboard::DRAFT_COUNT);
        }
        if self.pictures.iter().map(|p| p.bytes).sum::<usize>() > clipboard::MAX_DRAFT_BYTES {
            return Some(clipboard::DRAFT_SIZE);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode_chat::types::{LinkState, ModelInfo, ModelRef, PromptText, Status};
    use std::time::{Duration, Instant};

    fn paste(c: &mut Composer, pic: clipboard::Picture) {
        let (tx, task) = Task::controlled();
        let bytes = pic.bytes();
        c.read_picture(false, |_| Ok(Some(LoadingPicture { bytes, task })));
        assert!(c.picture_issue().is_some());
        tx.send(Ok(pic)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while c.picture_issue().is_some() {
            c.collect_pictures();
            assert!(Instant::now() < deadline, "{:?}", c.limit_notice());
            std::thread::yield_now();
        }
    }

    #[test]
    fn failed_picture_is_not_unsaved_and_handover_bar_stays_visible_with_staged_undo() {
        use crate::opencode_chat::panels::{Child, ChildState};
        use crate::opencode_chat::types::RevertInfo;
        use crate::view::opencode::composer::{ACT_REDO, NATIVE, state_infobar};

        let mut c = Composer::new(Default::default());
        let (tx, task) = Task::controlled();
        c.read_picture(false, |_| Ok(Some(LoadingPicture { bytes: 128, task })));
        assert!(c.unsaved_pictures(), "in-flight clipboard picture is unsaved");
        tx.send(Err("Bad image")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !c.collect_pictures() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(!c.unsaved_pictures(), "a failed picture must not stay unsaved or block a finished handover");
        assert_eq!(c.picture_issue(), Some(FAILED));

        let mut status = Status {
            link: LinkState::Ready { version: "native".into() },
            revert: Some(RevertInfo {
                message_id: "m1".into(),
                part_id: None,
                snapshot: None,
                hidden_messages: 1,
                files: Vec::new(),
            }),
            native_handover_waiting: true,
            ..Default::default()
        };
        let bar = state_infobar(&status, true).expect("infobar must show");
        assert_eq!(bar.title(), "Handover waiting");
        assert!(bar.actions().iter().any(|a| a.id == ACT_REDO && a.label == "Redo"));
        assert!(
            bar.actions().iter().any(|a| a.id == NATIVE + crate::native_chat::CANCEL_HANDOVER),
            "Cancel handover must stay visible while undo is staged: {:?}",
            bar.actions()
        );
        std::sync::Arc::make_mut(&mut status.panels.children).push(Child {
            id: "c1".into(),
            parent: "p1".into(),
            workflow_managed: false,
            name: "general-purpose".into(),
            title: "worker".into(),
            model: None,
            state: ChildState::Running,
            started: 0,
            ended: None,
            call: String::new(),
            work: Default::default(),
        });
        let bar = state_infobar(&status, true).expect("infobar with active child");
        assert!(
            bar.actions().iter().any(|a| a.id == NATIVE + crate::native_chat::STOP_HANDOVER_CHILDREN),
            "Stop subagents must also stay visible while undo is staged: {:?}",
            bar.actions()
        );
    }

    #[test]
    fn restored_chip_retries_after_preview_queue_fills() {
        let pic = Picture::inline("image/png", clipboard::Picture::sample_png(100).to_png().unwrap());
        let mut chip = Chip::restored(&pic);
        clipboard::worker::REJECT_NEXT_PREVIEW.set(true);
        chip.request_preview(None);
        assert!(matches!(chip.state, State::Restored(_)));
        chip.request_preview(None);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !chip.poll(None).unwrap() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(matches!(chip.state, State::Ready(_, Some(_))));
    }

    #[test]
    fn whitespace_before_a_slash_command_does_not_bypass_picture_guard() {
        let status = Status { link: LinkState::Ready { version: "2.5.1".into() }, ..Default::default() };
        for command in [" /undo", "  /compact "] {
            let mut c = Composer::new(command.into());
            let picture = Picture::inline("image/png", clipboard::Picture::sample_png(100).to_png().unwrap());
            c.append_chip(Chip::restored(&picture));
            let before = c.prompt();
            assert_eq!(c.try_send(&status, 0), ComposerAction::Redraw);
            assert_eq!(c.limit_notice(), Some("Remove attachments before running a slash command."));
            assert_eq!(c.prompt(), before);
        }
    }

    #[test]
    fn clipboard_pictures_send_only_to_image_models_and_restore_without_text() {
        let mut c = Composer::new(Default::default());
        paste(&mut c, clipboard::Picture::sample_dib());
        paste(&mut c, clipboard::Picture::sample_png(200));
        let prompt = c.prompt();
        assert_eq!(prompt.pictures.len(), 2);
        let pic = &prompt.pictures[0];
        assert_eq!(crate::view::pictures::decode(pic.bytes().unwrap(), 96).unwrap().pixel(0, 0), Some([3, 2, 1, 255]));
        let draft = crate::resume_tabs::round_trip_opencode_draft(c.saved_draft().as_ref().clone());
        c = Composer::new(draft);
        assert_eq!(c.prompt(), prompt);
        let mut status = Status {
            link: LinkState::Ready { version: "2.5.1".into() },
            model: Some(ModelRef { provider: "stub".into(), id: "a".into(), variant: None }),
            models: vec![ModelInfo {
                provider: "stub".into(),
                id: "a".into(),
                name: "A".into(),
                variants: vec![],
                hidden_alias: false,
                note: None,
                default_variant: None,
                images: Some(false),
            }],
            ..Status::default()
        };
        assert_eq!(c.try_send(&status, 0), ComposerAction::Redraw);
        assert!(c.limit_notice().unwrap().contains("can’t take pictures"));
        assert_eq!(c.prompt(), prompt);
        status.models[0].images = None;
        assert_eq!(
            c.try_send(&status, 0),
            ComposerAction::Send { prompt: prompt.clone(), cleanup: super::super::DraftCleanup::FullDraft }
        );
        status.models[0].images = Some(true);
        assert_eq!(
            c.try_send(&status, 0),
            ComposerAction::Send { prompt: prompt.clone(), cleanup: super::super::DraftCleanup::FullDraft }
        );
        status.models.clear();
        status.model = None;
        assert_eq!(
            c.try_send(&status, 0),
            ComposerAction::Send { prompt: prompt.clone(), cleanup: super::super::DraftCleanup::FullDraft }
        );
        c.clear_draft();
        assert!(c.put_back(&prompt));
        c.remove_picture(1);
        assert_eq!(c.prompt().pictures.as_ref(), std::slice::from_ref(pic));
        c.remove_picture(0);
        assert!(c.prompt().is_empty());
    }

    #[test]
    fn clipboard_limits_and_failed_preparation_protect_the_caption() {
        let mut c = Composer::new("caption".into());
        let (_, task) = Task::controlled();
        c.read_picture(false, |room| Ok(Some(LoadingPicture { bytes: room + 1, task })));
        assert_eq!(c.limit_notice(), Some(clipboard::DRAFT_SIZE));
        let prompt = PromptText {
            pictures: vec![
                Picture::inline("image/png", clipboard::Picture::sample_png(100).to_png().unwrap());
                clipboard::MAX_PICTURES
            ]
            .into(),
            ..Default::default()
        };
        c.put_back(&prompt);
        c.read_picture(false, |_| panic!("no room"));
        assert_eq!(c.limit_notice(), Some(clipboard::DRAFT_COUNT));
        c.remove_picture(0);
        let (tx, task) = Task::controlled();
        c.read_picture(false, |_| Ok(Some(LoadingPicture { bytes: 44, task })));
        tx.send(Err("bad picture")).unwrap();
        c.collect_pictures();
        assert_eq!(c.picture_issue(), Some(FAILED));
        assert_eq!(c.text(), "caption");
    }
}
