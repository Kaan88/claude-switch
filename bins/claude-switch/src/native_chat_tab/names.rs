//! A native chat's name between its session and the window: the session is told whether the user
//! named the chat, and the list shows the model's name as soon as the tab does.

use crate::state::AppState;

impl AppState {
    /// Tells each open native chat whether the user named it, so that its model is asked for no name.
    pub(crate) fn tell_native_names(&self) {
        for tab in &self.tabs.list {
            let (Some(native), Some(session)) = (&tab.native, self.native_session(tab.id)) else { continue };
            session.set_user_named(tab.rename.is_some() || self.marks.name(&native.session).is_some());
        }
    }

    /// Puts the name a chat got in its row at once. Whether the row changed.
    pub(crate) fn list_native_name(&mut self, id: &str, name: &str) -> bool {
        let Some(&i) = self.by_id.get(id) else { return false };
        // As the list reads it from the file, where it cuts a rename longer than any name of the model's.
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        if self.sessions[i].title == name || name.chars().count() > 200 {
            return false;
        }
        let old = std::mem::replace(&mut self.sessions[i].title, name.clone());
        self.native_names.insert(id.to_owned(), (old, name));
        self.rebuild_view();
        true
    }

    /// After a scan, which may have read a chat's file before its new name was in it: the old name
    /// is replaced again, and any other is the file's newer word.
    pub(crate) fn keep_native_names(&mut self) {
        self.native_names.retain(|id, (old, new)| {
            let Some(session) = self.by_id.get(id).map(|&i| &mut self.sessions[i]) else { return false };
            let stale = session.title == *old;
            if stale {
                session.title.clone_from(new);
            }
            stale
        });
    }
}
