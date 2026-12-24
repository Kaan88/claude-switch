# Gemini 4 Carbon high, #211 OpenCode removal, 8685aa35, 2026-12-23


### Check on `terminal-tabs.json` with old OpenCode rows

A `terminal-tabs.json` (and any secondary-window recovery side file) containing old `"kind": "opencode"` rows (`"mode": "chat"`, `"mode": "terminal"`, `"parkedChat"`, or plain `"kind": "opencode"`) still parses and loads without dropping or corrupting any `"kind": "native"`, `"kind": "new"`, or Claude session rows:

- `decode_with` in [resume_tabs.rs](bins/claude-switch/src/resume_tabs.rs#L884-L1007) decodes each old OpenCode shape into `Entry` (`row.opencode == true`, `row.native.is_none()`) alongside `"kind": "native"` (`native_of` at [resume_tabs.rs](bins/claude-switch/src/resume_tabs.rs#L1012-L1061)) and Claude rows.
- `offer_loaded` in [resume_tabs.rs](bins/claude-switch/src/resume_tabs.rs#L1844-L1930) (and multi-window takeover via `inherit_tab_restore` -> `carry_baseline` at [resume_tabs.rs](bins/claude-switch/src/resume_tabs.rs#L2055-L2096)) separates `Entry::retired` rows into `self.restore.retired` via `self.restore.retire(pending)` while keeping all native and Claude tabs in `restore.pending` / `restore.deferred`.
- `config.json` also preserves `"openCodeChat"` and `"showOpenCodeSessions"` across saves ([config.rs](crates/core/src/config.rs#L378-L379), [config.rs](crates/core/src/config.rs#L667-L668)), so concurrent old and new Switch windows do not clobber each other's config keys.

The one data-loss fault in `terminal-tabs.json` persistence affects **pictures on native tabs** (and pictures rescued from retired OpenCode drafts into native tabs), detailed in **Finding 1** below.

---

### Findings

#### 1. `BLOCKER` — `PROVED`
**Pictures in native agent tab drafts and unsent messages are never staged to disk on save, are deleted by picture cleanup, and restore as `"Missing"`**

- **Where:** [resume_tabs_pictures.rs](bins/claude-switch/src/resume_tabs_pictures.rs#L34-L55), interacting with `encode_with` in [resume_tabs.rs](bins/claude-switch/src/resume_tabs.rs#L1068-L1135), `disk::load` / `disk::write` in [resume_tabs_disk.rs](bins/claude-switch/src/resume_tabs_disk.rs#L61-L66) and [resume_tabs_disk.rs](bins/claude-switch/src/resume_tabs_disk.rs#L133-L151), and `open_retired_drafts` in [resume_tabs_retired.rs](bins/claude-switch/src/resume_tabs_retired.rs#L138-L159).
- **Code:**
  - [resume_tabs_pictures.rs](bins/claude-switch/src/resume_tabs_pictures.rs#L34-L55):
    ```rust
    fn visit<E>(rows: &mut [Value], mut picture: impl FnMut(&mut Value) -> Result<(), E>) -> Result<(), E> {
        for row in rows.iter_mut().filter(|r| r["kind"] == "opencode") {
            let chat = if row["mode"] == "terminal" {
                let Some(parked) = row.get_mut("parkedChat") else { continue };
                parked
            } else {
                row
            };
            if let Some(files) = chat.get_mut("draftFiles").and_then(Value::as_array_mut) {
                for file in files {
                    picture(file)?;
                }
            }
            for msg in chat.get_mut("unsent").and_then(Value::as_array_mut).into_iter().flatten() {
                if let Some(files) = msg.get_mut("files").and_then(Value::as_array_mut) {
                    for file in files {
                        picture(file)?;
                    }
                }
            }
        }
        Ok(())
    }
    ```
  - [resume_tabs.rs](bins/claude-switch/src/resume_tabs.rs#L1092-L1131): `encode_with` serializes native tabs as `"kind": "native"` and calls `write_chat(&mut obj, chat, files)`, writing `"draftFiles": [{"pictureSha256": hash, "mime": ...}]` and `"unsent"[i]["files"]`.
  - [resume_tabs_disk.rs](bins/claude-switch/src/resume_tabs_disk.rs#L61-L65) and [resume_tabs_disk.rs](bins/claude-switch/src/resume_tabs_disk.rs#L133-L151):
    ```rust
    pub(super) fn load(file: &Path) -> io::Result<(String, super::pictures::Files)> {
        let text = expand(file, raw(file)?)?;
        validate(&text)?;
        let pictures = super::pictures::restore(file, &text)?;
        Ok((text, pictures))
    }
    ...
        let keep = super::pictures::stage(file, text, pictures)?;
        ...
        super::pictures::cleanup(file, &keep);
    ```
- **Exact sequence:**
  1. A user pastes or attaches an image into a native agent tab's message box, queues/holds an unsent native prompt with an image, or clicks `"Open the text in native agent tabs"` (`open_retired_drafts` in [resume_tabs_retired.rs](bins/claude-switch/src/resume_tabs_retired.rs#L138-L159)) on a retired OpenCode draft that had an image.
  2. On autosave (`tabs_plan` / `side_plan` in [resume_tabs_autosave.rs](bins/claude-switch/src/resume_tabs_autosave.rs#L739-L761)), send checkpoint (`checkpoint_opencode`), or clean exit / update restart (`save_tab_restore` -> `commit_tab_rows` in [resume_tabs.rs](bins/claude-switch/src/resume_tabs.rs#L2035-L2042)), `encode_with` writes `"kind": "native"` with `"pictureSha256"` references and populates the in-memory `pictures::Files` map.
  3. `disk::write` calls `pictures::stage(file, text, pictures)`, which runs `check` -> `visit`. Because `visit` filters `r["kind"] == "opencode"`, every `"kind": "native"` row is skipped:
     - `keep` contains none of the native tab's picture digests, so **no** `terminal-tabs.json.picture-<sha256>` sidecar file is written to disk (and the `MAX_FILE` / `MAX_TOTAL` size bounds in `check` at [resume_tabs_pictures.rs](bins/claude-switch/src/resume_tabs_pictures.rs#L96-L108) are bypassed for native tabs).
     - `disk::write` then runs `pictures::cleanup(file, &keep)`, which deletes every `.picture-<sha256>` file on disk not referenced by a remaining `"kind": "opencode"` row — including deleting the existing `.picture-<sha256>` file of a retired OpenCode draft as soon as `open_retired_drafts` moves it into a native tab and drops `restore.retired`.
  4. On the next start or update restart, `disk::load` -> `pictures::restore` runs `visit` again, skips `"kind": "native"`, and passes an empty `Files` map to `decode_with` -> `native_of` -> `read_chat` -> `pictures::resolve` ([resume_tabs_pictures.rs](bins/claude-switch/src/resume_tabs_pictures.rs#L72-L92)). `resolve` fails to find the digest, drops the pictures, and sets `prompt.unavailable = true`, restoring a broken `"Missing"` attachment chip (`"Remove or repaste the picture Chat couldn’t prepare."`).
  5. Existing tests missed this because `save_and_restore_all_native_rows` ([resume_tabs.rs](bins/claude-switch/src/resume_tabs.rs#L841-L854)) passes the in-memory `pictures::Files` map directly from `encode_with` to `decode_with` without going through `disk::write` / `disk::load`, while `resume_tabs_pictures::tests::plan` only tested `Entry::opencode_chat` and `Entry::opencode`.
- **How likely:** Certain (100%) whenever Switch closes, crashes, or restarts for an update while any native agent tab has an attached picture in its draft or unsent queue.
- **Smallest fix:** In `visit` at [resume_tabs_pictures.rs](bins/claude-switch/src/resume_tabs_pictures.rs#L35-L40), visit `"native"` rows alongside `"opencode"` rows:
  ```rust
  for row in rows.iter_mut().filter(|r| matches!(r["kind"].as_str(), Some("native" | "opencode"))) {
      let chat = if row["kind"] == "opencode" && row["mode"] == "terminal" {
  ```
  and add a `disk::write` + `disk::load` round-trip test for `Entry::native` with draft and unsent pictures.

---

#### 2. `SHOULD FIX` — `PROVED`
**`"Review unfinished work…"` (`REVIEW_OPENCODE`) was removed from `tab_menu` without being added to `native_tab_menu_items`, making retained native question/rejection drafts unrecoverable and permanently blocking Switch update restarts until the tab is closed**

- **Where:** [tabcontrols.rs](bins/claude-switch/src/tabcontrols.rs#L31), [tabcontrols.rs](bins/claude-switch/src/tabcontrols.rs#L148-L153), [tabcontrols.rs](bins/claude-switch/src/tabcontrols.rs#L242), [native_chat_tab.rs](bins/claude-switch/src/native_chat_tab.rs#L4416-L4456), [opencode_chat_tab.rs](bins/claude-switch/src/opencode_chat_tab.rs#L389-L484), and [switch_update.rs](bins/claude-switch/src/switch_update.rs#L463-L479).
- **Code:**
  - [tabcontrols.rs](bins/claude-switch/src/tabcontrols.rs#L148-L153) and [tabcontrols.rs](bins/claude-switch/src/tabcontrols.rs#L242):
    ```rust
    pub fn tab_menu(&mut self, id: u64, anchor: Rect) {
        let Some(tab) = self.tabs.get(id) else { return };
        if tab.is_native() {
            let items = self.native_tab_menu_items(id);
            self.menu = Some((MenuKind::Tab(id), Menu::new(items, 0.0, 0.0, false).around(anchor)));
            return;
        }
    ...
            REVIEW_OPENCODE => self.review_opencode_work(id),
    ```
  - [opencode_chat_tab.rs](bins/claude-switch/src/opencode_chat_tab.rs#L389-L392) and [opencode_chat_tab.rs](bins/claude-switch/src/opencode_chat_tab.rs#L450-L459):
    ```rust
    pub(crate) fn can_review_work(&self) -> bool {
        let work = self.opencode_work();
        work.answers || (work.any() && self.opencode_chat.as_ref().is_some_and(|pane| !pane.attached()))
    }
    ...
        self.dialog = Some(Dialog::Confirm {
            title: "Unfinished native agent work".into(),
            text,
            ok: "Copy".into(),
            then: Pending::ReviewOpenCode {
                tab: id,
                answers: tab.opencode_work().answers,
                review: Box::new(crate::view::opencode::ReviewDraft::new(draft)),
            },
        });
    ```
  - [switch_update.rs](bins/claude-switch/src/switch_update.rs#L475-L478):
    ```rust
        let work = tab.opencode_work();
        if work.any() {
            return Some(format!("Tab \"{}\" has {}. {WHEN_DONE}", tab.title(), work.native_restart_summary()));
        }
    ```
- **Exact sequence:**
  1. In a native agent tab, a permission card (`Ask::Permission`) or `AskUserQuestion` form (`Ask::Form`) appears.
  2. The user types text into a rejection reason (`asks.reject_fields`) or form answer (`asks.drafts`), and then **any** of the following happens instead of submitting that text:
     - the user presses `Esc` or clicks `Reject` / `Dismiss` / `×` ([asks.rs](bins/claude-switch/src/view/opencode/asks.rs#L1229-L1237), [asks.rs](bins/claude-switch/src/view/opencode/asks.rs#L1930-L1934): bare reject and `FormCancel` do not call `queue_version`, so `sync_answers` never clears the field); **or**
     - the 5-minute card timer (`ANSWER_WITHIN`) expires (`Event::ToolResult` in [native_chat.rs](bins/claude-switch/src/native_chat.rs#L2307-L2320) drops the ask from `status.asks`); **or**
     - the user clicks `Stop` (`Event::Idle` in [native_chat.rs](bins/claude-switch/src/native_chat.rs#L2441-L2443) clears `status.asks`).
  3. When `OpenCodePane::drain` calls `self.asks.update_requests(&st.asks, &st.request_lists)` ([view/opencode/mod.rs](bins/claude-switch/src/view/opencode/mod.rs#L645)), `NativePort` never updates `status.request_lists`, so `Arc::ptr_eq(&self.lists, lists)` in [asks.rs](bins/claude-switch/src/view/opencode/asks.rs#L642) stays `true` and `drafts` / `reject_fields` remain populated after the card is gone. Consequently `asks.has_drafts()` is `true`, `tab.opencode_work().answers` is `true` ([tabs.rs](bins/claude-switch/src/tabs.rs#L304)), and `tab.can_review_work()` is `true` (this also holds if a native tab fails to prepare with `LinkState::Unsupported` while holding a draft).
  4. The PR repurposed `review_opencode_work`, `Pending::ReviewOpenCode`, and `"Discard answers…"` ([dialogs.rs](bins/claude-switch/src/dialogs.rs#L766)) for native tabs — renaming the dialog title to `"Unfinished native agent work"` — and kept `REVIEW_OPENCODE => self.review_opencode_work(id)` in `tab_menu_chosen`, **but** removed `Item::new(REVIEW_OPENCODE, "Review unfinished work…")` from `tab_menu` without adding it to `native_tab_menu_items` ([native_chat_tab.rs](bins/claude-switch/src/native_chat_tab.rs#L4416-L4456)). The only other entry point, `ACT_REVIEW_WORK` in [composer.rs](bins/claude-switch/src/view/opencode/composer.rs#L2889-L2893), only draws when `status.session_missing` is `true` (never set by `NativePort`).
  5. Result: the user cannot open `"Unfinished native agent work"` to copy an interrupted answer after a 5-minute timeout, cannot click `"Discard answers…"` to clear the hidden draft, and is blocked from `"Restart to update"` (`Tab "…" has unfinished answers or rejection reasons. Restart to update when it is done.`) with no card on screen and no menu item to clear it short of closing the tab.
- **How likely:** Moderately high in regular native-agent use whenever a user types part of a rejection reason or question answer and cancels, clicks `Stop`, or hits the 5-minute ask timeout.
- **Smallest fix:** In `native_tab_menu_items` at [native_chat_tab.rs](bins/claude-switch/src/native_chat_tab.rs#L4426), prepend the item when `can_review_work()` holds:
  ```rust
  if tab.is_some_and(crate::tabs::Tab::can_review_work) {
      items.insert(0, Item::new(crate::tabcontrols::REVIEW_OPENCODE, "Review unfinished work…"));
  }
  ```

---

#### 3. `MINOR` — `PROVED`
**`list::control_rects` still reserves `106–188 px` (+ `12 px` gap) for the removed `"Claude + OpenCode"` switch, truncating `"Group by: Project"` / `"Group by: Folder"` next to blank space at the default `440 px` list width**

- **Where:** [list.rs](bins/claude-switch/src/list.rs#L32-L43) and [list.rs](bins/claude-switch/src/list.rs#L228-L237) (default splitter width `Hold::A(440.0)` in [state.rs](bins/claude-switch/src/state.rs#L536)).
- **Code:**
  - [list.rs](bins/claude-switch/src/list.rs#L32-L43):
    ```rust
    fn control_rects(r: Rect) -> (Rect, Rect, Rect) {
        // Share the grouping line so the viewport and Page Up/Down distance
        // stay exactly as they were before adding the history switch.
        let archive = if r.w < 320.0 { 90.0 } else { 99.0 };
        let switch = if r.w >= 428.0 { 188.0 } else { 106.0 };
        let group = (r.w - 24.0 - archive - switch - 12.0).clamp(62.0, 148.0);
        (
            Rect::new(r.x + 12.0, r.y + 8.0, r.w - 24.0, 28.0),
            Rect::new(r.x + 12.0, r.y + 40.0, group, 28.0),
            Rect::new(r.right() - archive - 12.0, r.y + 40.0, archive, 28.0),
        )
    }
    ```
  - [list.rs](bins/claude-switch/src/list.rs#L229-L236):
    ```rust
                Mode::Projects => {
                    (if st.config.group_by_folder { "Group by: Folder" } else { "Group by: Project" }, false)
                }
                ...
            let label = if grouping.w < 125.0 { label.strip_prefix("Group by: ").unwrap_or(label) } else { label };
    ```
- **Exact sequence:**
  1. Open Switch at its default `440 px` sessions-pane width (or any width in `300..366` or `428..448`) and select `Projects` mode.
  2. `control_rects` subtracts `switch = 188.0` and `12.0` for the deleted `"Claude + OpenCode"` button, giving `group = (440.0 - 24.0 - 99.0 - 188.0 - 12.0).clamp(62.0, 148.0) = 117.0`.
  3. Because `117.0 < 125.0`, `controls` strips `"Group by: "` and draws `"Project"` / `"Folder"` beside `200 px` of empty bar.
- **How likely:** High — visible immediately in `Projects` mode at the default `440 px` pane width.
- **Smallest fix:** Drop `switch` from `control_rects` in [list.rs](bins/claude-switch/src/list.rs#L35-L37):
  ```rust
  let archive = if r.w < 320.0 { 90.0 } else { 99.0 };
  let group = (r.w - 24.0 - archive - 8.0).clamp(62.0, 148.0);
  ```

---

#### 4. `MINOR` — `PROVED`
**Deleting `opencode_chat_tab/integration_tests.rs` removed the only test covering `HostAction::Cut` / `complete_cut` (`composer_cut_waits_for_successful_clipboard_write`), which protects native tabs' message-box Cut safety**

- **Where:** Deleted `bins/claude-switch/src/opencode_chat_tab/integration_tests.rs:679-721`, which tested [opencode_chat_tab.rs](bins/claude-switch/src/opencode_chat_tab.rs#L900-L908) and `Composer::complete_cut` in [composer.rs](bins/claude-switch/src/view/opencode/composer.rs#L514-L527) (compare remaining host-action test in [opencode_chat_tab/tests.rs](bins/claude-switch/src/opencode_chat_tab/tests.rs#L257-L275)).
- **Code:**
  - [opencode_chat_tab.rs](bins/claude-switch/src/opencode_chat_tab.rs#L900-L908):
    ```rust
    HostAction::Cut(text) => {
        if !copy(&text) {
            self.toast("Could not cut: the clipboard did not take the text".into(), now);
        } else if let Some(pane) = self.tabs.get_mut(tab_id).and_then(|tab| tab.opencode_chat.as_mut())
            && pane.complete_cut(&text)
        {
            self.autosave_soon(now);
        }
    }
    ```
  - Deleted `bins/claude-switch/src/opencode_chat_tab/integration_tests.rs:679-721`:
    ```rust
    #[test]
    fn composer_cut_waits_for_successful_clipboard_write() {
        ...
        let cut = pane.key(now, &ctrl('x'));
        assert_eq!(cut.actions, [HostAction::Cut("saved prompt".into())]);
        assert_eq!(pane.draft().as_deref(), Some("saved prompt"));
        st.apply_opencode_actions_with(tab, now, cut.actions, |_| false, |_| unreachable!());
        let pane = st.tabs.get_mut(tab).unwrap().opencode_chat.as_ref().unwrap();
        assert_eq!(pane.draft().as_deref(), Some("saved prompt"));
        ...
    }
    ```
- **Exact sequence:**
  1. `composer_cut_waits_for_successful_clipboard_write` did not depend on `FakeServer` or `Hub`; it used a minimal `QuietPort` + `OpenCodePane` + `apply_opencode_actions_with` to verify that `Ctrl+X` in the shared composer does not erase the user's selected draft text when clipboard write fails, and deletes + schedules autosave only when the clipboard accepts the text.
  2. Deleting the whole `integration_tests.rs` file removed that test; `chat_tab_routes_focus_lost_press_drain_and_host_actions` in [opencode_chat_tab/tests.rs](bins/claude-switch/src/opencode_chat_tab/tests.rs#L257-L275) only covers `HostAction::Copy` and `HostAction::OpenLink`, leaving `HostAction::Cut` and `complete_cut` untested across the remaining test suite. (Similarly, `parse_unified_patch_with_limit` in [opencode_chat/session/tools.rs](bins/claude-switch/src/opencode_chat/session/tools.rs#L8-L63), still called by the native side panel's diff view in [diff_view.rs](bins/claude-switch/src/view/opencode/panel/diff_view.rs#L317), no longer has direct unit tests for multi-hunk headers, `\ No newline at end of file`, or truncation caps.)
- **How likely:** No runtime bug today (both production paths are intact), so regression risk on future edits only.
- **Smallest fix:** Restore `composer_cut_waits_for_successful_clipboard_write` into [opencode_chat_tab/tests.rs](bins/claude-switch/src/opencode_chat_tab/tests.rs#L541-L557) using the `Empty` `SessionPort` already defined there, and add a direct unit test for `parse_unified_patch_with_limit` in [opencode_chat/session/tools.rs](bins/claude-switch/src/opencode_chat/session/tools.rs).

---

### Verdict

**`merge after fixes`** — Fix **Finding 1** (`resume_tabs_pictures.rs` skipping `"kind": "native"` rows, losing native draft/unsent pictures across restarts and updates) and **Finding 2** (`native_tab_menu_items` omitting `REVIEW_OPENCODE`, leaving retained native ask answers unrecoverable and blocking Switch update restarts) before merging.

### What I did not read

- Binary assets and screenshots (`docs/screenshots/*.png`, binary test fixtures).
- Deleted OpenCode server/protocol files that have no remaining callers (`opencode_chat/{hub,link*,magic_context,fake_server}.rs`, `opencode_chat/session/{chat,reducer,listing,transcript,tests}.rs`, `list/opencode.rs`, `tools/opencode-record/*`) and deleted recorded `.jsonl` fixture transcripts under `crates/opencode/tests/fixtures/*` and `bins/claude-switch/tests/fixtures/opencode/*`.
- Unmodified internals of `crates/agent/src/*` and `crates/stream/src/*` (outside `crates/agent/examples/convert_opencode/main.rs` and `docs/NATIVE-AGENT.md`).
- Unchanged bodies of large files outside their diffs and call chains: [resume_tabs.rs](bins/claude-switch/src/resume_tabs.rs#L4001-L4149), [resume_tabs_autosave_tests.rs](bins/claude-switch/src/resume_tabs_autosave_tests.rs#L801-L2460), [dialogs/settings.rs](bins/claude-switch/src/dialogs/settings.rs#L1351-L1897), [dialogs/settings/pages.rs](bins/claude-switch/src/dialogs/settings/pages.rs#L801-L1432), [opencode_chat/types.rs](bins/claude-switch/src/opencode_chat/types.rs#L801-L1053), [session_panel.rs](bins/claude-switch/src/session_panel.rs#L601-L768), [view/opencode/mod.rs](bins/claude-switch/src/view/opencode/mod.rs#L801-L4517), [view/opencode/composer.rs](bins/claude-switch/src/view/opencode/composer.rs#L751-L2549), [view/opencode/asks/draw.rs](bins/claude-switch/src/view/opencode/asks/draw.rs#L801-L1218), [view/opencode/panel.rs](bins/claude-switch/src/view/opencode/panel.rs#L251-L1470), [view/opencode/slash.rs](bins/claude-switch/src/view/opencode/slash.rs#L401-L968), and unchanged portions of [native_chat_tab/tests.rs](bins/claude-switch/src/native_chat_tab/tests.rs).

