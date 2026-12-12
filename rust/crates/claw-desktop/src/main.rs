//! claw desktop: a chat window for claw.
//!
//! Every chat runs a `claw desktop-agent` process in its working folder, so
//! the app uses the same settings, permissions, tools and sessions as claw in
//! the terminal. The sidebar lists chats started here and, on its own tab,
//! sessions started in the terminal, grouped under projects.

mod agent;
mod headless;
mod markdown_view;
mod sessions;
mod settings;
mod store;
mod theme;
mod update;
mod view;
#[allow(unused_imports)]
use view::*;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use iced::keyboard;
use iced::widget::text::Wrapping;
use iced::widget::{
    button, checkbox, combo_box, container, markdown, mouse_area, rich_text, rule, scrollable,
    space, span, text, text_editor, text_input, toggler, tooltip, Column,
};
use iced::{Alignment, Element, Font, Length, Subscription, Task, Theme};
use serde_json::Value;

use agent::{Agent, AgentEvent};
use markdown_view::{HighlightCache, ImageState};
use sessions::{Entry, SessionSummary};
use store::{Project, ScheduledTask, Store};
use theme::sol;

const SIDEBAR_WIDTH: f32 = 300.0;
const MONO: Font = Font::MONOSPACE;
const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

pub fn main() -> iced::Result {
    // The systemd timer's run (see headless.rs): no window.
    if std::env::args().any(|arg| arg == headless::RUN_DUE_FLAG) {
        std::process::exit(headless::run_due_tasks());
    }
    // Draw on the low-power GPU (a laptop's integrated one) unless told otherwise:
    // on the discrete GPU the window took 374 MiB that a local model running on a
    // 4 GB card needs. WGPU_POWER_PREF=high brings it back; ICED_BACKEND=tiny-skia
    // draws on the CPU.
    if std::env::var_os("WGPU_POWER_PREF").is_none() {
        std::env::set_var("WGPU_POWER_PREF", "low");
    }
    // Without Xft.dpi, winit scales X11 windows by the monitor's physical DPI,
    // so a 14" 1080p panel drew the whole UI 1.5x larger than an external
    // monitor did. Keep it 1x everywhere (Settings has the text size);
    // WINIT_X11_SCALE_FACTOR set by the user still wins.
    if std::env::var_os("WINIT_X11_SCALE_FACTOR").is_none() {
        std::env::set_var("WINIT_X11_SCALE_FACTOR", "1");
    }
    iced::application(App::new, App::update, App::view)
        .title(App::title)
        .theme(App::theme)
        .subscription(App::subscription)
        .window(iced::window::Settings {
            size: iced::Size::new(1240.0, 840.0),
            min_size: Some(iced::Size::new(640.0, 480.0)),
            icon: iced::window::icon::from_file_data(ICON_PNG, None).ok(),
            #[cfg(target_os = "linux")]
            platform_specific: iced::window::settings::PlatformSpecific {
                // Matches claw-desktop.desktop, and gives dwm a WM_CLASS.
                application_id: "claw-desktop".to_string(),
                ..Default::default()
            },
            ..iced::window::Settings::default()
        })
        .run()
}

/// A request from the agent waiting for the user.
#[derive(Debug, Clone)]
enum Pending {
    Permission {
        id: u64,
        tool: String,
        command: Option<String>,
        reason: Option<String>,
    },
    Question {
        id: u64,
        question: String,
        options: Vec<String>,
    },
}

// Items live in a Vec per chat; boxing the markdown would only add churn.
#[allow(clippy::large_enum_variant)]
enum Item {
    User(String),
    Assistant {
        content: markdown::Content,
        raw: String,
    },
    Thinking {
        text: String,
        open: bool,
    },
    Tool {
        name: String,
        input: String,
        output: Option<String>,
        is_error: bool,
        open: bool,
    },
    Notice(String),
    Error(String),
}

struct Chat {
    cwd: PathBuf,
    session_path: Option<PathBuf>,
    title: String,
    items: Vec<Item>,
    agent: Option<Agent>,
    busy: bool,
    /// The model chosen in the picker; `None` uses claw's default.
    model: Option<String>,
    /// The model the agent reported.
    active_model: Option<String>,
    pending: Option<Pending>,
    answer: String,
    context: Option<(u64, Option<u64>)>,
    /// Nothing is saved; the chat is gone when it is closed.
    incognito: bool,
    /// The user message being edited (its index in `items`): sending
    /// replaces it and everything after it.
    editing: Option<usize>,
    /// Typed prompts to keep when the agent next gets a prompt: set by an
    /// edit, sent as `rewind` (after the agent is started, if need be).
    rewind: Option<usize>,
    /// Background shells and monitors the agent has running: (id, command).
    background: Vec<(String, String)>,
    /// How far the local model has read the prompt (done, total tokens),
    /// until its reply starts: a cold server takes minutes over it.
    progress: Option<(u64, u64)>,
    /// The user named the chat, so the first message does not, and the name
    /// is saved once the chat has a session file.
    custom_title: bool,
}

impl Chat {
    fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            session_path: None,
            title: "New chat".to_string(),
            items: Vec::new(),
            agent: None,
            busy: false,
            progress: None,
            model: None,
            active_model: None,
            pending: None,
            answer: String::new(),
            context: None,
            incognito: false,
            editing: None,
            rewind: None,
            background: Vec::new(),
            custom_title: false,
        }
    }

    fn from_session(summary: &SessionSummary) -> Self {
        let mut chat = Self::new(summary.workspace.clone());
        chat.session_path = Some(summary.path.clone());
        chat.title.clone_from(&summary.title);
        chat.active_model.clone_from(&summary.model);
        chat.items = sessions::load_entries(&summary.path)
            .into_iter()
            .map(|entry| match entry {
                Entry::User(text) => Item::User(text),
                Entry::Assistant(text) => Item::Assistant {
                    content: markdown::Content::parse(&text),
                    raw: text,
                },
                Entry::Thinking(text) => Item::Thinking { text, open: false },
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
                    open: false,
                },
                Entry::Notice(text) => Item::Notice(text),
            })
            .collect();
        chat
    }

    fn last_prompt(&self) -> Option<&str> {
        self.items.iter().rev().find_map(|item| match item {
            Item::User(text) => Some(text.as_str()),
            _ => None,
        })
    }
}

/// What fills the main area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Chat,
    ProjectForm,
    Settings,
}

/// The sidebar's list: chats started here, or sessions from the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListTab {
    Chats,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Skills,
    Mcp,
    Tools,
    Schedule,
}

impl SettingsTab {
    const ALL: [Self; 5] = [
        Self::General,
        Self::Skills,
        Self::Mcp,
        Self::Tools,
        Self::Schedule,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Skills => "Skills",
            Self::Mcp => "MCP servers",
            Self::Tools => "Tools",
            Self::Schedule => "Scheduled tasks",
        }
    }
}

struct ProjectForm {
    /// Index of the project being edited; `None` for a new one.
    editing: Option<usize>,
    name: String,
    path: String,
    instructions: text_editor::Content,
    error: Option<String>,
}

impl ProjectForm {
    fn new() -> Self {
        Self {
            editing: None,
            name: String::new(),
            path: String::new(),
            instructions: text_editor::Content::new(),
            error: None,
        }
    }
}

/// The Settings screen's data and half-filled forms.
struct SettingsState {
    tab: SettingsTab,
    skills: Vec<settings::Skill>,
    skill_source: String,
    installing: bool,
    mcp: Vec<settings::McpServer>,
    mcp_name: String,
    mcp_target: String,
    mcp_env: text_editor::Content,
    denied: Vec<String>,
    task_name: String,
    task_schedule: String,
    task_folder: String,
    task_prompt: text_editor::Content,
    /// The last result: (ok, message).
    notice: Option<(bool, String)>,
    confirm_skill: Option<PathBuf>,
}

impl SettingsState {
    fn new() -> Self {
        Self {
            tab: SettingsTab::General,
            skills: Vec::new(),
            skill_source: String::new(),
            installing: false,
            mcp: Vec::new(),
            mcp_name: String::new(),
            mcp_target: String::new(),
            mcp_env: text_editor::Content::new(),
            denied: Vec::new(),
            task_name: String::new(),
            task_schedule: "0 9 * * *".to_string(),
            task_folder: String::new(),
            task_prompt: text_editor::Content::new(),
            notice: None,
            confirm_skill: None,
        }
    }

    fn reload(&mut self) {
        self.skills = settings::list_skills();
        self.mcp = settings::list_mcp();
        self.denied = settings::denied_tools();
    }
}

struct App {
    store: Store,
    sessions: Vec<SessionSummary>,
    search: String,
    screen: Screen,
    list_tab: ListTab,
    chats: HashMap<u64, Chat>,
    next_chat: u64,
    current: u64,
    composer: text_editor::Content,
    default_model: Option<String>,
    models: Vec<String>,
    /// The model picker: type to filter `models`.
    model_box: combo_box::State<String>,
    /// Every model claw can reach (`claw __list-models`), once listed.
    listed_models: Vec<String>,
    confirm_delete: Option<PathBuf>,
    confirm_delete_project: Option<usize>,
    /// Multi-select mode for deleting several chats.
    selecting: bool,
    selected: BTreeSet<PathBuf>,
    confirm_bulk: bool,
    form: ProjectForm,
    settings: SettingsState,
    collapsed_projects: BTreeSet<PathBuf>,
    scanning: bool,
    notice: Option<String>,
    /// The new title being typed for the current chat.
    renaming: Option<String>,
    /// A sidebar chat being renamed: its session file and the draft name.
    renaming_session: Option<(PathBuf, String)>,
    images: HashMap<String, ImageState>,
    /// A message shown as plain, selectable text: (chat, item, its text).
    select: Option<(u64, usize, text_editor::Content)>,
    /// Images saved with their Save button: where to, or why not.
    saved: HashMap<String, Result<PathBuf, String>>,
    highlights: RefCell<HighlightCache>,
    focused: bool,
    started_ms: u64,
    /// The chat each scheduled task last ran in (by name and schedule), so
    /// one still running is not started again beside itself.
    task_chats: std::collections::BTreeMap<(String, String), u64>,
}

#[derive(Debug, Clone)]
enum Message {
    NewChat,
    NewIncognito,
    NewChatIn(PathBuf),
    OpenSession(PathBuf),
    AskDelete(PathBuf),
    ConfirmDelete,
    CancelDelete,
    ToggleSelecting,
    Select(PathBuf, bool),
    SelectAll,
    AskDeleteSelected,
    ConfirmDeleteSelected,
    ListTab(ListTab),
    ToggleSidebar,
    /// Ctrl+Q: end every chat's agent and close the app.
    Quit,
    Search(String),
    Composer(text_editor::Action),
    Send,
    Stop,
    Retry,
    Attach,
    Attached(Vec<PathBuf>),
    Agent(AgentEvent),
    PickFolder,
    FolderPicked(Option<PathBuf>),
    ModelSelected(String),
    ModelsListed(Vec<String>),
    Decide(&'static str),
    Answer(String),
    AnswerText(String),
    ToggleItem(usize),
    Link(markdown::Uri),
    Copy(String),
    ImageLoaded(String, ImageState),
    SaveImage(String),
    /// Shows a message as selectable text, or back as Markdown.
    SelectText(usize),
    /// Put this user message back in the composer to change and resend.
    EditPrompt(usize),
    CancelEdit,
    /// Stop one background job of the current chat, or all of them.
    StopBackground(Option<String>),
    SelectAction(text_editor::Action),
    ImageSaved(String, Result<PathBuf, String>),
    NewProject,
    EditProject(usize),
    AskDeleteProject(usize),
    ConfirmDeleteProject,
    ProjectName(String),
    ProjectPath(String),
    ProjectBrowse,
    ProjectFolderPicked(Option<PathBuf>),
    ProjectInstructions(text_editor::Action),
    SaveProject,
    CancelProject,
    ToggleProject(PathBuf),
    Refresh,
    Rescan,
    Scanned(BTreeSet<PathBuf>),
    ToggleTheme,
    StartRename,
    RenameText(String),
    FinishRename,
    /// Rename a chat from the sidebar, open or not.
    StartRenameSession(PathBuf),
    RenameSessionText(String),
    FinishRenameSession,
    /// Esc, or ✕ next to the name being edited.
    CancelRename,
    Focus(bool),
    Tick,
    // Settings
    OpenSettings,
    CloseSettings,
    SettingsTab(SettingsTab),
    DefaultFolderBrowse,
    DefaultFolderPicked(Option<PathBuf>),
    SetNotify(bool),
    SetShowThinking(bool),
    SetRunWhenClosed(bool),
    SetTextSize(u16),
    SkillSource(String),
    SkillBrowseFolder,
    SkillBrowseFile,
    SkillPicked(Option<PathBuf>),
    InstallSkill,
    SkillInstalled(Result<Vec<String>, String>),
    AskDeleteSkill(PathBuf),
    ConfirmDeleteSkill,
    OpenFolder(PathBuf),
    McpName(String),
    McpTarget(String),
    McpEnv(text_editor::Action),
    AddMcp,
    RemoveMcp(String),
    ToggleTool(String, bool),
    TaskName(String),
    TaskSchedule(String),
    TaskFolder(String),
    TaskBrowse,
    TaskFolderPicked(Option<PathBuf>),
    TaskPrompt(text_editor::Action),
    AddTask,
    DeleteTask(usize),
    ToggleTask(usize, bool),
    RunTask(usize),
}

impl App {
    fn new() -> (Self, Task<Message>) {
        // The timer's runs leave scheduled tasks to the open app.
        headless::note_app_running();
        let store = Store::load();
        let (default_model, models) = store::model_choices();
        let cwd = store.new_chat_folder();
        let mut app = Self {
            sessions: Vec::new(),
            store,
            search: String::new(),
            screen: Screen::Chat,
            list_tab: ListTab::Chats,
            chats: HashMap::from([(0, Chat::new(cwd))]),
            next_chat: 1,
            current: 0,
            composer: text_editor::Content::new(),
            default_model,
            model_box: combo_box::State::new(models.clone()),
            models,
            listed_models: Vec::new(),
            confirm_delete: None,
            confirm_delete_project: None,
            selecting: false,
            selected: BTreeSet::new(),
            confirm_bulk: false,
            form: ProjectForm::new(),
            settings: SettingsState::new(),
            collapsed_projects: BTreeSet::new(),
            scanning: false,
            notice: None,
            renaming: None,
            renaming_session: None,
            images: HashMap::new(),
            select: None,
            saved: HashMap::new(),
            highlights: RefCell::new(HighlightCache::default()),
            focused: true,
            started_ms: sessions::now_ms(),
            task_chats: std::collections::BTreeMap::new(),
        };
        app.refresh_sessions();
        // First start: look for sessions made in the terminal.
        let task = if app.store.scanned_home {
            Task::none()
        } else {
            app.scanning = true;
            scan_task()
        };
        (app, Task::batch([task, list_models_task()]))
    }

    /// Replaces the picker's models: local ones and aliases first, then
    /// every listed one.
    fn set_models(&mut self, base: Vec<String>) {
        self.models = store::merge_model_choices(base, self.listed_models.clone());
        self.model_box = combo_box::State::new(self.models.clone());
    }

    fn title(&self) -> String {
        match self.chats.get(&self.current) {
            Some(chat) if chat.incognito => "Incognito — Claw".to_string(),
            Some(chat) if chat.session_path.is_some() => format!("{} — Claw", chat.title),
            _ => "Claw".to_string(),
        }
    }

    fn theme(&self) -> Theme {
        theme::app_theme(self.store.light_theme)
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            Subscription::run(agent::events).map(Message::Agent),
            // Sessions started or continued in the terminal show up.
            iced::time::every(Duration::from_secs(8)).map(|_| Message::Refresh),
            // Scheduled tasks.
            iced::time::every(Duration::from_secs(30)).map(|_| Message::Tick),
            iced::event::listen_with(|event, _status, _window| match event {
                iced::Event::Keyboard(keyboard::Event::KeyPressed {
                    key: keyboard::Key::Named(keyboard::key::Named::Escape),
                    ..
                }) => Some(Message::CancelRename),
                iced::Event::Window(iced::window::Event::Focused) => Some(Message::Focus(true)),
                iced::Event::Window(iced::window::Event::Unfocused) => Some(Message::Focus(false)),
                iced::Event::Keyboard(keyboard::Event::KeyPressed {
                    key: keyboard::Key::Character(key),
                    modifiers,
                    ..
                }) if modifiers.control() => match (key.as_str(), modifiers.shift()) {
                    ("b", false) => Some(Message::ToggleSidebar),
                    ("n", false) => Some(Message::NewChat),
                    ("n" | "N", true) => Some(Message::NewIncognito),
                    (",", false) => Some(Message::OpenSettings),
                    ("q", false) => Some(Message::Quit),
                    _ => None,
                },
                _ => None,
            }),
        ])
    }

    fn chat(&mut self) -> &mut Chat {
        let current = self.current;
        let folder = self.store.new_chat_folder();
        self.chats
            .entry(current)
            .or_insert_with(|| Chat::new(folder))
    }

    fn refresh_sessions(&mut self) {
        self.sessions = sessions::list_sessions(&self.store.workspaces);
        for session in &mut self.sessions {
            if let Some(title) = self.store.titles.get(&session.path) {
                session.title.clone_from(title);
            }
        }
        let known: BTreeSet<&PathBuf> = self.sessions.iter().map(|s| &s.path).collect();
        self.selected.retain(|path| known.contains(path));
    }

    fn is_app_chat(&self, session: &SessionSummary) -> bool {
        self.store.app_sessions.contains(&session.path)
    }

    fn open_new_chat(&mut self, cwd: PathBuf, incognito: bool) {
        // Reuse an untouched new chat instead of piling them up.
        let reusable = self.chats.iter().find_map(|(key, chat)| {
            (chat.session_path.is_none() && chat.items.is_empty() && chat.agent.is_none())
                .then_some(*key)
        });
        let key = reusable.unwrap_or_else(|| {
            let key = self.next_chat;
            self.next_chat += 1;
            key
        });
        let mut chat = Chat::new(cwd);
        chat.incognito = incognito;
        if incognito {
            chat.title = "Incognito chat".to_string();
        }
        self.chats.insert(key, chat);
        self.current = key;
        self.screen = Screen::Chat;
        self.composer = text_editor::Content::new();
    }

    /// Closes open chats on these sessions and deletes the files.
    fn delete_sessions(&mut self, paths: &[PathBuf]) {
        let mut failed = 0;
        for path in paths {
            // Close the chat first so its agent does not save it again.
            let open: Vec<u64> = self
                .chats
                .iter()
                .filter_map(|(key, chat)| {
                    (chat.session_path.as_ref() == Some(path)).then_some(*key)
                })
                .collect();
            for key in open {
                let cwd = self.chats.remove(&key).map(|chat| chat.cwd);
                if key == self.current {
                    self.open_new_chat(cwd.unwrap_or_else(|| self.store.new_chat_folder()), false);
                }
            }
            self.store.titles.remove(path);
            self.store.app_sessions.remove(path);
            self.selected.remove(path);
            if sessions::delete_session(path).is_err() {
                failed += 1;
            }
        }
        self.store.save();
        self.refresh_sessions();
        self.notice = Some(match (paths.len(), failed) {
            (_, 0) if paths.len() == 1 => "Deleted 1 chat.".to_string(),
            (count, 0) => format!("Deleted {count} chats."),
            (_, failed) => format!("Could not delete {failed} chat file(s)."),
        });
    }

    /// Starts loading the images that the chat's replies show.
    fn load_images(&mut self, key: u64) -> Task<Message> {
        let Some(chat) = self.chats.get(&key) else {
            return Task::none();
        };
        let mut wanted: Vec<String> = Vec::new();
        for item in &chat.items {
            if let Item::Assistant { content, .. } = item {
                for url in markdown_view::wanted_images(content, &self.images) {
                    if !wanted.contains(url) {
                        wanted.push(url.clone());
                    }
                }
            }
        }
        let mut tasks = Vec::new();
        for url in wanted {
            self.images.insert(url.clone(), ImageState::Loading);
            tasks.push(Task::perform(
                markdown_view::load_image(url),
                |(url, state)| Message::ImageLoaded(url, state),
            ));
        }
        Task::batch(tasks)
    }

    /// Sends `text` in a chat, starting its agent first if needed.
    fn start_turn(&mut self, key: u64, text: &str) -> bool {
        let Some(chat) = self.chats.get_mut(&key) else {
            return false;
        };
        // `/btw` and `/fallback` are answered by the agent without a turn.
        let setting = text.trim_start().starts_with("/fallback");
        let side_question = text.trim_start().starts_with("/btw ") || setting;
        if setting && chat.agent.is_none() {
            // A settings command needs no conversation: start the agent for it.
            match Agent::spawn(
                key,
                &chat.cwd,
                chat.session_path.as_deref(),
                chat.model.as_deref(),
                chat.incognito,
            ) {
                Ok(agent) => chat.agent = Some(agent),
                Err(error) => {
                    chat.items
                        .push(Item::Error(format!("Could not start claw: {error}")));
                    return false;
                }
            }
        }
        if chat.busy || side_question {
            // While the agent works a message is queued for its next step,
            // and a `/btw` side question is answered at once (as in the
            // terminal and Claude Code). Neither starts a turn here.
            let Some(agent) = chat.agent.as_mut() else {
                if side_question {
                    chat.items.push(Item::Notice(
                        "/btw needs a conversation first: send a message, then ask.".to_string(),
                    ));
                    return true;
                }
                return false;
            };
            agent.prompt(text);
            chat.items.push(if setting {
                Item::Notice(text.trim().to_string())
            } else if side_question {
                Item::Notice(format!("{} (side question)", text.trim()))
            } else {
                Item::User(text.to_string())
            });
            return true;
        }
        if chat.agent.is_none() {
            match Agent::spawn(
                key,
                &chat.cwd,
                chat.session_path.as_deref(),
                chat.model.as_deref(),
                chat.incognito,
            ) {
                Ok(agent) => chat.agent = Some(agent),
                Err(error) => {
                    chat.items
                        .push(Item::Error(format!("Could not start claw: {error}")));
                    return false;
                }
            }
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
        if !chat.incognito
            && (self.store.workspaces.insert(cwd.clone())
                || self.store.last_cwd.as_ref() != Some(&cwd))
        {
            self.store.last_cwd = Some(cwd);
            self.store.save();
        }
        true
    }

    fn run_task(&mut self, index: usize, task: &ScheduledTask) {
        let key = self.next_chat;
        self.next_chat += 1;
        let mut chat = Chat::new(task.folder.clone());
        chat.title = format!("Scheduled: {}", task.name);
        self.chats.insert(key, chat);
        let prompt = task.prompt.clone();
        self.task_chats
            .insert((task.name.clone(), task.schedule.clone()), key);
        self.start_turn(key, &prompt);
        if let Some(chat) = self.chats.get_mut(&key) {
            chat.title = format!("Scheduled: {}", task.name);
        }
        if let Some(stored) = self.store.tasks.get_mut(index) {
            stored.last_run_ms = Some(sessions::now_ms());
        }
        self.store.save();
        self.notice = Some(format!("Started scheduled task \"{}\".", task.name));
    }

    fn run_due_tasks(&mut self) -> Task<Message> {
        let due: Vec<(usize, ScheduledTask)> =
            headless::due_tasks(&self.store.tasks, sessions::now_ms(), self.started_ms)
                .into_iter()
                .map(|index| (index, self.store.tasks[index].clone()))
                .collect();
        for (index, task) in due {
            // Its previous run, here or by the background runner, is still
            // going: no second copy beside it.
            let still_running = self
                .task_chats
                .get(&(task.name.clone(), task.schedule.clone()))
                .and_then(|key| self.chats.get(key))
                .is_some_and(|chat| chat.busy)
                || headless::run_in_progress(&task);
            if still_running {
                continue;
            }
            self.run_task(index, &task);
            notify("Scheduled task started", &task.name);
        }
        Task::none()
    }

    fn on_agent_event(&mut self, event: AgentEvent) -> Task<Message> {
        let key = event.chat;
        let Some(chat) = self.chats.get_mut(&key) else {
            return Task::none();
        };
        let value = &event.event;
        let field = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        match value.get("ev").and_then(Value::as_str).unwrap_or_default() {
            "ready" => {
                chat.session_path = value
                    .get("session_path")
                    .and_then(Value::as_str)
                    .map(PathBuf::from);
                chat.active_model = Some(field("model"));
                if let Some(path) = chat.session_path.clone() {
                    // Named before it was saved: keep that name.
                    if chat.custom_title {
                        self.store.titles.insert(path.clone(), chat.title.clone());
                    }
                    self.store.app_sessions.insert(path);
                    self.store.save();
                }
            }
            "model" => chat.active_model = Some(field("model")),
            "text" => {
                let text = field("text");
                if let Some(Item::Assistant { content, raw }) = chat.items.last_mut() {
                    content.push_str(&text);
                    raw.push_str(&text);
                } else {
                    let mut content = markdown::Content::new();
                    content.push_str(&text);
                    chat.items.push(Item::Assistant { content, raw: text });
                }
                return self.load_images(key);
            }
            "thinking" => {
                let text = field("text");
                if let Some(Item::Thinking { text: existing, .. }) = chat.items.last_mut() {
                    existing.push_str(&text);
                } else {
                    chat.items.push(Item::Thinking {
                        text,
                        open: self.store.show_thinking,
                    });
                }
            }
            "tool_call" => chat.items.push(Item::Tool {
                name: field("name"),
                input: field("input"),
                output: None,
                is_error: false,
                open: false,
            }),
            "tool_result" => {
                let name = field("name");
                let output = field("output");
                let failed = value.get("is_error").and_then(Value::as_bool) == Some(true);
                if let Some(Item::Tool {
                    output: slot,
                    is_error,
                    open,
                    ..
                }) = chat.items.iter_mut().find(|item| {
                    matches!(item, Item::Tool { name: call, output: None, .. } if *call == name)
                }) {
                    *slot = Some(output);
                    *is_error = failed;
                    // Failures are worth seeing without a click.
                    *open = failed;
                }
            }
            "permission" => {
                chat.pending = Some(Pending::Permission {
                    id: value.get("id").and_then(Value::as_u64).unwrap_or_default(),
                    tool: field("tool"),
                    command: value
                        .get("command")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    reason: value
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                });
                if !self.focused || key != self.current {
                    notify("claw needs your approval", &chat.title);
                }
            }
            "question" => {
                chat.pending = Some(Pending::Question {
                    id: value.get("id").and_then(Value::as_u64).unwrap_or_default(),
                    question: field("question"),
                    options: value
                        .get("options")
                        .and_then(Value::as_array)
                        .map(|options| {
                            options
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                });
            }
            "error" => chat.items.push(Item::Error(field("message"))),
            "info" => chat.items.push(Item::Notice(field("text"))),
            "queued" => chat.items.push(Item::Notice(
                "Queued: the agent reads it before its next step.".to_string(),
            )),
            "btw" => chat.items.push(Item::Notice(format!(
                "/btw {}\n{}\n(side question, not added to the conversation)",
                field("question"),
                field("answer")
            ))),
            "context" => {
                chat.context = Some((
                    value
                        .get("tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or_default(),
                    value.get("window").and_then(Value::as_u64),
                ));
            }
            // The agent woke itself: a background job finished or reported.
            "wake" => {
                chat.items.push(Item::Notice(
                    "A background task reported; claw continues".to_string(),
                ));
            }
            "turn_start" => chat.busy = true,
            "progress" => {
                let number = |key: &str| value.get(key).and_then(Value::as_u64);
                if let (Some(done), Some(total)) = (number("done"), number("total")) {
                    chat.progress = Some((done, total));
                }
            }
            // A note from the agent between turns (LeanGate, …).
            "notice" => chat.items.push(Item::Notice(field("text"))),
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
            }
            "turn_end" => {
                chat.busy = false;
                chat.progress = None;
                chat.pending = None;
                if field("status") == "stopped" {
                    chat.items.push(Item::Notice("Stopped".to_string()));
                }
                if self.store.notify_done && (!self.focused || key != self.current) {
                    notify("Reply ready", &chat.title);
                }
                self.refresh_sessions();
            }
            "exit" => {
                if chat.busy {
                    chat.items.push(Item::Error(
                        "claw stopped unexpectedly. Details: ~/.claw/desktop-agent.log".to_string(),
                    ));
                }
                chat.busy = false;
                chat.pending = None;
                chat.agent = None;
            }
            _ => {}
        }
        Task::none()
    }

    /// Remembers a chat's name for its session file and shows it.
    fn save_title(&mut self, path: PathBuf, title: String) {
        self.store.titles.insert(path, title);
        self.store.save();
        self.refresh_sessions();
    }

    fn save_project(&mut self) -> Task<Message> {
        let name = self.form.name.trim().to_string();
        let path = expand_path(self.form.path.trim());
        if name.is_empty() {
            self.form.error = Some("Give the project a name.".to_string());
            return Task::none();
        }
        if self.form.path.trim().is_empty() {
            self.form.error = Some("Choose a folder for the project.".to_string());
            return Task::none();
        }
        if let Err(error) = std::fs::create_dir_all(&path) {
            self.form.error = Some(format!("Could not create {}: {error}", path.display()));
            return Task::none();
        }
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        if let Err(error) = store::write_instructions(&path, &self.form.instructions.text()) {
            self.form.error = Some(format!("Could not save the instructions: {error}"));
            return Task::none();
        }
        let project = Project {
            name,
            path: path.clone(),
        };
        match self.form.editing {
            Some(index) if index < self.store.projects.len() => {
                self.store.projects[index] = project;
            }
            _ => self.store.projects.push(project),
        }
        self.store
            .projects
            .sort_by_key(|project| project.name.to_lowercase());
        self.store.workspaces.insert(path.clone());
        self.store.save();
        self.refresh_sessions();
        let editing = self.form.editing.is_some();
        self.screen = Screen::Chat;
        if !editing {
            self.open_new_chat(path, false);
        }
        Task::none()
    }
}

/// A desktop notification (`notify-send`), when available.
fn notify(summary: &str, body: &str) {
    let _ = std::process::Command::new("notify-send")
        .args(["-a", "Claw", "-i", "claw", summary, body])
        .spawn();
}

/// Lists every model claw can reach, in the background.
fn list_models_task() -> Task<Message> {
    Task::perform(store::listed_models(), Message::ModelsListed)
}

fn scan_task() -> Task<Message> {
    Task::perform(
        async {
            tokio::task::spawn_blocking(|| sessions::scan_workspaces(&sessions::home_dir(), 6))
                .await
                .unwrap_or_default()
        },
        Message::Scanned,
    )
}

async fn pick_folder(start: PathBuf) -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_directory(&start)
        .set_title("Choose a folder")
        .pick_folder()
        .await
        .map(|handle| handle.path().to_path_buf())
}

async fn pick_files(start: PathBuf) -> Vec<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_directory(&start)
        .set_title("Attach files")
        .pick_files()
        .await
        .map(|handles| {
            handles
                .iter()
                .map(|handle| handle.path().to_path_buf())
                .collect()
        })
        .unwrap_or_default()
}

async fn pick_skill_file() -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_directory(sessions::home_dir())
        .set_title("Choose a skill file")
        .add_filter("Skill", &["md", "zip", "skill"])
        .pick_file()
        .await
        .map(|handle| handle.path().to_path_buf())
}

/// `~/x` -> `$HOME/x`; relative paths are taken from the home folder.
pub fn expand_path(path: &str) -> PathBuf {
    let home = sessions::home_dir();
    if path == "~" {
        home
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        home.join(path)
    }
}
