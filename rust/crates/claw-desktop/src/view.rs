#[allow(clippy::wildcard_imports)]
use super::*;
// By name: the glob alone leaves them ambiguous with the std macros.
#[allow(unused_imports)]
use iced::widget::{column, row};

impl App {
    // ---------------------------------------------------------------- view

    pub(super) fn view(&self) -> Element<'_, Message> {
        let main = match self.screen {
            Screen::Chat => self.chat_view(),
            Screen::ProjectForm => self.project_form_view(),
            Screen::Settings => self.settings_view(),
        };
        let main = container(main)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|theme: &Theme| container::Style {
                background: Some(theme.palette().background.into()),
                ..container::Style::default()
            });
        if self.store.sidebar_hidden {
            main.into()
        } else {
            row![self.sidebar(), rule::vertical(1), main].into()
        }
    }

    pub(super) fn matches_search(&self, session: &SessionSummary) -> bool {
        let query = self.search.to_lowercase();
        query.is_empty()
            || session.title.to_lowercase().contains(&query)
            || session
                .workspace
                .to_string_lossy()
                .to_lowercase()
                .contains(&query)
    }

    /// The sessions on the current list tab that match the search.
    pub(super) fn visible_sessions(&self) -> Vec<&SessionSummary> {
        let want_app = self.list_tab == ListTab::Chats;
        self.sessions
            .iter()
            .filter(|session| self.is_app_chat(session) == want_app)
            .filter(|session| self.matches_search(session))
            .take(300)
            .collect()
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn sidebar(&self) -> Element<'_, Message> {
        let mut list = Column::new().spacing(2);

        list = list.push(section_header(
            "Projects",
            Some(("+ New", Message::NewProject)),
        ));
        if self.store.projects.is_empty() {
            list = list.push(
                container(
                    text("A project is a folder with its own instructions.")
                        .size(12)
                        .style(theme::muted),
                )
                .padding([0, 6]),
            );
        }
        for (index, project) in self.store.projects.iter().enumerate() {
            let collapsed = self.collapsed_projects.contains(&project.path);
            let arrow = if collapsed { "▸" } else { "▾" };
            let header = row![
                button(text(format!("{arrow}  {}", project.name)).size(14))
                    .style(theme::row_button(false))
                    .width(Length::Fill)
                    .padding([5, 8])
                    .on_press(Message::ToggleProject(project.path.clone())),
                tip(
                    button(text("+").size(15))
                        .style(theme::ghost)
                        .padding([2, 8])
                        .on_press(Message::NewChatIn(project.path.clone())),
                    "New chat in this project",
                    tooltip::Position::Bottom,
                ),
                tip(
                    button(text("⚙").size(13))
                        .style(theme::ghost)
                        .padding([2, 8])
                        .on_press(Message::EditProject(index)),
                    "Project settings",
                    tooltip::Position::Bottom,
                ),
            ]
            .align_y(Alignment::Center);
            list = list.push(header);
            if !collapsed {
                let in_project: Vec<&SessionSummary> = self
                    .sessions
                    .iter()
                    .filter(|session| session.workspace.starts_with(&project.path))
                    .filter(|session| self.matches_search(session))
                    .take(30)
                    .collect();
                if in_project.is_empty() {
                    list = list.push(
                        container(text("No chats yet").size(12).style(theme::muted))
                            .padding([2, 26]),
                    );
                }
                for session in in_project {
                    list = list.push(
                        container(self.session_row(session, false))
                            .padding(iced::Padding::ZERO.left(14)),
                    );
                }
            }
        }

        list = list.push(space::vertical().height(10));
        let tabs = row![
            button(text("Chats").size(13))
                .style(theme::tab(self.list_tab == ListTab::Chats))
                .padding([4, 10])
                .on_press(Message::ListTab(ListTab::Chats)),
            button(text("Terminal sessions").size(13))
                .style(theme::tab(self.list_tab == ListTab::Terminal))
                .padding([4, 10])
                .on_press(Message::ListTab(ListTab::Terminal)),
            space::horizontal(),
            tip(
                button(text(if self.selecting { "Done" } else { "Select" }).size(12))
                    .style(theme::tab(self.selecting))
                    .padding([4, 8])
                    .on_press(Message::ToggleSelecting),
                "Select several to delete",
                tooltip::Position::Bottom,
            ),
        ]
        .spacing(4)
        .align_y(Alignment::Center);
        list = list.push(tabs);
        let visible = self.visible_sessions();
        if self.selecting {
            let all = !visible.is_empty()
                && visible
                    .iter()
                    .all(|session| self.selected.contains(&session.path));
            let mut bar = row![checkbox(all)
                .label(format!("All ({})", visible.len()))
                .size(14)
                .text_size(12)
                .on_toggle(|_| Message::SelectAll)]
            .spacing(6)
            .align_y(Alignment::Center)
            .padding([4, 6]);
            bar = bar.push(space::horizontal());
            let mut delete = button(text(format!("Delete {}", self.selected.len())).size(12))
                .style(button::danger)
                .padding([4, 10]);
            if !self.selected.is_empty() {
                delete = delete.on_press(Message::AskDeleteSelected);
            }
            bar = bar.push(delete);
            list = list.push(bar);
            if self.confirm_bulk {
                list = list.push(
                    container(
                        column![
                            text(format!(
                                "Delete {} chat(s)? Their files are removed for good.",
                                self.selected.len()
                            ))
                            .size(13),
                            row![
                                button(text("Delete").size(13))
                                    .style(button::danger)
                                    .on_press(Message::ConfirmDeleteSelected),
                                button(text("Cancel").size(13))
                                    .style(button::secondary)
                                    .on_press(Message::CancelDelete),
                            ]
                            .spacing(6),
                        ]
                        .spacing(6),
                    )
                    .padding(8)
                    .style(theme::card),
                );
            }
        }
        for session in &visible {
            list = list.push(self.session_row(session, true));
        }
        if visible.is_empty() {
            let empty = match self.list_tab {
                ListTab::Chats => "Chats you start here show up here.",
                ListTab::Terminal => "No terminal sessions found. Use \"Find terminal sessions\".",
            };
            list = list.push(container(text(empty).size(12).style(theme::muted)).padding([4, 6]));
        }

        let top = column![
            row![
                button(
                    row![text("+").size(18), text("New chat").size(15)]
                        .spacing(8)
                        .align_y(Alignment::Center)
                )
                .style(button::primary)
                .width(Length::Fill)
                .padding([8, 12])
                .on_press(Message::NewChat),
                tip(
                    button(text("Incognito").size(13))
                        .style(button::secondary)
                        .padding([10, 10])
                        .on_press(Message::NewIncognito),
                    "Incognito chat: nothing is saved (Ctrl+Shift+N)",
                    tooltip::Position::Bottom,
                ),
            ]
            .spacing(6),
            text_input("Search chats", &self.search)
                .on_input(Message::Search)
                .padding(8)
                .size(14),
        ]
        .spacing(10);

        let scan_label = if self.scanning {
            "Searching…"
        } else {
            "Find terminal sessions"
        };
        let mut scan = button(text(scan_label).size(12))
            .style(theme::ghost)
            .padding([4, 6]);
        if !self.scanning {
            scan = scan.on_press(Message::Rescan);
        }
        let bottom = row![
            scan,
            space::horizontal(),
            button(text("Settings").size(12))
                .style(theme::ghost)
                .padding([4, 6])
                .on_press(Message::OpenSettings),
        ]
        .align_y(Alignment::Center);

        container(
            column![
                top,
                scrollable(list.padding(iced::Padding::ZERO.right(10))).height(Length::Fill),
                bottom
            ]
            .spacing(12),
        )
        .padding(12)
        .width(SIDEBAR_WIDTH)
        .height(Length::Fill)
        .style(theme::sidebar)
        .into()
    }

    pub(super) fn session_row<'a>(
        &'a self,
        session: &'a SessionSummary,
        show_folder: bool,
    ) -> Element<'a, Message> {
        let open = self
            .chats
            .get(&self.current)
            .and_then(|chat| chat.session_path.as_ref())
            == Some(&session.path);
        let running = self
            .chats
            .values()
            .any(|chat| chat.busy && chat.session_path.as_ref() == Some(&session.path));
        if self.confirm_delete.as_ref() == Some(&session.path) {
            return container(
                column![
                    text(format!("Delete \"{}\"?", session.title))
                        .size(13)
                        .wrapping(Wrapping::WordOrGlyph),
                    row![
                        button(text("Delete").size(13))
                            .style(button::danger)
                            .on_press(Message::ConfirmDelete),
                        button(text("Cancel").size(13))
                            .style(button::secondary)
                            .on_press(Message::CancelDelete),
                    ]
                    .spacing(6),
                ]
                .spacing(6),
            )
            .padding(8)
            .style(theme::card)
            .into();
        }
        let app_chat = self.is_app_chat(session);
        let kind = if app_chat { "Chat" } else { "Terminal" };
        let when = sessions::relative_time(session.updated_ms, sessions::now_ms());
        let subtitle = if show_folder {
            format!("{} · {when}", sessions::short_path(&session.workspace))
        } else {
            format!("{kind} · {when}")
        };
        let title = if running {
            format!("● {}", session.title)
        } else {
            session.title.clone()
        };
        // A colored edge tells chats (blue) from terminal sessions (green).
        let edge_color = if app_chat { sol::BLUE } else { sol::GREEN };
        let edge = container(space::horizontal().width(3))
            .height(30)
            .style(move |_: &Theme| container::Style {
                background: Some(edge_color.into()),
                border: iced::border::rounded(2),
                ..container::Style::default()
            });
        let body = column![
            text(title).size(14).wrapping(Wrapping::None),
            text(subtitle)
                .size(11)
                .style(theme::muted)
                .wrapping(Wrapping::None),
        ]
        .spacing(2);
        let content = row![edge, container(body).clip(true).width(Length::Fill)]
            .spacing(8)
            .align_y(Alignment::Center);
        if let Some((path, draft)) = &self.renaming_session {
            if *path == session.path {
                return row![
                    text_input("Chat name", draft)
                        .id("rename-session")
                        .on_input(Message::RenameSessionText)
                        .on_submit(Message::FinishRenameSession)
                        .size(14)
                        .padding(5)
                        .width(Length::Fill),
                    tip(
                        button(text("✓").size(13))
                            .style(theme::ghost)
                            .padding([2, 6])
                            .on_press(Message::FinishRenameSession),
                        "Save the name (Enter)",
                        tooltip::Position::Left,
                    ),
                    tip(
                        button(text("✕").size(12))
                            .style(theme::ghost)
                            .padding([2, 6])
                            .on_press(Message::CancelRename),
                        "Cancel (Esc)",
                        tooltip::Position::Left,
                    ),
                ]
                .spacing(4)
                .align_y(Alignment::Center)
                .into();
            }
        }
        let mut line = row![].align_y(Alignment::Center).spacing(4);
        if self.selecting {
            let checked = self.selected.contains(&session.path);
            let path = session.path.clone();
            line = line.push(
                checkbox(checked)
                    .size(14)
                    .on_toggle(move |on| Message::Select(path.clone(), on)),
            );
        }
        line = line.push(
            button(content)
                .style(theme::row_button(open))
                .width(Length::Fill)
                .padding([5, 6])
                .on_press(Message::OpenSession(session.path.clone())),
        );
        if !self.selecting {
            line = line.push(tip(
                button(text("✎").size(12))
                    .style(theme::ghost)
                    .padding([2, 6])
                    .on_press(Message::StartRenameSession(session.path.clone())),
                "Rename",
                tooltip::Position::Left,
            ));
            line = line.push(tip(
                button(text("✕").size(12))
                    .style(theme::ghost)
                    .padding([2, 6])
                    .on_press(Message::AskDelete(session.path.clone())),
                "Delete chat",
                tooltip::Position::Left,
            ));
        }
        line.into()
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn chat_view(&self) -> Element<'_, Message> {
        let Some(chat) = self.chats.get(&self.current) else {
            return text("").into();
        };
        let theme = self.theme();

        // Header: sidebar toggle, title, badges, folder, model.
        let toggle = tip(
            button(text("☰").size(16))
                .style(theme::ghost)
                .padding([4, 8])
                .on_press(Message::ToggleSidebar),
            if self.store.sidebar_hidden {
                "Show the sidebar (Ctrl+B)"
            } else {
                "Hide the sidebar (Ctrl+B)"
            },
            tooltip::Position::Bottom,
        );
        let folder_label = format!("Folder: {}", sessions::short_path(&chat.cwd));
        let can_change_folder = chat.session_path.is_none() && chat.agent.is_none();
        let mut folder = button(text(folder_label).size(13).wrapping(Wrapping::None))
            .style(button::secondary)
            .padding([5, 10]);
        if can_change_folder {
            folder = folder.on_press(Message::PickFolder);
        }
        let folder: Element<'_, Message> = tip(
            folder,
            if can_change_folder {
                "Working folder: click to change"
            } else {
                "A saved chat keeps the folder it started in"
            },
            tooltip::Position::Bottom,
        )
        .into();
        let selected_model = chat
            .model
            .clone()
            .or_else(|| chat.active_model.clone())
            .or_else(|| self.default_model.clone());
        let model_picker = combo_box(
            &self.model_box,
            "Model (type to filter)",
            selected_model.as_ref(),
            Message::ModelSelected,
        )
        .size(13)
        .width(Length::Fixed(320.0));
        let project = self
            .store
            .project_for(&chat.cwd)
            .map(|project| project.name.clone());
        let title: Element<'_, Message> = match &self.renaming {
            Some(draft) => text_input("Chat title", draft)
                .id("rename")
                .on_input(Message::RenameText)
                .on_submit(Message::FinishRename)
                .size(16)
                .padding(4)
                .width(Length::Fill)
                .into(),
            None => {
                let label = row![
                    container(text(chat.title.clone()).size(17).wrapping(Wrapping::None))
                        .clip(true),
                    text("✎").size(13).style(theme::muted),
                ]
                .spacing(6)
                .align_y(Alignment::Center);
                if chat.incognito {
                    label.into()
                } else {
                    tip(
                        button(label)
                            .style(theme::ghost)
                            .padding([2, 4])
                            .on_press(Message::StartRename),
                        "Rename (Enter saves, Esc cancels)",
                        tooltip::Position::Bottom,
                    )
                    .into()
                }
            }
        };
        let mut title_row = row![toggle, title]
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill);
        if chat.incognito {
            title_row = title_row.push(
                container(text("Incognito").size(12))
                    .padding([2, 10])
                    .style(theme::badge(sol::VIOLET)),
            );
        }
        if let Some(project) = project {
            title_row = title_row.push(
                container(text(project).size(12))
                    .padding([2, 10])
                    .style(theme::badge(sol::CYAN)),
            );
        }
        let header = container(
            row![title_row, folder, model_picker]
                .spacing(10)
                .align_y(Alignment::Center),
        )
        .padding([8, 14]);

        // Conversation.
        let mut items = Column::new().spacing(16).padding([18, 28]).max_width(940);
        if chat.items.is_empty() {
            let (headline, detail) = if chat.incognito {
                (
                    "Incognito chat",
                    format!(
                        "Nothing from this chat is saved: no session file, no history. It is gone when you close the app. Working in {}.",
                        sessions::short_path(&chat.cwd)
                    ),
                )
            } else {
                (
                    "What can claw do for you?",
                    format!(
                        "Working in {}. claw can read and change files here, run commands and search the web; it asks before sudo and anything destructive.",
                        sessions::short_path(&chat.cwd)
                    ),
                )
            };
            items = items.push(
                column![
                    text(headline).size(26).style(theme::accent(sol::BLUE)),
                    text(detail).size(14).style(theme::muted),
                ]
                .spacing(8)
                .padding([60, 0]),
            );
        }
        let last_assistant = chat
            .items
            .iter()
            .rposition(|item| matches!(item, Item::Assistant { .. }));
        for (index, item) in chat.items.iter().enumerate() {
            let retry = !chat.busy && Some(index) == last_assistant;
            items = items.push(self.item_view(index, item, &theme, retry));
        }
        if chat.busy && chat.pending.is_none() {
            let status = match chat.progress {
                Some((done, total)) if total > 0 && done < total => format!(
                    "Reading the prompt: {}% ({} of {} tokens)…",
                    done * 100 / total,
                    done,
                    total
                ),
                _ => "claw is working…".to_string(),
            };
            items = items.push(text(status).size(13).style(theme::muted));
        }
        let conversation = scrollable(container(items).center_x(Length::Fill))
            .anchor_bottom()
            .height(Length::Fill);

        // Waiting for the user.
        let pending: Element<'_, Message> = match &chat.pending {
            Some(Pending::Permission {
                tool,
                command,
                reason,
                ..
            }) => {
                let mut card = column![text(format!("claw wants to run {tool}"))
                    .size(15)
                    .style(theme::accent(sol::YELLOW))]
                .spacing(8);
                if let Some(command) = command {
                    card = card.push(
                        container(
                            text(command.clone())
                                .font(MONO)
                                .size(13)
                                .wrapping(Wrapping::WordOrGlyph),
                        )
                        .padding(8)
                        .width(Length::Fill)
                        .style(theme::code_box),
                    );
                }
                if let Some(reason) = reason {
                    card = card.push(
                        text(reason.clone())
                            .size(13)
                            .style(theme::muted)
                            .wrapping(Wrapping::WordOrGlyph),
                    );
                }
                card = card.push(
                    row![
                        button(text("Allow once"))
                            .style(button::primary)
                            .on_press(Message::Decide("allow")),
                        button(text("Always allow"))
                            .style(button::secondary)
                            .on_press(Message::Decide("always")),
                        button(text("Deny"))
                            .style(button::danger)
                            .on_press(Message::Decide("deny")),
                    ]
                    .spacing(8),
                );
                container(card)
                    .padding(12)
                    .style(theme::card)
                    .width(Length::Fill)
                    .into()
            }
            Some(Pending::Question {
                question, options, ..
            }) => {
                let mut card = column![text(question.clone())
                    .size(15)
                    .wrapping(Wrapping::WordOrGlyph)]
                .spacing(8);
                let mut choices = row![].spacing(8);
                for option in options {
                    choices = choices.push(
                        button(text(option.clone()).size(13))
                            .style(button::secondary)
                            .on_press(Message::Answer(option.clone())),
                    );
                }
                card = card.push(choices);
                card = card.push(
                    row![
                        text_input("Or type an answer", &chat.answer)
                            .on_input(Message::AnswerText)
                            .on_submit(Message::Answer(chat.answer.clone()))
                            .padding(8),
                        button(text("Send")).on_press(Message::Answer(chat.answer.clone())),
                    ]
                    .spacing(8),
                );
                container(card)
                    .padding(12)
                    .style(theme::card)
                    .width(Length::Fill)
                    .into()
            }
            None => space::vertical().height(0).into(),
        };

        // Composer.
        let placeholder = if chat.incognito {
            "Incognito: nothing is saved…"
        } else {
            "Message claw…"
        };
        let editor = text_editor(&self.composer)
            .placeholder(placeholder)
            .on_action(Message::Composer)
            .key_binding(|key_press| {
                let enter = matches!(
                    key_press.key,
                    keyboard::Key::Named(keyboard::key::Named::Enter)
                );
                let focused = matches!(key_press.status, text_editor::Status::Focused { .. });
                if enter && focused && !key_press.modifiers.shift() {
                    Some(text_editor::Binding::Custom(Message::Send))
                } else {
                    text_editor::Binding::from_key_press(key_press)
                }
            })
            .padding(12)
            .size(f32::from(self.store.text_size))
            .min_height(60)
            .max_height(240);
        let action: Element<'_, Message> = if chat.busy {
            button(text("Stop").size(14))
                .style(button::danger)
                .padding([10, 16])
                .on_press(Message::Stop)
                .into()
        } else {
            button(text("Send").size(14))
                .style(button::primary)
                .padding([10, 16])
                .on_press(Message::Send)
                .into()
        };
        let attach = tip(
            button(text("Attach").size(13))
                .style(button::secondary)
                .padding([10, 10])
                .on_press(Message::Attach),
            "Add files to the message",
            tooltip::Position::Top,
        );
        let status = {
            let mut parts = Vec::new();
            if let Some(model) = &chat.active_model {
                parts.push(model.clone());
            }
            if let Some((tokens, window)) = chat.context {
                parts.push(match window {
                    Some(window) => format!(
                        "{:.1}k / {}k context",
                        tokens as f64 / 1000.0,
                        window / 1000
                    ),
                    None => format!("{:.1}k context", tokens as f64 / 1000.0),
                });
            }
            if let Some(notice) = &self.notice {
                parts.push(notice.clone());
            }
            row![
                text(parts.join("  ·  "))
                    .size(12)
                    .style(theme::muted)
                    .width(Length::Fill),
                keys("Enter", 11),
                text("send").size(12).style(theme::muted),
                keys("Shift+Enter", 11),
                text("new line").size(12).style(theme::muted),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
        };
        let background: Element<'_, Message> = if chat.background.is_empty() {
            space::vertical().height(0).into()
        } else {
            let mut jobs = column![row![
                text(format!(
                    "⚙ Running in the background ({})",
                    chat.background.len()
                ))
                .size(12)
                .style(theme::accent(sol::YELLOW))
                .width(Length::Fill),
                button(text("Stop all").size(12))
                    .style(button::danger)
                    .padding([2, 10])
                    .on_press(Message::StopBackground(None)),
            ]
            .align_y(Alignment::Center)]
            .spacing(4);
            for (id, command) in chat.background.iter().take(4) {
                jobs = jobs.push(
                    row![
                        container(
                            text(command.clone())
                                .size(12)
                                .font(MONO)
                                .style(theme::muted)
                                .wrapping(Wrapping::None),
                        )
                        .clip(true)
                        .width(Length::Fill),
                        button(text("Stop").size(11))
                            .style(theme::ghost)
                            .padding([1, 8])
                            .on_press(Message::StopBackground(Some(id.clone()))),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
            }
            container(jobs).padding([6, 10]).style(theme::card).into()
        };
        let editing: Element<'_, Message> = if chat.editing.is_some() {
            row![
                text("✎ Editing a message: sending replaces it and everything after it")
                    .size(12)
                    .style(theme::accent(sol::CYAN))
                    .width(Length::Fill),
                button(text("Cancel").size(12))
                    .style(theme::ghost)
                    .padding([2, 8])
                    .on_press(Message::CancelEdit),
            ]
            .align_y(Alignment::Center)
            .into()
        } else {
            space::vertical().height(0).into()
        };
        let composer = column![
            pending,
            background,
            editing,
            row![attach, editor, action]
                .spacing(8)
                .align_y(Alignment::End),
            status,
        ]
        .spacing(8)
        .padding([10, 28])
        .max_width(996);

        column![
            header,
            rule::horizontal(1),
            conversation,
            container(composer).center_x(Length::Fill),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    /// The message at `index` as selectable text, when it is switched to that.
    pub(super) fn selectable(&self, index: usize, size: f32) -> Option<Element<'_, Message>> {
        let (chat, item, content) = self.select.as_ref()?;
        (*chat == self.current && *item == index).then(|| {
            text_editor(content)
                .on_action(Message::SelectAction)
                .size(size)
                .wrapping(Wrapping::WordOrGlyph)
                .into()
        })
    }

    pub(super) fn select_button(&self, index: usize) -> Element<'_, Message> {
        let selecting = self
            .select
            .as_ref()
            .is_some_and(|(chat, item, _)| *chat == self.current && *item == index);
        tip(
            button(
                text(if selecting { "Done" } else { "Select text" })
                    .size(11)
                    .style(theme::muted),
            )
            .style(theme::ghost)
            .padding([2, 6])
            .on_press(Message::SelectText(index)),
            if selecting {
                "Back to the formatted view"
            } else {
                "Show as plain text you can select with the mouse (Ctrl+C copies). Double-click a message does the same"
            },
            tooltip::Position::Top,
        )
        .into()
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn item_view<'a>(
        &'a self,
        index: usize,
        item: &'a Item,
        theme: &Theme,
        retry: bool,
    ) -> Element<'a, Message> {
        let size = f32::from(self.store.text_size);
        match item {
            Item::User(text_content) => {
                let body: Element<'a, Message> = match self.selectable(index, size) {
                    Some(editor) => editor,
                    None => text(text_content.as_str())
                        .size(size)
                        .wrapping(Wrapping::WordOrGlyph)
                        .into(),
                };
                let busy = self.chats.get(&self.current).is_some_and(|chat| chat.busy);
                let mut edit = button(text("Edit").size(11).style(theme::muted))
                    .style(theme::ghost)
                    .padding([2, 6]);
                if !busy {
                    edit = edit.on_press(Message::EditPrompt(index));
                }
                column![
                    row![
                        space::horizontal().width(Length::FillPortion(1)),
                        mouse_area(
                            container(body)
                                .padding([10, 14])
                                .style(theme::user_bubble)
                                .max_width(700),
                        )
                        .on_double_click(Message::SelectText(index)),
                    ],
                    row![
                        space::horizontal(),
                        button(text("Copy").size(11).style(theme::muted))
                            .style(theme::ghost)
                            .padding([2, 6])
                            .on_press(Message::Copy(text_content.clone())),
                        tip(
                            edit,
                            "Change this message and send it again; the replies after it are replaced",
                            tooltip::Position::Top,
                        ),
                        self.select_button(index),
                    ]
                    .spacing(4),
                ]
                .spacing(2)
                .into()
            }
            Item::Assistant { content, raw } => {
                let palette = theme.palette();
                let style = markdown::Style {
                    font: Font::default(),
                    inline_code_highlight: iced::advanced::text::Highlight {
                        background: theme::code_color(theme).into(),
                        border: iced::border::rounded(4),
                    },
                    inline_code_padding: iced::Padding::from([0, 3]),
                    inline_code_color: if theme::is_light(theme) {
                        sol::MAGENTA
                    } else {
                        sol::CYAN
                    },
                    inline_code_font: MONO,
                    code_block_font: MONO,
                    link_color: palette.primary,
                };
                let mut settings = markdown::Settings::with_text_size(size, style);
                settings.code_size = (size - 1.5).into();
                settings.h1_size = (size * 1.6).into();
                settings.h2_size = (size * 1.4).into();
                settings.h3_size = (size * 1.2).into();
                let viewer = markdown_view::Viewer {
                    images: &self.images,
                    saved: &self.saved,
                    highlights: &self.highlights,
                    light: theme::is_light(theme),
                };
                let mut actions = row![
                    button(text("Copy").size(11).style(theme::muted))
                        .style(theme::ghost)
                        .padding([2, 6])
                        .on_press(Message::Copy(raw.clone())),
                    self.select_button(index),
                ]
                .spacing(4);
                if retry {
                    actions = actions.push(
                        button(text("Retry").size(11).style(theme::muted))
                            .style(theme::ghost)
                            .padding([2, 6])
                            .on_press(Message::Retry),
                    );
                }
                let body = self.selectable(index, size).unwrap_or_else(|| {
                    mouse_area(markdown::view_with(content.items(), settings, &viewer))
                        .on_double_click(Message::SelectText(index))
                        .into()
                });
                column![body, actions].spacing(4).into()
            }
            Item::Thinking {
                text: thought,
                open,
            } => {
                let header = button(
                    text(if *open {
                        "▾ Thinking"
                    } else {
                        "▸ Thinking"
                    })
                    .size(13)
                    .style(theme::accent(sol::VIOLET)),
                )
                .style(theme::ghost)
                .padding([2, 4])
                .on_press(Message::ToggleItem(index));
                if *open {
                    column![
                        header,
                        container(
                            text(thought.as_str())
                                .size(13)
                                .style(theme::muted)
                                .wrapping(Wrapping::WordOrGlyph)
                        )
                        .padding(iced::Padding::ZERO.left(12))
                    ]
                    .spacing(6)
                    .into()
                } else {
                    header.into()
                }
            }
            Item::Tool {
                name,
                input,
                output,
                is_error,
                open,
            } => {
                let (state, state_color) = match (output, is_error) {
                    (None, _) => ("running", sol::YELLOW),
                    (Some(_), true) => ("failed", sol::RED),
                    (Some(_), false) => ("done", sol::GREEN),
                };
                let arrow = if *open { "▾" } else { "▸" };
                let summary = sessions::tool_summary(name, input);
                let header = button(
                    row![
                        text(arrow).size(12).style(theme::muted),
                        text(name.clone())
                            .size(13)
                            .font(MONO)
                            .style(theme::accent(sol::BLUE)),
                        container(
                            text(summary)
                                .size(13)
                                .font(MONO)
                                .style(theme::muted)
                                .wrapping(Wrapping::None),
                        )
                        .clip(true)
                        .width(Length::Fill),
                        text(state).size(12).style(theme::accent(state_color)),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                )
                .style(theme::ghost)
                .width(Length::Fill)
                .padding([5, 8])
                .on_press(Message::ToggleItem(index));
                let mut block = column![header].spacing(4);
                if *open {
                    let shown = output.clone().unwrap_or_else(|| "running…".to_string());
                    let body = column![
                        colored_output(&shown, size - 2.0),
                        row![
                            space::horizontal(),
                            button(text("Copy").size(11))
                                .style(theme::ghost)
                                .padding([2, 6])
                                .on_press(Message::Copy(shown.clone())),
                        ],
                    ];
                    block = block.push(container(body).padding(10).width(Length::Fill).style(
                        if *is_error {
                            theme::error_box
                        } else {
                            theme::code_box
                        },
                    ));
                }
                container(block)
                    .style(theme::card)
                    .padding(3)
                    .width(Length::Fill)
                    .into()
            }
            Item::Notice(notice) => text(notice.as_str()).size(12).style(theme::muted).into(),
            Item::Error(error) => container(
                text(error.as_str())
                    .size(13)
                    .wrapping(Wrapping::WordOrGlyph),
            )
            .padding(10)
            .width(Length::Fill)
            .style(theme::error_box)
            .into(),
        }
    }

    pub(super) fn project_form_view(&self) -> Element<'_, Message> {
        let form = &self.form;
        let heading = if form.editing.is_some() {
            "Project settings"
        } else {
            "New project"
        };
        let mut content = column![
            row![sidebar_toggle(self.store.sidebar_hidden), text(heading).size(24)]
                .spacing(8)
                .align_y(Alignment::Center),
            text("A project is a working folder. Its instructions are saved in <folder>/.claw/instructions.md, so claw follows them in every chat there, in the app and in the terminal.")
                .size(13)
                .style(theme::muted),
            text("Name").size(14),
            text_input("My project", &form.name)
                .on_input(Message::ProjectName)
                .padding(8),
            text("Folder (created if it does not exist)").size(14),
            row![
                text_input("~/ws/my-project", &form.path)
                    .on_input(Message::ProjectPath)
                    .padding(8),
                button(text("Browse…")).style(button::secondary).on_press(Message::ProjectBrowse),
            ]
            .spacing(8),
            text("Instructions (optional)").size(14),
            text_editor(&form.instructions)
                .placeholder("How claw should work here: conventions, commands to run, things to avoid…")
                .on_action(Message::ProjectInstructions)
                .padding(10)
                .height(220),
        ]
        .spacing(10)
        .max_width(760);
        if let Some(error) = &form.error {
            content = content.push(text(error.clone()).style(text::danger));
        }
        let mut buttons = row![
            button(text(if form.editing.is_some() {
                "Save"
            } else {
                "Create project"
            }))
            .style(button::primary)
            .on_press(Message::SaveProject),
            button(text("Cancel"))
                .style(button::secondary)
                .on_press(Message::CancelProject),
        ]
        .spacing(8);
        if let Some(index) = form.editing {
            buttons = buttons.push(space::horizontal());
            if self.confirm_delete_project == Some(index) {
                buttons =
                    buttons.push(text("Remove from the app? The folder and chats stay.").size(13));
                buttons = buttons.push(
                    button(text("Remove"))
                        .style(button::danger)
                        .on_press(Message::ConfirmDeleteProject),
                );
                buttons = buttons.push(
                    button(text("Keep"))
                        .style(button::secondary)
                        .on_press(Message::CancelDelete),
                );
            } else {
                buttons = buttons.push(
                    button(text("Remove project"))
                        .style(button::danger)
                        .on_press(Message::AskDeleteProject(index)),
                );
            }
        }
        content = content.push(buttons);
        scrollable(container(content).padding(32).center_x(Length::Fill))
            .height(Length::Fill)
            .width(Length::Fill)
            .into()
    }

    pub(super) fn settings_view(&self) -> Element<'_, Message> {
        let state = &self.settings;
        let mut tabs = row![].spacing(4);
        for tab in SettingsTab::ALL {
            tabs = tabs.push(
                button(text(tab.label()).size(14))
                    .style(theme::tab(state.tab == tab))
                    .padding([6, 12])
                    .on_press(Message::SettingsTab(tab)),
            );
        }
        let body = match state.tab {
            SettingsTab::General => self.general_settings(),
            SettingsTab::Skills => self.skills_settings(),
            SettingsTab::Mcp => self.mcp_settings(),
            SettingsTab::Tools => self.tools_settings(),
            SettingsTab::Schedule => self.schedule_settings(),
        };
        let mut content = column![
            row![
                sidebar_toggle(self.store.sidebar_hidden),
                text("Settings").size(24),
                space::horizontal(),
                button(text("Back to chat"))
                    .style(button::secondary)
                    .on_press(Message::CloseSettings),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            tabs,
            rule::horizontal(1),
        ]
        .spacing(12)
        .max_width(860);
        if let Some((ok, notice)) = &state.notice {
            content = content.push(
                container(
                    text(notice.clone())
                        .size(13)
                        .wrapping(Wrapping::WordOrGlyph),
                )
                .padding(8)
                .width(Length::Fill)
                .style(if *ok { theme::card } else { theme::error_box }),
            );
        }
        content = content.push(body);
        scrollable(container(content).padding(28).center_x(Length::Fill))
            .height(Length::Fill)
            .width(Length::Fill)
            .into()
    }

    pub(super) fn general_settings(&self) -> Element<'_, Message> {
        let folder = sessions::short_path(&self.store.new_chat_folder());
        column![
            setting_title("Default folder for new chats"),
            text("Projects and the folder button override it per chat. ~/ws/tmp is a RAM disk: good for scratch work, emptied on reboot.")
                .size(13)
                .style(theme::muted),
            row![
                container(text(folder).font(MONO).size(13))
                    .padding(8)
                    .style(theme::code_box),
                button(text("Change…"))
                    .style(button::secondary)
                    .on_press(Message::DefaultFolderBrowse),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            setting_title("Appearance"),
            row![
                text(if self.store.light_theme {
                    "Solarized light"
                } else {
                    "Solarized dark"
                })
                .size(14),
                button(text("Switch theme").size(13))
                    .style(button::secondary)
                    .on_press(Message::ToggleTheme),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
            row![
                text(format!("Text size: {}", self.store.text_size)).size(14),
                button(text("A−").size(13))
                    .style(button::secondary)
                    .on_press(Message::SetTextSize(self.store.text_size.saturating_sub(1))),
                button(text("A+").size(13))
                    .style(button::secondary)
                    .on_press(Message::SetTextSize(self.store.text_size + 1)),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            setting_title("Replies"),
            toggler(self.store.notify_done)
                .label("Notify me when a reply finishes or claw needs approval while I am elsewhere")
                .on_toggle(Message::SetNotify),
            toggler(self.store.show_thinking)
                .label("Show the model's thinking expanded")
                .on_toggle(Message::SetShowThinking),
            setting_title("Keyboard"),
            container(
                column(SHORTCUTS.iter().map(|(combo, label)| {
                    row![
                        container(keys(combo, 13)).width(Length::Fixed(190.0)),
                        text(*label).size(13),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center)
                    .into()
                }))
                .spacing(10),
            )
            .padding([12, 14])
            .style(theme::card),
        ]
        .spacing(10)
        .into()
    }

    pub(super) fn skills_settings(&self) -> Element<'_, Message> {
        let state = &self.settings;
        let mut install = button(text(if state.installing {
            "Installing…"
        } else {
            "Install"
        }))
        .style(button::primary);
        if !state.installing {
            install = install.on_press(Message::InstallSkill);
        }
        let mut list = column![
            setting_title("Install a skill"),
            text("A skill is a folder with a SKILL.md that tells claw how to do one kind of task. Install from a folder, a SKILL.md or .md file, a .zip/.skill archive, or a git URL. Skills go to ~/.claw/skills and work in the terminal too.")
                .size(13)
                .style(theme::muted),
            row![
                text_input("Folder, file or https://github.com/… URL", &state.skill_source)
                    .on_input(Message::SkillSource)
                    .on_submit(Message::InstallSkill)
                    .padding(8),
                button(text("Folder…"))
                    .style(button::secondary)
                    .on_press(Message::SkillBrowseFolder),
                button(text("File…"))
                    .style(button::secondary)
                    .on_press(Message::SkillBrowseFile),
                install,
            ]
            .spacing(8),
            row![
                setting_title(&format!("Installed ({})", state.skills.len())),
                space::horizontal(),
                button(text("Open skills folder").size(13))
                    .style(theme::ghost)
                    .on_press(Message::OpenFolder(settings::skills_dir())),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(10);
        if state.skills.is_empty() {
            list = list.push(
                text("No skills installed yet.")
                    .size(13)
                    .style(theme::muted),
            );
        }
        for skill in &state.skills {
            let confirming = state.confirm_skill.as_ref() == Some(&skill.dir);
            let actions: Element<'_, Message> = if confirming {
                row![
                    button(text("Remove").size(13))
                        .style(button::danger)
                        .on_press(Message::ConfirmDeleteSkill),
                    button(text("Keep").size(13))
                        .style(button::secondary)
                        .on_press(Message::CancelDelete),
                ]
                .spacing(6)
                .into()
            } else {
                row![
                    button(text("Open").size(13))
                        .style(theme::ghost)
                        .on_press(Message::OpenFolder(skill.dir.clone())),
                    button(text("Remove").size(13))
                        .style(theme::ghost)
                        .on_press(Message::AskDeleteSkill(skill.dir.clone())),
                ]
                .spacing(6)
                .into()
            };
            list = list.push(
                container(
                    row![
                        column![
                            text(skill.name.clone())
                                .size(15)
                                .style(theme::accent(sol::BLUE)),
                            text(skill.description.clone())
                                .size(13)
                                .wrapping(Wrapping::WordOrGlyph),
                            text(sessions::short_path(&skill.dir))
                                .size(11)
                                .style(theme::muted),
                        ]
                        .spacing(3)
                        .width(Length::Fill),
                        actions,
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                )
                .padding(10)
                .style(theme::card),
            );
        }
        list.into()
    }

    pub(super) fn mcp_settings(&self) -> Element<'_, Message> {
        let state = &self.settings;
        let mut list = column![
            setting_title("Connect an MCP server"),
            text("MCP servers give claw more tools (databases, browsers, APIs). They are saved in ~/.claw/settings.json, so the terminal claw uses them too. New chats connect to them.")
                .size(13)
                .style(theme::muted),
            row![
                text_input("Name, e.g. filesystem", &state.mcp_name)
                    .on_input(Message::McpName)
                    .padding(8)
                    .width(Length::FillPortion(1)),
                text_input("Command (npx -y @modelcontextprotocol/server-filesystem ~/ws) or https:// URL", &state.mcp_target)
                    .on_input(Message::McpTarget)
                    .padding(8)
                    .width(Length::FillPortion(3)),
            ]
            .spacing(8),
            text_editor(&state.mcp_env)
                .placeholder("Optional: environment, one KEY=value per line (for a URL: headers, one Name: value per line)")
                .on_action(Message::McpEnv)
                .padding(8)
                .height(80),
            row![button(text("Add server"))
                .style(button::primary)
                .on_press(Message::AddMcp)],
            setting_title(&format!("Servers ({})", state.mcp.len())),
        ]
        .spacing(10);
        if state.mcp.is_empty() {
            list = list.push(text("No MCP servers yet.").size(13).style(theme::muted));
        }
        for server in &state.mcp {
            list = list.push(
                container(
                    row![
                        column![
                            row![
                                text(server.name.clone())
                                    .size(15)
                                    .style(theme::accent(sol::BLUE)),
                                container(
                                    text(if server.remote { "remote" } else { "local" }).size(11)
                                )
                                .padding([1, 8])
                                .style(theme::badge(
                                    if server.remote {
                                        sol::MAGENTA
                                    } else {
                                        sol::GREEN
                                    }
                                )),
                            ]
                            .spacing(8)
                            .align_y(Alignment::Center),
                            text(server.summary.clone())
                                .font(MONO)
                                .size(12)
                                .style(theme::muted)
                                .wrapping(Wrapping::WordOrGlyph),
                        ]
                        .spacing(3)
                        .width(Length::Fill),
                        button(text("Remove").size(13))
                            .style(theme::ghost)
                            .on_press(Message::RemoveMcp(server.name.clone())),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                )
                .padding(10)
                .style(theme::card),
            );
        }
        list.into()
    }

    pub(super) fn tools_settings(&self) -> Element<'_, Message> {
        let state = &self.settings;
        let mut list = column![
            setting_title("Built-in tools"),
            text("Turn a tool off and claw no longer sees or uses it (saved as permissions.deniedTools in ~/.claw/settings.json; applies to new chats and the terminal). Approval rules for commands stay as they are.")
                .size(13)
                .style(theme::muted),
        ]
        .spacing(8);
        for (tool, description) in settings::tools() {
            let enabled = !state.denied.contains(&tool);
            let name = tool.clone();
            list = list.push(
                container(
                    row![
                        column![
                            text(tool).font(MONO).size(14),
                            text(description).size(12).style(theme::muted),
                        ]
                        .spacing(2)
                        .width(Length::Fill),
                        toggler(enabled).on_toggle(move |on| Message::ToggleTool(name.clone(), on)),
                    ]
                    .align_y(Alignment::Center),
                )
                .padding([6, 10])
                .style(theme::card),
            );
        }
        list.into()
    }

    pub(super) fn schedule_settings(&self) -> Element<'_, Message> {
        let state = &self.settings;
        let mut list = column![
            setting_title("Schedule a task"),
            toggler(self.store.run_when_closed)
                .label("Run while the app is closed too (a systemd user timer runs due tasks with claw and notifies you)")
                .on_toggle(Message::SetRunWhenClosed),
            text("claw runs the prompt in a new chat on schedule while this app is open; with the switch above on, a timer runs it while the app is closed (results in the task folder's sessions and ~/.claw/scheduled-tasks.log). The schedule is cron: minute hour day month weekday. Examples: \"0 9 * * *\" every day at 9:00, \"*/30 * * * *\" every 30 minutes, \"0 18 * * 1-5\" weekdays at 18:00, or @hourly / @daily / @weekly.")
                .size(13)
                .style(theme::muted),
            row![
                text_input("Name, e.g. Morning update check", &state.task_name)
                    .on_input(Message::TaskName)
                    .padding(8)
                    .width(Length::FillPortion(2)),
                text_input("0 9 * * *", &state.task_schedule)
                    .on_input(Message::TaskSchedule)
                    .font(MONO)
                    .padding(8)
                    .width(Length::FillPortion(1)),
            ]
            .spacing(8),
            row![
                text_input(
                    &format!("Folder (default {})", sessions::short_path(&self.store.new_chat_folder())),
                    &state.task_folder
                )
                .on_input(Message::TaskFolder)
                .padding(8),
                button(text("Browse…"))
                    .style(button::secondary)
                    .on_press(Message::TaskBrowse),
            ]
            .spacing(8),
            text_editor(&state.task_prompt)
                .placeholder("What claw should do, e.g. \"Check for Gentoo news and pending updates (pretend run only) and summarise them.\"")
                .on_action(Message::TaskPrompt)
                .padding(8)
                .height(100),
            row![button(text("Add task"))
                .style(button::primary)
                .on_press(Message::AddTask)],
            setting_title(&format!("Tasks ({})", self.store.tasks.len())),
        ]
        .spacing(10);
        if self.store.tasks.is_empty() {
            list = list.push(text("No scheduled tasks yet.").size(13).style(theme::muted));
        }
        for (index, task) in self.store.tasks.iter().enumerate() {
            let last = task
                .last_run_ms
                .map(|ms| sessions::relative_time(ms, sessions::now_ms()))
                .unwrap_or_else(|| "never".to_string());
            list = list.push(
                container(
                    row![
                        column![
                            row![
                                text(task.name.clone())
                                    .size(15)
                                    .style(theme::accent(sol::BLUE)),
                                container(text(task.schedule.clone()).font(MONO).size(11))
                                    .padding([1, 8])
                                    .style(theme::badge(sol::ORANGE)),
                            ]
                            .spacing(8)
                            .align_y(Alignment::Center),
                            text(task.prompt.clone())
                                .size(13)
                                .wrapping(Wrapping::WordOrGlyph),
                            text(format!(
                                "{} · last run {last}",
                                sessions::short_path(&task.folder)
                            ))
                            .size(11)
                            .style(theme::muted),
                        ]
                        .spacing(3)
                        .width(Length::Fill),
                        toggler(task.enabled).on_toggle(move |on| Message::ToggleTask(index, on)),
                        button(text("Run now").size(13))
                            .style(theme::ghost)
                            .on_press(Message::RunTask(index)),
                        button(text("Delete").size(13))
                            .style(theme::ghost)
                            .on_press(Message::DeleteTask(index)),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                )
                .padding(10)
                .style(theme::card),
            );
        }
        list.into()
    }
}

pub(super) fn sidebar_toggle(hidden: bool) -> Element<'static, Message> {
    tip(
        button(text("☰").size(16))
            .style(theme::ghost)
            .padding([4, 8])
            .on_press(Message::ToggleSidebar),
        if hidden {
            "Show the sidebar (Ctrl+B)"
        } else {
            "Hide the sidebar (Ctrl+B)"
        },
        tooltip::Position::Bottom,
    )
    .into()
}

/// A hover hint in a bubble (iced draws a bare tooltip as text with no
/// background, over whatever is below it).
pub(super) fn tip<'a>(
    content: impl Into<Element<'a, Message>>,
    label: impl Into<String>,
    position: tooltip::Position,
) -> tooltip::Tooltip<'a, Message> {
    tooltip(
        content,
        container(text(label.into()).size(12))
            .padding([5, 10])
            .style(theme::tooltip_bubble),
        position,
    )
    .gap(6)
}

/// The app's keyboard shortcuts, listed under Keyboard in the general settings.
pub(super) const SHORTCUTS: &[(&str, &str)] = &[
    ("Enter", "Send the message"),
    ("Shift+Enter", "New line in the message"),
    ("Ctrl+N", "New chat"),
    ("Ctrl+Shift+N", "New incognito chat"),
    ("Ctrl+B", "Show or hide the sidebar"),
    ("Ctrl+,", "Settings"),
    (
        "Ctrl+Q",
        "Quit (ends the chats' agents; the local model server stops when no claw uses it)",
    ),
];

/// A shortcut such as `Ctrl+Shift+N` drawn as one keycap per key.
pub(super) fn keys(combo: &str, size: u32) -> Element<'static, Message> {
    let caps = combo.split('+').map(|key| {
        // `Ctrl+,` splits into "Ctrl" and ","; a lone "+" key stays itself.
        let key = if key.is_empty() { "+" } else { key };
        container(text(key.to_string()).font(MONO).size(size))
            .padding([2, 7])
            .style(theme::keycap)
            .into()
    });
    row(caps).spacing(4).align_y(Alignment::Center).into()
}

pub(super) fn setting_title(label: &str) -> Element<'static, Message> {
    container(
        text(label.to_string())
            .size(16)
            .style(theme::accent(sol::YELLOW)),
    )
    .padding(iced::Padding::ZERO.top(8))
    .into()
}

pub(super) fn section_header(
    label: &str,
    action: Option<(&str, Message)>,
) -> Element<'static, Message> {
    let mut header = row![text(label.to_uppercase()).size(11).style(theme::muted)]
        .align_y(Alignment::Center)
        .padding([4, 6]);
    if let Some((label, message)) = action {
        header = header.push(space::horizontal());
        header = header.push(
            button(text(label.to_string()).size(12))
                .style(theme::ghost)
                .padding([2, 6])
                .on_press(message),
        );
    }
    header.into()
}

/// Tool output with diff lines, errors and the exit status colored.
pub(super) fn colored_output(output: &str, size: f32) -> Element<'static, Message> {
    let lines: Vec<&str> = output.lines().take(2000).collect();
    let spans: Vec<iced::widget::text::Span<'static, ()>> = lines
        .iter()
        .flat_map(|line| {
            let lower = line.to_ascii_lowercase();
            let color = if line.starts_with("+++") || line.starts_with("---") {
                Some(sol::BASE1)
            } else if line.starts_with('+') {
                Some(sol::GREEN)
            } else if line.starts_with('-') {
                Some(sol::RED)
            } else if line.starts_with("@@") {
                Some(sol::VIOLET)
            } else if line.starts_with("[exit code 0]") {
                Some(sol::GREEN)
            } else if line.starts_with("[exit code") || line.starts_with("[stderr]") {
                Some(sol::ORANGE)
            } else if line.starts_with("[claw]") || line.starts_with("[sandbox]") {
                Some(sol::YELLOW)
            } else if lower.contains("error") || lower.starts_with("!!!") {
                Some(sol::RED)
            } else if lower.contains("warning") {
                Some(sol::YELLOW)
            } else {
                None
            };
            let mut first = span(line.to_string());
            if let Some(color) = color {
                first = first.color(color);
            }
            [first, span("\n")]
        })
        .collect();
    rich_text(spans)
        .font(MONO)
        .size(size)
        .wrapping(Wrapping::WordOrGlyph)
        .into()
}
