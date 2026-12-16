//! One on-demand project listing per pane. A second opening supersedes any unfinished
//! walk. Each page goes back through the hub so other chats and Stop can make progress.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{Chat, Effect, PendingCall, Request, RequestError};
use crate::opencode_chat::types::{SessionCheck, SessionList, SessionSummary, SessionTarget};

// Protect against a server that returns fresh cursors forever.
const MAX_PAGES: usize = 500;

const DISCONNECTED: &str = "Connect to OpenCode to list sessions";
const FAILED: &str = "Could not load sessions. Try /sessions again.";

#[derive(Default)]
pub(crate) struct Listing {
    request: u64,
    cursors: HashSet<String>,
    rows: HashMap<String, (SessionSummary, PathBuf)>,
}

impl Listing {
    pub(crate) fn append(&mut self, body: &Value, folder: &Path) -> Result<Option<String>, &'static str> {
        self.append_page(body, Some(folder))
    }

    pub(crate) fn append_page(&mut self, body: &Value, folder: Option<&Path>) -> Result<Option<String>, &'static str> {
        let data = body["data"].as_array().ok_or(FAILED)?;
        // Even the final non-empty page can have a next cursor.
        if data.is_empty() {
            return Ok(None);
        }
        for row in data {
            if !row["parentID"].is_null() || !row["time"]["archived"].is_null() {
                continue;
            }
            let Some(id) = row["id"].as_str().filter(|id| crate::opencode_chat_tab::valid_id(id)) else {
                continue;
            };
            let Some(dir) = row["location"]["directory"].as_str().filter(|s| !s.is_empty()) else { continue };
            if folder.is_some_and(|f| !same_folder(Path::new(dir), f))
                || (folder.is_none() && !Path::new(dir).is_absolute())
            {
                continue;
            }
            let updated = row["time"]["updated"].as_u64().or_else(|| row["time"]["created"].as_u64()).unwrap_or(0);
            // Only history feeds the calendar, which applies a local offset
            // to signed milliseconds. Ignore dates beyond the year 9999.
            if folder.is_none() && updated > 253_402_300_799_999 {
                continue;
            }
            if self.rows.get(id).is_some_and(|prev| prev.0.updated >= updated) {
                continue;
            }
            let title = row["title"]
                .as_str()
                .unwrap_or("")
                .trim()
                .chars()
                .take(512)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>();
            let title = if title.is_empty() { id.to_owned() } else { title };
            let project = row["projectID"].as_str().map(str::to_owned);
            self.rows
                .insert(id.to_owned(), (SessionSummary { id: id.to_owned(), title, updated, project }, dir.into()));
        }
        let next = body["cursor"]["next"].as_str().filter(|c| !c.is_empty());
        if let Some(cursor) = next
            && (self.cursors.len() >= MAX_PAGES || !self.cursors.insert(cursor.to_owned()))
        {
            return Err(FAILED);
        }
        Ok(next.map(str::to_owned))
    }
}

pub(crate) const WRONG_LOCATION: &str =
    "Cannot verify this session in this project. Choose a session from the refreshed list.";

pub(crate) fn in_folder(row: &Value, folder: &Path, project: Option<&str>) -> bool {
    row["location"]["directory"].as_str().is_some_and(|dir| !dir.is_empty() && same_folder(Path::new(dir), folder))
        && project.is_none_or(|id| row["projectID"].as_str() == Some(id))
}

pub(crate) fn same_folder(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        use claude_switch_core::sessions::folder_key;
        folder_key(left) == folder_key(right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

impl Listing {
    pub(crate) fn sorted(self) -> Vec<SessionSummary> {
        self.all().into_iter().map(|(s, _)| s).collect()
    }
    pub(crate) fn all(self) -> Vec<(SessionSummary, PathBuf)> {
        let mut rows: Vec<_> = self.rows.into_values().collect();
        rows.sort_unstable_by(|(a, _), (b, _)| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
        rows
    }
}

impl Chat {
    pub(super) fn check_session(&mut self, request: u64, session: String, effects: &mut Vec<Effect>) {
        self.checking = Some(request);
        self.session_check = None;
        if self.connected {
            self.call(
                effects,
                Request::Session { session: session.clone() },
                PendingCall::CheckSession { request, session },
            );
        } else {
            self.end_listing_on_disconnect();
        }
    }

    pub(super) fn session_checked(&mut self, request: u64, session: String, result: Result<Value, RequestError>) {
        if self.checking != Some(request) {
            return;
        }
        self.checking = None;
        let target = result
            .ok()
            .and_then(|body| {
                let row = self.sessions.as_ref()?.rows.as_ref().ok()?.iter().find(|r| r.id == session)?;
                let data = &body["data"];
                (super::session_revert(&body, &session).is_ok()
                    && in_folder(data, &self.folder, row.project.as_deref())
                    && data["parentID"].is_null()
                    && data["time"]["archived"].is_null())
                .then(|| SessionTarget { id: session, project: data["projectID"].as_str().map(str::to_owned) })
            })
            .ok_or(WRONG_LOCATION);
        self.session_check = Some(SessionCheck { request, target });
    }

    pub(super) fn list_sessions(&mut self, request: u64, effects: &mut Vec<Effect>) {
        self.checking = None;
        self.session_check = None;
        self.sessions = None;
        self.listing = Some(Listing { request, ..Listing::default() });
        if self.connected {
            self.request_page(request, None, effects);
        } else {
            self.end_listing_on_disconnect();
        }
    }

    pub(super) fn end_listing_on_disconnect(&mut self) {
        if let Some(request) = self.checking.take() {
            self.session_check = Some(SessionCheck { request, target: Err(DISCONNECTED) });
        }
        if let Some(listing) = self.listing.take() {
            self.sessions = Some(SessionList { request: listing.request, rows: Err(DISCONNECTED) });
        }
    }

    fn request_page(&mut self, request: u64, cursor: Option<String>, effects: &mut Vec<Effect>) {
        self.call(
            effects,
            Request::Sessions { folder: self.folder.clone(), cursor },
            PendingCall::Sessions { request },
        );
    }

    pub(super) fn session_page(
        &mut self,
        request: u64,
        result: Result<Value, RequestError>,
        effects: &mut Vec<Effect>,
    ) {
        let Some(mut listing) = self.listing.take_if(|l| l.request == request) else { return };
        let rows = match result.map_err(|_| FAILED).and_then(|body| listing.append(&body, &self.folder)) {
            Ok(Some(cursor)) => {
                self.listing = Some(listing);
                self.request_page(request, Some(cursor), effects);
                return;
            }
            Ok(None) => {
                let rows = listing.sorted();
                Ok(rows.into())
            }
            Err(message) => Err(message),
        };
        self.sessions = Some(SessionList { request, rows });
    }
}
