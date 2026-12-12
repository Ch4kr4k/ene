#[allow(clippy::wildcard_imports)]
use super::*;
// By name: the glob alone leaves them ambiguous with the std macros.
#[allow(unused_imports)]
use iced::widget::{column, row};

impl App {
    #[allow(clippy::too_many_lines)]
    pub(super) fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::NewChat => {
                let folder = self.store.new_chat_folder();
                self.open_new_chat(folder, false);
            }
            Message::NewIncognito => {
                let folder = self.store.new_chat_folder();
                self.open_new_chat(folder, true);
            }
            Message::NewChatIn(cwd) => self.open_new_chat(cwd, false),
            Message::OpenSession(path) => {
                if self.selecting {
                    let selected = !self.selected.contains(&path);
                    return self.update(Message::Select(path, selected));
                }
                self.screen = Screen::Chat;
                if let Some(key) = self.chats.iter().find_map(|(key, chat)| {
                    (chat.session_path.as_ref() == Some(&path)).then_some(*key)
                }) {
                    self.current = key;
                } else if let Some(summary) = self.sessions.iter().find(|s| s.path == path) {
                    let key = self.next_chat;
                    self.next_chat += 1;
                    let mut chat = Chat::from_session(summary);
                    if self.store.show_thinking {
                        for item in &mut chat.items {
                            if let Item::Thinking { open, .. } = item {
                                *open = true;
                            }
                        }
                    }
                    self.chats.insert(key, chat);
                    self.current = key;
                    self.composer = text_editor::Content::new();
                    return self.load_images(key);
                }
                self.composer = text_editor::Content::new();
            }
            Message::AskDelete(path) => self.confirm_delete = Some(path),
            Message::CancelDelete => {
                self.confirm_delete = None;
                self.confirm_delete_project = None;
                self.confirm_bulk = false;
                self.settings.confirm_skill = None;
            }
            Message::ConfirmDelete => {
                if let Some(path) = self.confirm_delete.take() {
                    self.delete_sessions(&[path]);
                }
            }
            Message::ToggleSelecting => {
                self.selecting = !self.selecting;
                self.selected.clear();
                self.confirm_bulk = false;
            }
            Message::Select(path, on) => {
                if on {
                    self.selected.insert(path);
                } else {
                    self.selected.remove(&path);
                }
                self.confirm_bulk = false;
            }
            Message::SelectAll => {
                let visible: Vec<PathBuf> = self
                    .visible_sessions()
                    .into_iter()
                    .map(|session| session.path.clone())
                    .collect();
                if visible.iter().all(|path| self.selected.contains(path)) {
                    self.selected.clear();
                } else {
                    self.selected.extend(visible);
                }
            }
            Message::AskDeleteSelected => self.confirm_bulk = !self.selected.is_empty(),
            Message::ConfirmDeleteSelected => {
                let paths: Vec<PathBuf> = self.selected.iter().cloned().collect();
                self.delete_sessions(&paths);
                self.confirm_bulk = false;
                self.selecting = false;
            }
            Message::ListTab(tab) => {
                self.list_tab = tab;
                self.selected.clear();
                self.confirm_bulk = false;
            }
            Message::ToggleSidebar => {
                self.store.sidebar_hidden = !self.store.sidebar_hidden;
                self.store.save();
            }
            Message::Quit => {
                // Ask every agent to finish at once, then wait for them as
                // they are dropped.
                for chat in self.chats.values_mut() {
                    if let Some(agent) = chat.agent.as_mut() {
                        agent.shutdown();
                    }
                }
                self.chats.clear();
                self.store.save();
                return iced::exit();
            }
            Message::Search(query) => self.search = query,
            Message::Composer(action) => self.composer.perform(action),
            Message::Send => {
                let text = self.composer.text().trim().to_string();
                let chat = self.chat();
                if let (Some(index), false) = (chat.editing, chat.busy) {
                    if !text.is_empty() {
                        // The edited prompt replaces that message and the rest.
                        let kept = chat.items[..index.min(chat.items.len())]
                            .iter()
                            .filter(|item| matches!(item, Item::User(_)))
                            .count();
                        chat.items.truncate(index);
                        chat.rewind = Some(kept);
                        chat.editing = None;
                        self.select = None;
                    }
                }
                if !text.is_empty() && self.start_turn(self.current, &text) {
                    self.composer = text_editor::Content::new();
                }
            }
            Message::EditPrompt(index) => {
                let chat = self.chat();
                if let (Some(Item::User(prompt)), false) = (chat.items.get(index), chat.busy) {
                    let prompt = prompt.clone();
                    chat.editing = Some(index);
                    self.composer = text_editor::Content::with_text(&prompt);
                    self.composer
                        .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
                }
            }
            Message::StopBackground(id) => {
                if let Some(agent) = self.chat().agent.as_mut() {
                    agent.stop_background(id.as_deref());
                }
            }
            Message::CancelEdit => {
                self.chat().editing = None;
                self.composer = text_editor::Content::new();
            }
            Message::Retry => {
                if let Some(text) = self.chat().last_prompt().map(str::to_string) {
                    self.start_turn(self.current, &text);
                }
            }
            Message::Stop => {
                if let Some(agent) = self.chat().agent.as_mut() {
                    agent.cancel();
                }
            }
            Message::Attach => {
                let start = self.chat().cwd.clone();
                return Task::perform(pick_files(start), Message::Attached);
            }
            Message::Attached(paths) => {
                if !paths.is_empty() {
                    let mut text = self.composer.text().trim_end().to_string();
                    for path in paths {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(&format!("[Attached file: {}]", path.display()));
                    }
                    text.push('\n');
                    self.composer = text_editor::Content::with_text(&text);
                    self.composer
                        .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
                }
            }
            Message::Agent(event) => return self.on_agent_event(event),
            Message::PickFolder => {
                let start = self.chat().cwd.clone();
                return Task::perform(pick_folder(start), Message::FolderPicked);
            }
            Message::FolderPicked(Some(folder)) => {
                let chat = self.chat();
                if chat.session_path.is_none() && chat.agent.is_none() {
                    chat.cwd.clone_from(&folder);
                }
                self.store.last_cwd = Some(folder);
                self.store.save();
            }
            Message::FolderPicked(None)
            | Message::ProjectFolderPicked(None)
            | Message::DefaultFolderPicked(None)
            | Message::SkillPicked(None)
            | Message::TaskFolderPicked(None) => {}
            Message::ModelSelected(choice) => {
                let model = store::model_id(&choice);
                let chat = self.chat();
                if let Some(agent) = chat.agent.as_mut() {
                    agent.set_model(&model);
                }
                chat.model = Some(model.clone());
                // The agent saves it as the default, as `/model` does.
                self.default_model = Some(model);
            }
            Message::ModelsListed(listed) => {
                self.listed_models = listed;
                let (_, base) = store::model_choices();
                self.set_models(base);
            }
            Message::Decide(decision) => {
                let chat = self.chat();
                if let (Some(Pending::Permission { id, .. }), Some(agent)) =
                    (chat.pending.take(), chat.agent.as_mut())
                {
                    agent.permission(id, decision);
                }
            }
            Message::Answer(text) => {
                let chat = self.chat();
                if let (Some(Pending::Question { id, .. }), Some(agent)) =
                    (chat.pending.take(), chat.agent.as_mut())
                {
                    agent.answer(id, &text);
                    chat.answer.clear();
                }
            }
            Message::AnswerText(text) => self.chat().answer = text,
            Message::ToggleItem(index) => {
                if let Some(Item::Tool { open, .. } | Item::Thinking { open, .. }) =
                    self.chat().items.get_mut(index)
                {
                    *open = !*open;
                }
            }
            Message::Link(url) => {
                let _ = std::process::Command::new("xdg-open").arg(url).spawn();
            }
            Message::OpenFolder(path) => {
                let _ = std::process::Command::new("xdg-open").arg(path).spawn();
            }
            Message::Copy(text) => return iced::clipboard::write(text),
            Message::ImageLoaded(url, state) => {
                self.images.insert(url, state);
            }
            Message::SelectText(index) => {
                let current = self.current;
                if self
                    .select
                    .as_ref()
                    .is_some_and(|(chat, item, _)| *chat == current && *item == index)
                {
                    self.select = None;
                } else {
                    let raw = match self.chat().items.get(index) {
                        Some(Item::Assistant { raw, .. }) => Some(raw.clone()),
                        Some(Item::User(text)) => Some(text.clone()),
                        _ => None,
                    };
                    self.select =
                        raw.map(|raw| (current, index, text_editor::Content::with_text(&raw)));
                }
            }
            Message::SelectAction(action) => {
                // Read-only: selecting, moving and copying, never editing.
                if !action.is_edit() {
                    if let Some((_, _, content)) = self.select.as_mut() {
                        content.perform(action);
                    }
                }
            }
            Message::SaveImage(url) => {
                let key = url.clone();
                return Task::perform(markdown_view::save_image(url), move |result| {
                    Message::ImageSaved(key.clone(), result)
                });
            }
            Message::ImageSaved(url, result) => {
                self.notice = Some(match &result {
                    Ok(path) => format!("Saved {}", sessions::short_path(path)),
                    Err(error) => format!("Image not saved: {error}"),
                });
                self.saved.insert(url, result);
            }
            Message::NewProject => {
                self.form = ProjectForm::new();
                self.form.path = sessions::short_path(&self.chat().cwd.clone());
                self.screen = Screen::ProjectForm;
            }
            Message::EditProject(index) => {
                if let Some(project) = self.store.projects.get(index) {
                    self.form = ProjectForm {
                        editing: Some(index),
                        name: project.name.clone(),
                        path: project.path.display().to_string(),
                        instructions: text_editor::Content::with_text(&store::read_instructions(
                            &project.path,
                        )),
                        error: None,
                    };
                    self.screen = Screen::ProjectForm;
                }
            }
            Message::AskDeleteProject(index) => self.confirm_delete_project = Some(index),
            Message::ConfirmDeleteProject => {
                if let Some(index) = self.confirm_delete_project.take() {
                    if index < self.store.projects.len() {
                        // The folder, its files and its sessions stay.
                        self.store.projects.remove(index);
                        self.store.save();
                    }
                    self.screen = Screen::Chat;
                }
            }
            Message::ProjectName(name) => self.form.name = name,
            Message::ProjectPath(path) => self.form.path = path,
            Message::ProjectBrowse => {
                let start = expand_path(&self.form.path);
                return Task::perform(pick_folder(start), Message::ProjectFolderPicked);
            }
            Message::ProjectFolderPicked(Some(folder)) => {
                if self.form.name.trim().is_empty() {
                    if let Some(name) = folder.file_name() {
                        self.form.name = name.to_string_lossy().into_owned();
                    }
                }
                self.form.path = folder.display().to_string();
            }
            Message::ProjectInstructions(action) => self.form.instructions.perform(action),
            Message::SaveProject => return self.save_project(),
            Message::CancelProject => self.screen = Screen::Chat,
            Message::ToggleProject(path) => {
                if !self.collapsed_projects.remove(&path) {
                    self.collapsed_projects.insert(path);
                }
            }
            Message::Refresh => {
                self.refresh_sessions();
                let (default_model, models) = store::model_choices();
                self.default_model = default_model;
                self.set_models(models);
                return list_models_task();
            }
            Message::Rescan => {
                if !self.scanning {
                    self.scanning = true;
                    return scan_task();
                }
            }
            Message::Scanned(found) => {
                self.scanning = false;
                let before = self.store.workspaces.len();
                self.store.workspaces.extend(found);
                self.store.scanned_home = true;
                self.store.save();
                self.refresh_sessions();
                let added = self.store.workspaces.len() - before;
                self.notice = Some(if added == 0 {
                    "No new session folders found.".to_string()
                } else {
                    format!("Found sessions in {added} more folder(s).")
                });
            }
            Message::StartRename => {
                let title = self.chat().title.clone();
                self.renaming = Some(title);
                return iced::widget::operation::focus("rename");
            }
            Message::RenameText(title) => self.renaming = Some(title),
            Message::FinishRename => {
                if let Some(title) = self.renaming.take() {
                    let title = title.trim().to_string();
                    let chat = self.chat();
                    if !title.is_empty() {
                        chat.title.clone_from(&title);
                        chat.custom_title = true;
                        // A new chat keeps the name until it is saved ("ready").
                        if let Some(path) = chat.session_path.clone() {
                            self.save_title(path, title);
                        }
                    }
                }
            }
            Message::StartRenameSession(path) => {
                let current = self
                    .sessions
                    .iter()
                    .find(|session| session.path == path)
                    .map(|session| session.title.clone())
                    .unwrap_or_default();
                self.renaming_session = Some((path, current));
                return iced::widget::operation::focus("rename-session");
            }
            Message::RenameSessionText(draft) => {
                if let Some((_, title)) = self.renaming_session.as_mut() {
                    *title = draft;
                }
            }
            Message::FinishRenameSession => {
                if let Some((path, title)) = self.renaming_session.take() {
                    let title = title.trim().to_string();
                    if !title.is_empty() {
                        for chat in self.chats.values_mut() {
                            if chat.session_path.as_ref() == Some(&path) {
                                chat.title.clone_from(&title);
                                chat.custom_title = true;
                            }
                        }
                        self.save_title(path, title);
                    }
                }
            }
            Message::CancelRename => {
                self.renaming = None;
                self.renaming_session = None;
            }
            Message::ToggleTheme => {
                self.store.light_theme = !self.store.light_theme;
                self.store.save();
            }
            Message::Focus(focused) => self.focused = focused,
            Message::Tick => return self.run_due_tasks(),
            Message::OpenSettings => {
                self.settings.reload();
                self.settings.notice = None;
                self.screen = Screen::Settings;
            }
            Message::CloseSettings => self.screen = Screen::Chat,
            Message::SettingsTab(tab) => {
                self.settings.reload();
                self.settings.tab = tab;
                self.settings.notice = None;
            }
            message => return self.update_settings(message),
        }
        Task::none()
    }

    /// The Settings screen's messages.
    pub(super) fn update_settings(&mut self, message: Message) -> Task<Message> {
        let state = &mut self.settings;
        match message {
            Message::DefaultFolderBrowse => {
                let start = self.store.new_chat_folder();
                return Task::perform(pick_folder(start), Message::DefaultFolderPicked);
            }
            Message::DefaultFolderPicked(Some(folder)) => {
                self.store.default_cwd = Some(folder.clone());
                self.store.save();
                // An untouched new chat moves there too.
                let chat = self.chat();
                if chat.items.is_empty() && chat.agent.is_none() && chat.session_path.is_none() {
                    chat.cwd = folder;
                }
            }
            Message::SetNotify(on) => {
                self.store.notify_done = on;
                self.store.save();
            }
            Message::SetRunWhenClosed(on) => match headless::set_timer(on) {
                Ok(()) => {
                    self.store.run_when_closed = on;
                    self.store.save();
                    self.notice = Some(if on {
                        "Scheduled tasks now also run while the app is closed.".to_string()
                    } else {
                        "Scheduled tasks run only while the app is open.".to_string()
                    });
                }
                Err(error) => {
                    self.notice = Some(format!("Could not change the timer: {error}"));
                }
            },
            Message::SetShowThinking(on) => {
                self.store.show_thinking = on;
                self.store.save();
            }
            Message::SetTextSize(size) => {
                self.store.text_size = size.clamp(12, 20);
                self.store.save();
            }
            Message::SkillSource(source) => state.skill_source = source,
            Message::SkillBrowseFolder => {
                return Task::perform(pick_folder(sessions::home_dir()), Message::SkillPicked);
            }
            Message::SkillBrowseFile => {
                return Task::perform(pick_skill_file(), Message::SkillPicked);
            }
            Message::SkillPicked(Some(path)) => state.skill_source = path.display().to_string(),
            Message::InstallSkill => {
                if state.skill_source.trim().is_empty() || state.installing {
                    return Task::none();
                }
                state.installing = true;
                let source = state.skill_source.clone();
                return Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || settings::install_skill(&source))
                            .await
                            .unwrap_or_else(|error| Err(error.to_string()))
                    },
                    Message::SkillInstalled,
                );
            }
            Message::SkillInstalled(result) => {
                state.installing = false;
                state.notice = Some(match result {
                    Ok(names) => {
                        state.skill_source.clear();
                        (true, format!("Installed: {}", names.join(", ")))
                    }
                    Err(error) => (false, format!("Could not install: {error}")),
                });
                state.reload();
            }
            Message::AskDeleteSkill(dir) => state.confirm_skill = Some(dir),
            Message::ConfirmDeleteSkill => {
                if let Some(dir) = state.confirm_skill.take() {
                    state.notice = Some(match settings::delete_skill(&dir) {
                        Ok(()) => (true, format!("Removed {}", sessions::short_path(&dir))),
                        Err(error) => (false, format!("Could not remove it: {error}")),
                    });
                    state.reload();
                }
            }
            Message::McpName(name) => state.mcp_name = name,
            Message::McpTarget(target) => state.mcp_target = target,
            Message::McpEnv(action) => state.mcp_env.perform(action),
            Message::AddMcp => {
                let name = state.mcp_name.trim().to_string();
                state.notice = Some(
                    match settings::add_mcp(&name, &state.mcp_target, &state.mcp_env.text()) {
                        Ok(()) => {
                            state.mcp_name.clear();
                            state.mcp_target.clear();
                            state.mcp_env = text_editor::Content::new();
                            (
                                true,
                                format!("Added {name}. New chats connect to it; open chats keep their tools."),
                            )
                        }
                        Err(error) => (false, error),
                    },
                );
                state.reload();
            }
            Message::RemoveMcp(name) => {
                state.notice = Some(match settings::remove_mcp(&name) {
                    Ok(()) => (true, format!("Removed {name}.")),
                    Err(error) => (false, error),
                });
                state.reload();
            }
            Message::ToggleTool(tool, enabled) => {
                if let Err(error) = settings::set_tool_enabled(&tool, enabled) {
                    state.notice = Some((false, error));
                }
                state.reload();
            }
            Message::TaskName(name) => state.task_name = name,
            Message::TaskSchedule(schedule) => state.task_schedule = schedule,
            Message::TaskFolder(folder) => state.task_folder = folder,
            Message::TaskBrowse => {
                let start = self.store.new_chat_folder();
                return Task::perform(pick_folder(start), Message::TaskFolderPicked);
            }
            Message::TaskFolderPicked(Some(folder)) => {
                state.task_folder = folder.display().to_string();
            }
            Message::TaskPrompt(action) => state.task_prompt.perform(action),
            Message::AddTask => {
                let prompt = state.task_prompt.text().trim().to_string();
                let name = state.task_name.trim().to_string();
                let schedule = state.task_schedule.trim().to_string();
                let error = if name.is_empty() {
                    Some("Give the task a name.".to_string())
                } else if prompt.is_empty() {
                    Some("Write what claw should do.".to_string())
                } else {
                    runtime::scheduler::CronSchedule::parse(&schedule).err()
                };
                if let Some(error) = error {
                    state.notice = Some((false, error));
                    return Task::none();
                }
                let folder = if state.task_folder.trim().is_empty() {
                    self.store.new_chat_folder()
                } else {
                    expand_path(state.task_folder.trim())
                };
                self.store.tasks.push(ScheduledTask {
                    name: name.clone(),
                    schedule,
                    prompt,
                    folder,
                    enabled: true,
                    last_run_ms: Some(sessions::now_ms()),
                });
                self.store.save();
                state.task_name.clear();
                state.task_prompt = text_editor::Content::new();
                state.notice = Some((true, format!("Scheduled \"{name}\".")));
            }
            Message::DeleteTask(index) if index < self.store.tasks.len() => {
                self.store.tasks.remove(index);
                self.store.save();
            }
            Message::ToggleTask(index, on) => {
                if let Some(task) = self.store.tasks.get_mut(index) {
                    task.enabled = on;
                    task.last_run_ms = Some(sessions::now_ms());
                    self.store.save();
                }
            }
            Message::RunTask(index) => {
                if let Some(task) = self.store.tasks.get(index).cloned() {
                    self.run_task(index, &task);
                }
            }
            _ => {}
        }
        Task::none()
    }
}
