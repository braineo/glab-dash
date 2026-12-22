use crate::ui::components::centered_rect;
use glab_core::domain::Item;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::prelude::Widget;

use crate::keybindings;
use crate::ui::components::input::CommentTarget;
use crate::ui::components::{chord_popup, confirm_dialog, error_popup, help, label_editor, picker};
use crate::ui::views::{dashboard, issue_detail, issue_list, mr_detail, mr_list, planning};

use super::{App, Overlay, View};

impl App {
    pub fn render(&mut self, frame: &mut Frame) {
        let area = frame.area();
        // The theme's own background over the whole frame, so a light theme
        // stays legible in a dark terminal and the reverse.
        frame.render_widget(
            ratatui::widgets::Block::default().style(
                ratatui::style::Style::default()
                    .bg(crate::ui::styles::base())
                    .fg(crate::ui::styles::text()),
            ),
            area,
        );
        let chunks = Layout::vertical([
            Constraint::Length(1), // Tab bar
            Constraint::Min(1),    // Main content
            Constraint::Length(1), // Status bar
        ])
        .split(area);

        crate::ui::components::tab_bar::render(frame, chunks[0], self.ui.view);

        let ctx = crate::ui::RenderCtx {
            label_colors: &self.data.label_color_map,
        };

        match self.ui.view {
            View::Dashboard => {
                let current_iter = self.ui.views.planning.current_iteration.as_ref();
                dashboard::render(
                    frame,
                    chunks[1],
                    &self.ctx.config,
                    self.ui.active_team,
                    &self.data.issues,
                    &self.data.mrs,
                    self.ui.loading,
                    &mut self.ui.views.board,
                    current_iter,
                    self.ui.views.health.as_mut(),
                    &self.data.unplanned_work_cache,
                );
            }
            View::IssueList => {
                issue_list::render(
                    frame,
                    chunks[1],
                    &mut self.ui.views.issue_list,
                    &self.data.issues,
                    &ctx,
                );
            }
            View::IssueDetail => {
                if let Some(item) = self.current_detail_issue().cloned() {
                    let related = self.data.related_of(item.gid());
                    issue_detail::render(
                        frame,
                        chunks[1],
                        &item,
                        related,
                        &mut self.ui.views.issue_detail,
                        &ctx,
                    );
                }
            }
            View::MrList => {
                mr_list::render(
                    frame,
                    chunks[1],
                    &mut self.ui.views.mr_list,
                    &self.data.mrs,
                    &ctx,
                );
            }
            View::MrDetail => {
                if let Some(item) = self.current_detail_mr().cloned() {
                    let related = self.data.related_of(item.gid());
                    mr_detail::render(
                        frame,
                        chunks[1],
                        &item,
                        related,
                        &mut self.ui.views.mr_detail,
                        &ctx,
                    );
                }
            }
            View::Planning => {
                planning::render(
                    frame,
                    chunks[1],
                    &mut self.ui.views.planning,
                    &self.data.issues,
                    &self.ctx.config,
                    self.ui.active_team,
                    &ctx,
                );
            }
        }

        let team_name = self.active_team().map_or("all", |t| t.name.as_str());
        let view_name = match self.ui.view {
            View::Dashboard => "Dashboard",
            View::IssueList => "Issues",
            View::IssueDetail => "Issue Detail",
            View::MrList => "Merge Requests",
            View::MrDetail => "MR Detail",
            View::Planning => "Planning",
        };
        let item_count = match self.ui.view {
            View::IssueList => self.ui.views.issue_list.list.len(),
            View::MrList => self.ui.views.mr_list.list.len(),
            View::Planning => self
                .ui
                .views
                .planning
                .columns
                .iter()
                .map(|c| c.list.len())
                .sum(),
            _ => {
                let scope = self.ctx.config.scope(self.ui.active_team);
                let issues = self.data.issues.iter();
                let mrs = self.data.mrs.iter();
                issues
                    .filter(|i| i.is_open() && scope.owns_issue(i))
                    .count()
                    + mrs.filter(|m| m.is_open() && scope.owns_mr(m)).count()
            }
        };
        // The same chain help reads, so a hint names the action the key fires.
        let binding_hints: Vec<(&str, &str)> =
            keybindings::active_bindings(&self.contextual_groups())
                .into_iter()
                .flat_map(|(_, bindings)| bindings)
                .filter(|b| b.visible_in_help())
                .take(8)
                .map(|b| (b.label, b.description))
                .collect();
        let hints = binding_hints.as_slice();
        crate::ui::components::status_bar::render(
            frame,
            chunks[2],
            &crate::ui::components::status_bar::StatusBarProps {
                view_name,
                team_name,
                item_count,
                loading: self.ui.loading,
                error: self.ui.error.as_deref(),
                notice: self.ui.notice.as_deref(),
                last_fetched_at: self.ui.last_fetched_at,
                last_fetch_ms: self.ui.last_fetch_ms,
                background: self.show_background_work(),
                hints,
            },
        );

        let chain = self.active_groups();

        match &mut self.ui.overlay {
            Overlay::None => {}
            Overlay::Help => {
                help::render(frame, area, &chain);
            }
            Overlay::Confirm { title, message, .. } => {
                confirm_dialog::render(frame, area, title, message);
            }
            Overlay::Picker { state, .. } => {
                picker::render(frame, area, state, &ctx);
            }
            Overlay::CommentInput {
                input,
                autocomplete,
                target,
            } => {
                let popup = centered_rect(60, 40, area);
                ratatui::widgets::Clear.render(popup, frame.buffer_mut());
                let title = match target {
                    CommentTarget::Reply(_) => "Reply (C-⏎ submit, C-s search)",
                    CommentTarget::Edit(_) => "Edit (C-⏎ submit, C-s search)",
                    CommentTarget::NewThread => "Comment (C-⏎ submit, C-s search)",
                };
                crate::ui::components::input::render(frame, popup, input, title);
                crate::ui::components::autocomplete::render(frame, popup, autocomplete);
            }
            Overlay::Chord { state, .. } => {
                chord_popup::render(frame, area, state);
            }
            Overlay::LabelEditor { state } => {
                label_editor::render(frame, area, state, &ctx);
            }
            Overlay::Error(msg) => {
                error_popup::render(frame, area, msg);
            }
        }
    }
}
