//! What the web app knows: open chats (each with its `ene desktop-agent`),
//! the sessions on disk, projects, preferences and scheduled tasks. Pages
//! read it with `/api/state` and `/api/chat/:id` and follow changes on the
//! event stream (`/api/events`), so a reload or a second tab picks up where
//! the first left off.
//!
//! Every chat event carries the chat's `seq`; a page that fetched a chat's
//! snapshot (which has the `seq` it was taken at) skips older events.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ene_desktop::agent::{Agent, AgentEvent};
use ene_desktop::sessions::{self, Entry, SessionSummary};
use ene_desktop::store::{self, Project, ScheduledTask, Store};
use ene_desktop::{expand_path, headless, settings};
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::render;

/// A piece of a conversation.
#[derive(Debug, Clone)]
pub enum Item {
    User(String),
    Assistant {
        text: String,
        /// The rendered HTML and whether it was rendered while streaming.
        html: Option<(String, bool)>,
    },
    Thinking(String),
    Tool {
        name: String,
        input: String,
        output: Option<String>,
        is_error: bool,
    },
    Notice(String),
    Error(String),
}

impl Item {
    fn assistant(text: String) -> Self {
        Self::Assistant { text, html: None }
    }
}

/// Tokens a chat's requests used since it was opened here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Usage {
    /// Read by the model, without what came from the provider's cache.
    input: u64,
    cached: u64,
    output: u64,
}

pub struct Chat {
    pub id: u64,
    cwd: PathBuf,
    session_path: Option<PathBuf>,
    title: String,
    items: Vec<Item>,
    agent: Option<Agent>,
    busy: bool,
    /// The model chosen in the picker; `None` uses ene's default.
    model: Option<String>,
    /// The model the agent reported.
    active_model: Option<String>,
    /// A permission request or question waiting for the user.
    pending: Option<Value>,
    context: Option<(u64, Option<u64>)>,
    usage: Usage,
    /// Nothing is saved; the chat is gone when it is closed.
    incognito: bool,
    /// Typed prompts to keep when the agent next gets a prompt (set by an
    /// edit, sent as `rewind`).
    rewind: Option<usize>,
    /// Background shells and monitors the agent has running: (id, command).
    background: Vec<(String, String)>,
    /// How far the local model has read the prompt (done, total tokens).
    progress: Option<(u64, u64)>,
    /// The user named the chat: the first message does not.
    custom_title: bool,
    seq: u64,
}

impl Chat {
    fn new(id: u64, cwd: PathBuf) -> Self {
        Self {
            id,
            cwd,
            session_path: None,
            title: "New chat".to_string(),
            items: Vec::new(),
            agent: None,
            busy: false,
            model: None,
            active_model: None,
            pending: None,
            context: None,
            usage: Usage::default(),
            incognito: false,
            rewind: None,
            background: Vec::new(),
            progress: None,
            custom_title: false,
            seq: 0,
        }
    }

    fn from_session(id: u64, summary: &SessionSummary) -> Self {
        let mut chat = Self::new(id, summary.workspace.clone());
        chat.session_path = Some(summary.path.clone());
        chat.title.clone_from(&summary.title);
        chat.active_model.clone_from(&summary.model);
        chat.items = sessions::load_entries(&summary.path)
            .into_iter()
            .map(|entry| match entry {
                Entry::User(text) => Item::User(text),
                Entry::Assistant(text) => Item::assistant(text),
                Entry::Thinking(text) => Item::Thinking(text),
                Entry::Tool {
                    name,
                    input,
                    output,
                    is_error,
                } => Item::Tool {
                    name,
                    input,
                    output,
                    is_error,
                },
                Entry::Notice(text) => Item::Notice(text),
            })
            .collect();
        chat
    }

    fn untouched(&self) -> bool {
        self.session_path.is_none() && self.items.is_empty() && self.agent.is_none()
    }

    fn last_prompt(&self) -> Option<String> {
        self.items.iter().rev().find_map(|item| match item {
            Item::User(text) => Some(text.clone()),
            _ => None,
        })
    }

    fn spawn_agent(&mut self) -> Result<(), String> {
        if self.agent.is_some() {
            return Ok(());
        }
        Agent::spawn(
            self.id,
            &self.cwd,
            self.session_path.as_deref(),
            self.model.as_deref(),
            self.incognito,
        )
        .map(|agent| self.agent = Some(agent))
        .map_err(|error| format!("Could not start ene: {error}"))
    }

    /// The item as the page shows it; assistant HTML is rendered on demand
    /// and kept until the text changes.
    fn item_json(&mut self, index: usize) -> Value {
        let streaming = self.busy && index + 1 == self.items.len();
        let cwd = self.cwd.clone();
        let Some(item) = self.items.get_mut(index) else {
            return Value::Null;
        };
        match item {
            Item::User(text) => json!({"kind": "user", "text": text}),
            Item::Assistant { text, html } => {
                let fresh = match html {
                    Some((html, was_streaming)) if *was_streaming == streaming => html.clone(),
                    _ => {
                        let rendered = render::markdown(text, &cwd, streaming);
                        *html = Some((rendered.clone(), streaming));
                        rendered
                    }
                };
                json!({"kind": "assistant", "text": text, "html": fresh})
            }
            Item::Thinking(text) => json!({"kind": "thinking", "text": text}),
            Item::Tool {
                name,
                input,
                output,
                is_error,
            } => json!({
                "kind": "tool",
                "name": name,
                "summary": sessions::tool_summary(name, input),
                "input": input,
                "output": output,
                "is_error": is_error,
            }),
            Item::Notice(text) => json!({"kind": "notice", "text": text}),
            Item::Error(text) => json!({"kind": "error", "text": text}),
        }
    }

    fn meta(&self, store: &Store) -> Value {
        json!({
            "id": self.id,
            "title": self.title,
            "cwd": self.cwd,
            "cwd_short": sessions::short_path(&self.cwd),
            "project": store.project_for(&self.cwd).map(|project| project.name.clone()),
            "session_path": self.session_path,
            "busy": self.busy,
            "model": self.model,
            "active_model": self.active_model,
            "pending": self.pending,
            "context": self.context.map(|(tokens, window)| json!({"tokens": tokens, "window": window})),
            "usage": (self.usage != Usage::default()).then(|| json!({
                "input": self.usage.input,
                "cached": self.usage.cached,
                "output": self.usage.output,
            })),
            "incognito": self.incognito,
            "background": self.background.iter().map(|(id, command)| json!({"id": id, "command": command})).collect::<Vec<_>>(),
            "progress": self.progress.map(|(done, total)| json!({"done": done, "total": total})),
            "custom_title": self.custom_title,
            "folder_locked": self.session_path.is_some() || self.agent.is_some(),
            "running": self.agent.is_some(),
            "len": self.items.len(),
            "seq": self.seq,
        })
    }
}

pub struct Web {
    pub store: Store,
    sessions: Vec<SessionSummary>,
    chats: BTreeMap<u64, Chat>,
    next_chat: u64,
    default_model: Option<String>,
    models: Vec<String>,
    /// Every model ene can reach (`ene __list-models`), once listed.
    listed_models: Vec<String>,
    pub scanning: bool,
    started_ms: u64,
    /// The chat each scheduled task last ran in (by name and schedule).
    task_chats: BTreeMap<(String, String), u64>,
    /// Streaming items to send on the next flush: (chat, index).
    dirty: BTreeSet<(u64, usize)>,
    /// A fingerprint of what `/api/state` would say about sessions.
    sessions_mark: u64,
    events: broadcast::Sender<String>,
}

/// Agents taken out of closed chats: dropping one waits for it to finish,
/// so that happens off the lock (see [`drop_agents`]).
pub type Retired = Vec<Agent>;

/// Ends agents on a blocking thread.
pub fn drop_agents(agents: Retired) {
    if agents.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        for mut agent in agents {
            agent.shutdown();
            // Dropping waits (up to a few seconds) and kills a lingering one.
            drop(agent);
        }
    });
}

impl Web {
    pub fn new(events: broadcast::Sender<String>) -> Self {
        let store = Store::load();
        let (default_model, models) = store::model_choices();
        let mut web = Self {
            store,
            sessions: Vec::new(),
            chats: BTreeMap::new(),
            next_chat: 1,
            default_model,
            models,
            listed_models: Vec::new(),
            scanning: false,
            started_ms: sessions::now_ms(),
            task_chats: BTreeMap::new(),
            dirty: BTreeSet::new(),
            sessions_mark: 0,
            events,
        };
        web.refresh_sessions();
        web
    }

    // ----- events -------------------------------------------------------

    fn emit(&self, value: &Value) {
        // No page listening is fine.
        let _ = self.events.send(value.to_string());
    }

    /// Tells pages to fetch `/api/state` again.
    pub fn emit_state(&self) {
        self.emit(&json!({"t": "state"}));
    }

    pub fn notice(&self, text: impl Into<String>, ok: bool) {
        self.emit(&json!({"t": "notice", "text": text.into(), "ok": ok}));
    }

    fn emit_meta(&mut self, id: u64) {
        let Some(chat) = self.chats.get_mut(&id) else {
            return;
        };
        chat.seq += 1;
        let meta = chat.meta(&self.store);
        self.emit(&json!({"t": "chat", "id": id, "seq": meta["seq"], "meta": meta}));
    }

    fn emit_item(&mut self, id: u64, index: usize) {
        self.dirty.remove(&(id, index));
        let Some(chat) = self.chats.get_mut(&id) else {
            return;
        };
        if index >= chat.items.len() {
            return;
        }
        chat.seq += 1;
        let item = chat.item_json(index);
        let event = json!({"t": "item", "id": id, "seq": chat.seq, "index": index, "len": chat.items.len(), "item": item});
        self.emit(&event);
    }

    /// Sends the last item and the chat's state.
    fn emit_last(&mut self, id: u64) {
        if let Some(len) = self.chats.get(&id).map(|chat| chat.items.len()) {
            if len > 0 {
                self.emit_item(id, len - 1);
            }
        }
        self.emit_meta(id);
    }

    fn emit_truncate(&mut self, id: u64) {
        let Some(chat) = self.chats.get_mut(&id) else {
            return;
        };
        chat.seq += 1;
        let event = json!({"t": "truncate", "id": id, "seq": chat.seq, "len": chat.items.len()});
        self.dirty.retain(|(chat, _)| *chat != id);
        self.emit(&event);
    }

    /// Sends the streaming items that changed since the last flush.
    pub fn flush(&mut self) {
        for (id, index) in std::mem::take(&mut self.dirty) {
            self.emit_item(id, index);
        }
    }

    fn notify(&self, id: u64, title: &str, body: &str) {
        self.emit(&json!({"t": "notify", "id": id, "title": title, "body": body}));
    }

    // ----- what pages read ----------------------------------------------

    pub fn state_json(&self) -> Value {
        let open: BTreeMap<&PathBuf, &Chat> = self
            .chats
            .values()
            .filter_map(|chat| chat.session_path.as_ref().map(|path| (path, chat)))
            .collect();
        let now = sessions::now_ms();
        let sessions: Vec<Value> = self
            .sessions
            .iter()
            .map(|session| {
                let chat = open.get(&session.path);
                json!({
                    "path": session.path,
                    "workspace": session.workspace,
                    "workspace_short": sessions::short_path(&session.workspace),
                    "title": session.title,
                    "model": session.model,
                    "updated_ms": session.updated_ms,
                    "when": sessions::relative_time(session.updated_ms, now),
                    "app": self.store.app_sessions.contains(&session.path),
                    "chat": chat.map(|chat| chat.id),
                    "busy": chat.is_some_and(|chat| chat.busy),
                })
            })
            .collect();
        let projects: Vec<Value> = self
            .store
            .projects
            .iter()
            .enumerate()
            .map(|(index, project)| {
                let members: Vec<usize> = self
                    .sessions
                    .iter()
                    .enumerate()
                    .filter(|(_, session)| session.workspace.starts_with(&project.path))
                    .map(|(position, _)| position)
                    .collect();
                json!({
                    "index": index,
                    "name": project.name,
                    "path": project.path,
                    "path_short": sessions::short_path(&project.path),
                    "sessions": members,
                })
            })
            .collect();
        let chats: Vec<Value> = self
            .chats
            .values()
            .map(|chat| chat.meta(&self.store))
            .collect();
        json!({
            "prefs": {
                "light_theme": self.store.light_theme,
                "sidebar_hidden": self.store.sidebar_hidden,
                "notify_done": self.store.notify_done,
                "show_thinking": self.store.show_thinking,
                "text_size": self.store.text_size,
                "run_when_closed": self.store.run_when_closed,
                "default_cwd": self.store.new_chat_folder(),
                "default_cwd_short": sessions::short_path(&self.store.new_chat_folder()),
            },
            "home": sessions::home_dir(),
            "projects": projects,
            "sessions": sessions,
            "chats": chats,
            "models": self.models,
            "default_model": self.default_model,
            "scanning": self.scanning,
        })
    }

    pub fn chat_json(&mut self, id: u64) -> Option<Value> {
        let store = &self.store;
        let chat = self.chats.get_mut(&id)?;
        let meta = chat.meta(store);
        let items: Vec<Value> = (0..chat.items.len())
            .map(|index| chat.item_json(index))
            .collect();
        Some(json!({"meta": meta, "items": items}))
    }

    // ----- sessions and models ------------------------------------------

    /// Reads the sessions on disk again; tells pages when the list changed.
    pub fn refresh_sessions(&mut self) {
        self.sessions = sessions::list_sessions(&self.store.workspaces);
        for session in &mut self.sessions {
            if let Some(title) = self.store.titles.get(&session.path) {
                session.title.clone_from(title);
            }
        }
        let mark = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            for session in &self.sessions {
                (&session.path, &session.title, session.updated_ms).hash(&mut hasher);
            }
            hasher.finish()
        };
        if mark != self.sessions_mark {
            self.sessions_mark = mark;
            self.emit_state();
        }
    }

    /// Local models and aliases again (cheap); tells pages when they changed.
    pub fn refresh_models(&mut self) {
        let (default_model, base) = store::model_choices();
        let models = store::merge_model_choices(base, self.listed_models.clone());
        if models != self.models || default_model != self.default_model {
            self.models = models;
            self.default_model = default_model;
            self.emit_state();
        }
    }

    pub fn set_listed_models(&mut self, listed: Vec<String>) {
        self.listed_models = listed;
        self.refresh_models();
    }

    pub fn add_scanned(&mut self, found: BTreeSet<PathBuf>) {
        self.scanning = false;
        let before = self.store.workspaces.len();
        self.store.workspaces.extend(found);
        self.store.scanned_home = true;
        self.store.save();
        let added = self.store.workspaces.len() - before;
        self.notice(
            if added == 0 {
                "No new session folders found.".to_string()
            } else {
                format!("Found sessions in {added} more folder(s).")
            },
            true,
        );
        self.refresh_sessions();
        self.emit_state();
    }

    // ----- chats --------------------------------------------------------

    /// A new chat in `cwd` (an untouched one is reused); its id.
    pub fn new_chat(&mut self, cwd: Option<PathBuf>, incognito: bool) -> u64 {
        let cwd = cwd
            .filter(|path| path.is_dir())
            .unwrap_or_else(|| self.store.new_chat_folder());
        // Only one in the same folder: another page or editor window may be
        // showing it, and its first message must not run elsewhere.
        let reusable = self
            .chats
            .values()
            .find(|chat| chat.untouched() && !chat.busy && chat.cwd == cwd)
            .map(|chat| chat.id);
        let id = reusable.unwrap_or_else(|| {
            let id = self.next_chat;
            self.next_chat += 1;
            id
        });
        let mut chat = Chat::new(id, cwd);
        chat.incognito = incognito;
        if incognito {
            chat.title = "Incognito chat".to_string();
        }
        if let Some(old) = self.chats.insert(id, chat) {
            // Keep `seq` growing so pages drop the old chat's late events.
            if let Some(chat) = self.chats.get_mut(&id) {
                chat.seq = old.seq;
            }
        }
        self.emit_meta(id);
        self.emit_state();
        id
    }

    /// The chat showing session `path`, opened from disk if need be.
    pub fn open_session(&mut self, path: &Path) -> Option<u64> {
        if let Some(chat) = self
            .chats
            .values()
            .find(|chat| chat.session_path.as_deref() == Some(path))
        {
            return Some(chat.id);
        }
        let summary = self.sessions.iter().find(|s| s.path == path)?.clone();
        let id = self.next_chat;
        self.next_chat += 1;
        self.chats.insert(id, Chat::from_session(id, &summary));
        self.emit_state();
        Some(id)
    }

    /// Closes a chat (its agent ends); the session file stays.
    pub fn close_chat(&mut self, id: u64) -> Retired {
        let retired = self
            .chats
            .remove(&id)
            .and_then(|chat| chat.agent)
            .into_iter()
            .collect();
        self.dirty.retain(|(chat, _)| *chat != id);
        self.emit(&json!({"t": "closed", "id": id}));
        self.emit_state();
        retired
    }

    /// Sends `text` in a chat, starting its agent first if needed. With
    /// `edit`, the user message at that index and everything after it are
    /// replaced.
    pub fn send(&mut self, id: u64, text: &str, edit: Option<usize>) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Nothing to send.".to_string());
        }
        let chat = self.chats.get_mut(&id).ok_or("No such chat.")?;
        if let Some(index) = edit {
            if chat.busy {
                return Err("Wait for the reply to finish (or stop it) before editing.".to_string());
            }
            if !matches!(chat.items.get(index), Some(Item::User(_))) {
                return Err("That message can no longer be edited.".to_string());
            }
            let kept = chat.items[..index]
                .iter()
                .filter(|item| matches!(item, Item::User(_)))
                .count();
            chat.items.truncate(index);
            chat.rewind = Some(kept);
            self.emit_truncate(id);
        }
        self.start_turn(id, text)
    }

    fn start_turn(&mut self, id: u64, text: &str) -> Result<(), String> {
        let Some(chat) = self.chats.get_mut(&id) else {
            return Err("No such chat.".to_string());
        };
        // `/btw` and `/fallback` are answered by the agent without a turn.
        let setting = text.starts_with("/fallback");
        let side_question = text.starts_with("/btw ") || setting;
        if setting {
            if let Err(error) = chat.spawn_agent() {
                chat.items.push(Item::Error(error.clone()));
                self.emit_last(id);
                return Err(error);
            }
        }
        if chat.busy || side_question {
            // While the agent works a message is queued for its next step,
            // and a `/btw` side question is answered at once.
            let Some(agent) = chat.agent.as_mut() else {
                if side_question {
                    chat.items.push(Item::Notice(
                        "/btw needs a conversation first: send a message, then ask.".to_string(),
                    ));
                    self.emit_last(id);
                    return Ok(());
                }
                return Err("The agent is not running.".to_string());
            };
            agent.prompt(text);
            chat.items.push(if setting {
                Item::Notice(text.to_string())
            } else if side_question {
                Item::Notice(format!("{text} (side question)"))
            } else {
                Item::User(text.to_string())
            });
            self.emit_last(id);
            return Ok(());
        }
        if let Err(error) = chat.spawn_agent() {
            chat.items.push(Item::Error(error.clone()));
            self.emit_last(id);
            return Err(error);
        }
        if chat.session_path.is_none()
            && chat.items.is_empty()
            && !chat.incognito
            && !chat.custom_title
        {
            chat.title = sessions::clean_prompt(text)
                .split_whitespace()
                .take(10)
                .collect::<Vec<_>>()
                .join(" ");
        }
        chat.items.push(Item::User(text.to_string()));
        chat.busy = true;
        if let Some(agent) = chat.agent.as_mut() {
            if let Some(kept) = chat.rewind.take() {
                agent.rewind(kept);
            }
            agent.prompt(text);
        }
        let cwd = chat.cwd.clone();
        let incognito = chat.incognito;
        if !incognito
            && (self.store.workspaces.insert(cwd.clone())
                || self.store.last_cwd.as_ref() != Some(&cwd))
        {
            self.store.last_cwd = Some(cwd);
            self.store.save();
        }
        self.emit_last(id);
        Ok(())
    }

    pub fn retry(&mut self, id: u64) -> Result<(), String> {
        let text = self
            .chats
            .get(&id)
            .and_then(Chat::last_prompt)
            .ok_or("Nothing to retry.")?;
        self.start_turn(id, &text)
    }

    pub fn stop(&mut self, id: u64) {
        if let Some(agent) = self.chats.get_mut(&id).and_then(|chat| chat.agent.as_mut()) {
            agent.cancel();
        }
    }

    pub fn stop_background(&mut self, id: u64, job: Option<&str>) {
        if let Some(agent) = self.chats.get_mut(&id).and_then(|chat| chat.agent.as_mut()) {
            agent.stop_background(job);
        }
    }

    /// Answers a permission request: `allow`, `always` or `deny`.
    pub fn decide(&mut self, id: u64, request: u64, decision: &str) -> Result<(), String> {
        if !matches!(decision, "allow" | "always" | "deny") {
            return Err("Unknown decision.".to_string());
        }
        let chat = self.chats.get_mut(&id).ok_or("No such chat.")?;
        let waiting = chat.pending.as_ref().and_then(|pending| {
            (pending["kind"] == "permission").then(|| pending["id"].as_u64().unwrap_or_default())
        });
        if waiting != Some(request) {
            return Err("That request was already answered.".to_string());
        }
        chat.pending = None;
        if let Some(agent) = chat.agent.as_mut() {
            agent.permission(request, decision);
        }
        self.emit_meta(id);
        Ok(())
    }

    pub fn answer(&mut self, id: u64, request: u64, text: &str) -> Result<(), String> {
        let chat = self.chats.get_mut(&id).ok_or("No such chat.")?;
        let waiting = chat.pending.as_ref().and_then(|pending| {
            (pending["kind"] == "question").then(|| pending["id"].as_u64().unwrap_or_default())
        });
        if waiting != Some(request) {
            return Err("That question was already answered.".to_string());
        }
        chat.pending = None;
        if let Some(agent) = chat.agent.as_mut() {
            agent.answer(request, text);
        }
        self.emit_meta(id);
        Ok(())
    }

    pub fn set_model(&mut self, id: u64, choice: &str) -> Result<(), String> {
        let model = store::model_id(choice);
        if model.is_empty() {
            return Err("Choose a model.".to_string());
        }
        let chat = self.chats.get_mut(&id).ok_or("No such chat.")?;
        if let Some(agent) = chat.agent.as_mut() {
            agent.set_model(&model);
        }
        chat.model = Some(model.clone());
        // The agent saves it as the default, as `/model` does.
        self.default_model = Some(model);
        self.emit_meta(id);
        Ok(())
    }

    pub fn set_cwd(&mut self, id: u64, folder: &str) -> Result<(), String> {
        let folder = expand_path(folder.trim());
        if !folder.is_dir() {
            return Err(format!("{} is not a folder.", folder.display()));
        }
        let chat = self.chats.get_mut(&id).ok_or("No such chat.")?;
        if chat.session_path.is_some() || chat.agent.is_some() {
            return Err("A chat that has started keeps its folder.".to_string());
        }
        chat.cwd.clone_from(&folder);
        self.store.last_cwd = Some(folder);
        self.store.save();
        self.emit_meta(id);
        Ok(())
    }

    pub fn rename_chat(&mut self, id: u64, title: &str) -> Result<(), String> {
        let title = title.trim().to_string();
        if title.is_empty() {
            return Err("Give the chat a name.".to_string());
        }
        let chat = self.chats.get_mut(&id).ok_or("No such chat.")?;
        chat.title.clone_from(&title);
        chat.custom_title = true;
        // A new chat keeps the name until it is saved ("ready").
        if let Some(path) = chat.session_path.clone() {
            self.save_title(path, title);
        }
        self.emit_meta(id);
        Ok(())
    }

    pub fn rename_session(&mut self, path: &Path, title: &str) -> Result<(), String> {
        let title = title.trim().to_string();
        if title.is_empty() {
            return Err("Give the chat a name.".to_string());
        }
        let ids: Vec<u64> = self
            .chats
            .values_mut()
            .filter(|chat| chat.session_path.as_deref() == Some(path))
            .map(|chat| {
                chat.title.clone_from(&title);
                chat.custom_title = true;
                chat.id
            })
            .collect();
        self.save_title(path.to_path_buf(), title);
        for id in ids {
            self.emit_meta(id);
        }
        Ok(())
    }

    fn save_title(&mut self, path: PathBuf, title: String) {
        self.store.titles.insert(path, title);
        self.store.save();
        self.refresh_sessions();
        self.emit_state();
    }

    /// Closes open chats on these sessions and deletes the files.
    pub fn delete_sessions(&mut self, paths: &[PathBuf]) -> Retired {
        let mut retired = Vec::new();
        let mut failed = 0;
        for path in paths {
            // Only sessions the app lists: never an arbitrary file.
            if !self.sessions.iter().any(|session| &session.path == path) {
                failed += 1;
                continue;
            }
            // Close the chat first so its agent does not save it again.
            let open: Vec<u64> = self
                .chats
                .values()
                .filter(|chat| chat.session_path.as_ref() == Some(path))
                .map(|chat| chat.id)
                .collect();
            for id in open {
                retired.extend(self.close_chat(id));
            }
            self.store.titles.remove(path);
            self.store.app_sessions.remove(path);
            if sessions::delete_session(path).is_err() {
                failed += 1;
            }
        }
        self.store.save();
        self.refresh_sessions();
        self.emit_state();
        self.notice(
            match (paths.len(), failed) {
                (1, 0) => "Deleted 1 chat.".to_string(),
                (count, 0) => format!("Deleted {count} chats."),
                (_, failed) => format!("Could not delete {failed} chat file(s)."),
            },
            failed == 0,
        );
        retired
    }

    // ----- agent events -------------------------------------------------

    #[allow(clippy::too_many_lines)]
    pub fn on_agent_event(&mut self, event: AgentEvent) {
        let id = event.chat;
        let value = event.event;
        let field = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let Some(chat) = self.chats.get_mut(&id) else {
            return;
        };
        match value.get("ev").and_then(Value::as_str).unwrap_or_default() {
            "ready" => {
                chat.session_path = value
                    .get("session_path")
                    .and_then(Value::as_str)
                    .map(PathBuf::from);
                chat.active_model = Some(field("model"));
                if let Some(path) = chat.session_path.clone() {
                    if chat.custom_title {
                        self.store.titles.insert(path.clone(), chat.title.clone());
                    }
                    self.store.app_sessions.insert(path);
                    self.store.save();
                }
                self.emit_meta(id);
            }
            "model" => {
                chat.active_model = Some(field("model"));
                self.emit_meta(id);
            }
            "text" => {
                let text = field("text");
                if let Some(Item::Assistant {
                    text: existing,
                    html,
                }) = chat.items.last_mut()
                {
                    existing.push_str(&text);
                    *html = None;
                    let index = chat.items.len() - 1;
                    self.dirty.insert((id, index));
                } else {
                    chat.items.push(Item::assistant(text));
                    let index = chat.items.len() - 1;
                    self.emit_item(id, index);
                }
            }
            "thinking" => {
                let text = field("text");
                if let Some(Item::Thinking(existing)) = chat.items.last_mut() {
                    existing.push_str(&text);
                    let index = chat.items.len() - 1;
                    self.dirty.insert((id, index));
                } else {
                    chat.items.push(Item::Thinking(text));
                    let index = chat.items.len() - 1;
                    self.emit_item(id, index);
                }
            }
            "tool_call" => {
                // The reply before it is complete: draw its last block.
                let before = chat.items.len().checked_sub(1);
                chat.items.push(Item::Tool {
                    name: field("name"),
                    input: field("input"),
                    output: None,
                    is_error: false,
                });
                if let Some(index) = before {
                    self.dirty.insert((id, index));
                }
                self.flush();
                self.emit_last(id);
            }
            "tool_result" => {
                let name = field("name");
                let output = field("output");
                let failed = value.get("is_error").and_then(Value::as_bool) == Some(true);
                let found = chat.items.iter_mut().enumerate().find(|(_, item)| {
                    matches!(item, Item::Tool { name: call, output: None, .. } if *call == name)
                });
                if let Some((
                    index,
                    Item::Tool {
                        output: slot,
                        is_error,
                        ..
                    },
                )) = found
                {
                    *slot = Some(output);
                    *is_error = failed;
                    self.emit_item(id, index);
                }
                // The file before and after an edit: the VS Code extension
                // shows and reverts it; the page has the diff already.
                if let Some(change) = value.get("change").filter(|change| change.is_object()) {
                    self.emit(&json!({
                        "t": "change",
                        "id": id,
                        "path": change["path"],
                        "old": change["oldText"],
                        "new": change["newText"],
                    }));
                }
            }
            "permission" => {
                chat.pending = Some(json!({
                    "kind": "permission",
                    "id": value.get("id").and_then(Value::as_u64).unwrap_or_default(),
                    "tool": field("tool"),
                    "command": value.get("command").and_then(Value::as_str),
                    "reason": value.get("reason").and_then(Value::as_str),
                    "deletes": value.get("deletes"),
                    "scope": value.get("scope").and_then(Value::as_str),
                    "yes_lasts": value.get("yes_lasts").and_then(Value::as_bool),
                }));
                let title = chat.title.clone();
                self.flush();
                self.emit_meta(id);
                self.notify(id, "ene needs your approval", &title);
            }
            "question" => {
                chat.pending = Some(json!({
                    "kind": "question",
                    "id": value.get("id").and_then(Value::as_u64).unwrap_or_default(),
                    "question": field("question"),
                    "options": value.get("options").and_then(Value::as_array).map(|options| {
                        options.iter().filter_map(Value::as_str).collect::<Vec<_>>()
                    }).unwrap_or_default(),
                }));
                let title = chat.title.clone();
                self.flush();
                self.emit_meta(id);
                self.notify(id, "ene has a question", &title);
            }
            "error" => {
                chat.items.push(Item::Error(field("message")));
                self.emit_last(id);
            }
            "info" | "notice" => {
                chat.items.push(Item::Notice(field("text")));
                self.emit_last(id);
            }
            "queued" => {
                chat.items.push(Item::Notice(
                    "Queued: the agent reads it before its next step.".to_string(),
                ));
                self.emit_last(id);
            }
            "btw" => {
                chat.items.push(Item::Notice(format!(
                    "/btw {}\n{}\n(side question, not added to the conversation)",
                    field("question"),
                    field("answer")
                )));
                self.emit_last(id);
            }
            "context" => {
                chat.context = Some((
                    value
                        .get("tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or_default(),
                    value.get("window").and_then(Value::as_u64),
                ));
                self.emit_meta(id);
            }
            "usage" => {
                let number = |key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0);
                chat.usage.input += number("input_tokens");
                chat.usage.cached += number("cached_tokens");
                chat.usage.output += number("output_tokens");
                self.emit_meta(id);
            }
            // The agent woke itself: a background job finished or reported.
            "wake" => {
                chat.items.push(Item::Notice(
                    "A background task reported; ene continues".to_string(),
                ));
                chat.busy = true;
                self.emit_last(id);
            }
            "turn_start" => {
                chat.busy = true;
                self.emit_meta(id);
            }
            "progress" => {
                let number = |key: &str| value.get(key).and_then(Value::as_u64);
                if let (Some(done), Some(total)) = (number("done"), number("total")) {
                    chat.progress = Some((done, total));
                    self.emit_meta(id);
                }
            }
            "background" => {
                chat.background = value
                    .get("jobs")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|job| {
                        Some((
                            job.get("id")?.as_str()?.to_string(),
                            job.get("command")?.as_str()?.to_string(),
                        ))
                    })
                    .collect();
                self.emit_meta(id);
            }
            "turn_end" => {
                chat.busy = false;
                chat.progress = None;
                chat.pending = None;
                if field("status") == "stopped" {
                    chat.items.push(Item::Notice("Stopped".to_string()));
                }
                // Draw what was still streaming as finished.
                let last_assistant = chat
                    .items
                    .iter()
                    .rposition(|item| matches!(item, Item::Assistant { .. }));
                let title = chat.title.clone();
                let len = chat.items.len();
                self.flush();
                if let Some(index) = last_assistant {
                    self.emit_item(id, index);
                }
                if len > 0 {
                    self.emit_item(id, len - 1);
                }
                self.emit_meta(id);
                if self.store.notify_done {
                    let what = if field("status") == "error" {
                        "The request failed"
                    } else {
                        "Reply ready"
                    };
                    self.notify(id, what, &title);
                }
                self.refresh_sessions();
                self.emit_state();
            }
            "exit" => {
                if chat.busy {
                    chat.items.push(Item::Error(
                        "ene stopped unexpectedly. Details: ~/.ene/desktop-agent.log".to_string(),
                    ));
                }
                chat.busy = false;
                chat.pending = None;
                chat.agent = None;
                chat.background.clear();
                self.flush();
                self.emit_last(id);
            }
            _ => {}
        }
    }

    // ----- projects -----------------------------------------------------

    pub fn save_project(
        &mut self,
        index: Option<usize>,
        name: &str,
        path: &str,
        instructions: &str,
    ) -> Result<Option<u64>, String> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err("Give the project a name.".to_string());
        }
        if path.trim().is_empty() {
            return Err("Choose a folder for the project.".to_string());
        }
        let path = expand_path(path.trim());
        std::fs::create_dir_all(&path)
            .map_err(|error| format!("Could not create {}: {error}", path.display()))?;
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        store::write_instructions(&path, instructions)
            .map_err(|error| format!("Could not save the instructions: {error}"))?;
        let project = Project {
            name,
            path: path.clone(),
        };
        let editing = matches!(index, Some(index) if index < self.store.projects.len());
        match index {
            Some(index) if index < self.store.projects.len() => {
                self.store.projects[index] = project
            }
            _ => self.store.projects.push(project),
        }
        self.store
            .projects
            .sort_by_key(|project| project.name.to_lowercase());
        self.store.workspaces.insert(path.clone());
        self.store.save();
        self.refresh_sessions();
        self.emit_state();
        Ok((!editing).then(|| self.new_chat(Some(path), false)))
    }

    pub fn delete_project(&mut self, index: usize) -> Result<(), String> {
        if index >= self.store.projects.len() {
            return Err("No such project.".to_string());
        }
        // The folder, its files and its sessions stay.
        let project = self.store.projects.remove(index);
        self.store.save();
        self.emit_state();
        self.notice(
            format!(
                "Removed the project {}; its folder and chats stay.",
                project.name
            ),
            true,
        );
        Ok(())
    }

    // ----- preferences --------------------------------------------------

    pub fn set_prefs(&mut self, prefs: &Value) -> Result<(), String> {
        if let Some(on) = prefs.get("light_theme").and_then(Value::as_bool) {
            self.store.light_theme = on;
        }
        if let Some(on) = prefs.get("sidebar_hidden").and_then(Value::as_bool) {
            self.store.sidebar_hidden = on;
        }
        if let Some(on) = prefs.get("notify_done").and_then(Value::as_bool) {
            self.store.notify_done = on;
        }
        if let Some(on) = prefs.get("show_thinking").and_then(Value::as_bool) {
            self.store.show_thinking = on;
        }
        if let Some(size) = prefs.get("text_size").and_then(Value::as_u64) {
            self.store.text_size = u16::try_from(size.clamp(12, 20)).unwrap_or(15);
        }
        if let Some(folder) = prefs.get("default_cwd").and_then(Value::as_str) {
            let folder = expand_path(folder.trim());
            if !folder.is_dir() {
                return Err(format!("{} is not a folder.", folder.display()));
            }
            self.store.default_cwd = Some(folder.clone());
            // Untouched new chats move there too.
            let ids: Vec<u64> = self
                .chats
                .values_mut()
                .filter(|chat| chat.untouched())
                .map(|chat| {
                    chat.cwd.clone_from(&folder);
                    chat.id
                })
                .collect();
            for id in ids {
                self.emit_meta(id);
            }
        }
        if let Some(on) = prefs.get("run_when_closed").and_then(Value::as_bool) {
            headless::set_timer(on)
                .map_err(|error| format!("Could not change the timer: {error}"))?;
            self.store.run_when_closed = on;
            self.notice(
                if on {
                    "Scheduled tasks now also run while ene --web is not running."
                } else {
                    "Scheduled tasks run only while ene --web is running."
                },
                true,
            );
        }
        self.store.save();
        self.emit_state();
        Ok(())
    }

    // ----- settings -----------------------------------------------------

    pub fn settings_json(&self) -> Value {
        let denied = settings::denied_tools();
        json!({
            "skills": settings::list_skills().into_iter().map(|skill| json!({
                "name": skill.name,
                "description": skill.description,
                "dir": skill.dir,
                "dir_short": sessions::short_path(&skill.dir),
            })).collect::<Vec<_>>(),
            "skills_dir": sessions::short_path(&settings::skills_dir()),
            "mcp": settings::list_mcp().into_iter().map(|server| json!({
                "name": server.name,
                "summary": server.summary,
                "remote": server.remote,
            })).collect::<Vec<_>>(),
            "tools": settings::tools().into_iter().map(|(name, description)| json!({
                "enabled": !denied.contains(&name),
                "name": name,
                "description": description,
            })).collect::<Vec<_>>(),
            "tasks": self.store.tasks.iter().enumerate().map(|(index, task)| json!({
                "index": index,
                "name": task.name,
                "schedule": task.schedule,
                "prompt": task.prompt,
                "folder": task.folder,
                "folder_short": sessions::short_path(&task.folder),
                "enabled": task.enabled,
                "last_run": task.last_run_ms.map(|ms| sessions::relative_time(ms, sessions::now_ms())),
            })).collect::<Vec<_>>(),
        })
    }

    pub fn add_task(
        &mut self,
        name: &str,
        schedule: &str,
        folder: &str,
        prompt: &str,
    ) -> Result<String, String> {
        let name = name.trim().to_string();
        let schedule = schedule.trim().to_string();
        let prompt = prompt.trim().to_string();
        if name.is_empty() {
            return Err("Give the task a name.".to_string());
        }
        if prompt.is_empty() {
            return Err("Write what ene should do.".to_string());
        }
        runtime::scheduler::CronSchedule::parse(&schedule)?;
        let folder = if folder.trim().is_empty() {
            self.store.new_chat_folder()
        } else {
            expand_path(folder.trim())
        };
        if !folder.is_dir() {
            return Err(format!("{} is not a folder.", folder.display()));
        }
        self.store.tasks.push(ScheduledTask {
            name: name.clone(),
            schedule,
            prompt,
            folder,
            enabled: true,
            last_run_ms: Some(sessions::now_ms()),
        });
        self.store.save();
        Ok(format!("Scheduled \"{name}\"."))
    }

    pub fn delete_task(&mut self, index: usize) -> Result<(), String> {
        if index >= self.store.tasks.len() {
            return Err("No such task.".to_string());
        }
        self.store.tasks.remove(index);
        self.store.save();
        Ok(())
    }

    pub fn toggle_task(&mut self, index: usize, on: bool) -> Result<(), String> {
        let task = self.store.tasks.get_mut(index).ok_or("No such task.")?;
        task.enabled = on;
        task.last_run_ms = Some(sessions::now_ms());
        self.store.save();
        Ok(())
    }

    /// Runs a scheduled task now, in a new chat; its id.
    pub fn run_task(&mut self, index: usize) -> Result<u64, String> {
        let task = self
            .store
            .tasks
            .get(index)
            .cloned()
            .ok_or("No such task.")?;
        let id = self.next_chat;
        self.next_chat += 1;
        let mut chat = Chat::new(id, task.folder.clone());
        chat.title = format!("Scheduled: {}", task.name);
        chat.custom_title = true;
        self.chats.insert(id, chat);
        self.task_chats
            .insert((task.name.clone(), task.schedule.clone()), id);
        let result = self.start_turn(id, &task.prompt);
        if let Some(stored) = self.store.tasks.get_mut(index) {
            stored.last_run_ms = Some(sessions::now_ms());
        }
        self.store.save();
        self.emit_state();
        self.notice(format!("Started scheduled task \"{}\".", task.name), true);
        result.map(|()| id)
    }

    /// Starts the scheduled tasks that are due (every 30 s).
    pub fn run_due_tasks(&mut self) {
        let due = headless::due_tasks(&self.store.tasks, sessions::now_ms(), self.started_ms);
        for index in due {
            let Some(task) = self.store.tasks.get(index).cloned() else {
                continue;
            };
            // Its previous run, here or by the background runner, is still
            // going: no second copy beside it.
            let still_running = self
                .task_chats
                .get(&(task.name.clone(), task.schedule.clone()))
                .and_then(|id| self.chats.get(id))
                .is_some_and(|chat| chat.busy)
                || headless::run_in_progress(&task);
            if still_running {
                continue;
            }
            if let Ok(id) = self.run_task(index) {
                self.notify(id, "Scheduled task started", &task.name);
            }
            ene_desktop::notify("Scheduled task started", &task.name);
        }
    }

    /// Every agent, for shutting down.
    pub fn take_all_agents(&mut self) -> Retired {
        self.chats
            .values_mut()
            .filter_map(|chat| chat.agent.take())
            .collect()
    }
}
