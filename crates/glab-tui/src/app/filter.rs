use super::{App, Overlay, View};
use crate::cmd::Cmd;
use crate::ui::components::{chord_popup, picker};
use crate::ui::views::list_model::UserFilter;
use glab_core::filter::{Field, FilterCondition, Op};

impl App {
    pub(super) fn active_filter_mut(&mut self) -> &mut UserFilter {
        match self.ui.view {
            View::IssueList | View::IssueDetail => &mut self.ui.views.issue_list.filter,
            View::MrList | View::MrDetail => &mut self.ui.views.mr_list.filter,
            View::Planning => {
                let col = self.ui.views.planning.focused_column;
                &mut self.ui.views.planning.columns[col].filter
            }
            View::Dashboard => &mut self.ui.views.board.filter,
        }
    }

    pub(super) fn active_filter(&self) -> &UserFilter {
        match self.ui.view {
            View::IssueList | View::IssueDetail => &self.ui.views.issue_list.filter,
            View::MrList | View::MrDetail => &self.ui.views.mr_list.filter,
            View::Planning => {
                let col = self.ui.views.planning.focused_column;
                &self.ui.views.planning.columns[col].filter
            }
            View::Dashboard => &self.ui.views.board.filter,
        }
    }

    pub(super) fn action_sort_by_field(&mut self) {
        let kind = match self.ui.view {
            View::IssueList | View::IssueDetail | View::Planning | View::Dashboard => "issue",
            View::MrList | View::MrDetail => "merge_request",
        };

        let mut labels = Vec::new();

        let has_sort = !self.active_filter().sort_specs.is_empty();
        if has_sort {
            labels.push("⊘ Clear sort".to_string());
        }

        for p in &self.ctx.config.sort_presets {
            if p.kind == kind {
                labels.push(format!("▸ {}", p.name));
            }
        }

        let fields: &[glab_core::sort::SortField] = match kind {
            "merge_request" => glab_core::sort::SortField::all_mr(),
            _ => glab_core::sort::SortField::all_issue(),
        };
        for field in fields {
            labels.push(field.name().to_string());
        }

        for order in &self.ctx.config.label_sort_orders {
            labels.push(format!("{}::", order.scope));
        }

        self.ui.overlay = Overlay::Chord {
            state: chord_popup::ChordState::new_for_names("Sort by", labels),
            on_complete: Box::new(|value, app| {
                app.handle_sort_field_chosen(&value);
            }),
        };
    }

    pub(super) fn handle_sort_field_chosen(&mut self, value: &str) {
        if value == "⊘ Clear sort" {
            self.apply_sort_specs(Vec::new());
            return;
        }

        if let Some(preset_name) = value.strip_prefix("▸ ") {
            self.apply_sort_preset(preset_name);
            return;
        }

        let (field_name, label_scope) = if let Some(scope) = value.strip_suffix("::") {
            ("label".to_string(), Some(scope.to_string()))
        } else {
            (value.to_string(), None)
        };

        let labels = vec!["↓ Descending".to_string(), "↑ Ascending".to_string()];
        let field_name_clone = field_name.clone();
        let label_scope_clone = label_scope.clone();
        self.ui.overlay = Overlay::Chord {
            state: chord_popup::ChordState::new_for_names(&format!("Sort {value}"), labels),
            on_complete: Box::new(move |value, app| {
                app.handle_sort_direction_chosen(
                    &field_name_clone,
                    label_scope_clone.as_deref(),
                    &value,
                );
            }),
        };
    }

    pub(super) fn handle_sort_direction_chosen(
        &mut self,
        field_name: &str,
        label_scope: Option<&str>,
        value: &str,
    ) {
        let direction = if value.starts_with('↑') {
            glab_core::sort::SortDirection::Asc
        } else {
            glab_core::sort::SortDirection::Desc
        };

        let Some(field) = glab_core::sort::SortField::from_str(field_name) else {
            return;
        };

        let specs = vec![glab_core::sort::SortSpec {
            field,
            direction,
            label_scope: label_scope.map(String::from),
        }];
        self.apply_sort_specs(specs);
    }

    fn apply_sort_specs(&mut self, specs: Vec<glab_core::sort::SortSpec>) {
        self.active_filter_mut().sort_specs = specs;
        self.ui.dirty.view_state = true;
        self.ui.pending_cmds.push(Cmd::PersistViewState);
    }

    fn apply_sort_preset(&mut self, name: &str) {
        let specs = self
            .ctx
            .config
            .sort_presets
            .iter()
            .find(|p| p.name == name)
            .map_or_default(|preset| preset.specs.clone());
        self.apply_sort_specs(specs);
    }

    pub(super) fn apply_preset(&mut self, name: &str) {
        if let Some(preset) = self.ctx.config.filters.iter().find(|f| f.name == name) {
            let conditions = preset.conditions.clone();
            self.active_filter_mut().conditions = conditions;
            self.ui.dirty.view_state = true;
            self.ui.pending_cmds.push(Cmd::PersistViewState);
        }
    }

    pub(super) fn action_show_filter_menu(&mut self) {
        let kind = match self.ui.view {
            View::IssueList | View::IssueDetail | View::Planning | View::Dashboard => "issue",
            View::MrList | View::MrDetail => "merge_request",
        };

        let mut labels = Vec::new();

        labels.push(format!("{}Builder", chord_popup::HEADER));

        let conditions = &self.active_filter().conditions;
        for cond in conditions {
            labels.push(format!("✕ {}", cond.display()));
        }
        labels.push("+ Add condition".to_string());
        if !conditions.is_empty() {
            labels.push("⊘ Clear all".to_string());
        }

        let has_presets = self.ctx.config.filters.iter().any(|f| f.kind == kind);
        if has_presets {
            labels.push(chord_popup::DIVIDER.to_string());
            labels.push(format!("{}Presets", chord_popup::HEADER));
            for f in &self.ctx.config.filters {
                if f.kind == kind {
                    labels.push(format!("▸ {}", f.name));
                }
            }
        }

        self.ui.overlay = Overlay::Chord {
            state: chord_popup::ChordState::new_for_names("Filter", labels),
            on_complete: Box::new(|value, app| {
                app.handle_filter_menu_chosen(&value);
            }),
        };
    }

    pub(super) fn handle_filter_menu_chosen(&mut self, value: &str) {
        if value == "+ Add condition" {
            self.show_filter_field_chord();
            return;
        }

        if value == "⊘ Clear all" {
            self.action_clear_filters();
            return;
        }

        if let Some(preset_name) = value.strip_prefix("▸ ") {
            self.apply_preset(preset_name);
            return;
        }

        if let Some(display) = value.strip_prefix("✕ ") {
            let conditions = &mut self.active_filter_mut().conditions;
            if let Some(idx) = conditions.iter().position(|c| c.display() == display) {
                conditions.remove(idx);
            }
            self.ui.dirty.view_state = true;
            self.ui.pending_cmds.push(Cmd::PersistViewState);
            self.action_show_filter_menu();
        }
    }

    fn show_filter_field_chord(&mut self) {
        let labels: Vec<String> = Field::all().iter().map(|f| f.name().to_string()).collect();
        self.ui.overlay = Overlay::Chord {
            state: chord_popup::ChordState::new_for_names("Filter Field", labels),
            on_complete: Box::new(|value, app| {
                app.handle_filter_field_chosen(&value);
            }),
        };
    }

    pub(super) fn handle_filter_field_chosen(&mut self, value: &str) {
        let Some(field) = Field::from_str(value) else {
            return;
        };
        let labels: Vec<String> = Op::all()
            .iter()
            .map(|o| {
                format!(
                    "{} ({})",
                    match o {
                        Op::Eq => "equals",
                        Op::Neq => "not equals",
                        Op::Contains => "contains",
                        Op::NotContains => "not contains",
                    },
                    o.symbol()
                )
            })
            .collect();
        self.ui.overlay = Overlay::Chord {
            state: chord_popup::ChordState::new_for_names(&format!("{value}:"), labels),
            on_complete: Box::new(move |value, app| {
                app.handle_filter_op_chosen(field, &value);
            }),
        };
    }

    pub(super) fn handle_filter_op_chosen(&mut self, field: Field, value: &str) {
        let op = if value.starts_with("equals") {
            Op::Eq
        } else if value.starts_with("not equals") {
            Op::Neq
        } else if value.starts_with("not contains") {
            Op::NotContains
        } else if value.starts_with("contains") {
            Op::Contains
        } else {
            return;
        };

        let suggestions = self.get_filter_suggestions(&field);
        let free_text = suggestions.is_empty() || matches!(op, Op::Contains | Op::NotContains);
        let title = format!("{} {}", field.name(), op.symbol());
        let mut state = picker::PickerState::new(&title, suggestions, false);
        if free_text {
            state =
                state.with_free_input(|q| !q.is_empty(), "Type a value ($me, none, true/false)...");
        }
        self.ui.overlay = Overlay::Picker {
            state,
            on_complete: Box::new(move |mut values, app| {
                let Some(value) = values.pop() else { return };
                app.active_filter_mut()
                    .conditions
                    .push(FilterCondition { field, op, value });
                app.ui.dirty.view_state = true;
                app.ui.pending_cmds.push(Cmd::PersistViewState);
                app.action_show_filter_menu();
            }),
        };
    }

    pub(super) fn action_clear_filters(&mut self) {
        self.active_filter_mut().conditions.clear();
        self.ui.dirty.view_state = true;
        self.ui.pending_cmds.push(Cmd::PersistViewState);
    }

    fn get_filter_suggestions(&self, field: &Field) -> Vec<String> {
        match field {
            Field::Label => self.data.labels.iter().map(|l| l.name.clone()).collect(),
            Field::State => {
                let mut states = vec![
                    "opened".to_string(),
                    "closed".to_string(),
                    "merged".to_string(),
                ];
                for statuses in self.data.work_item_statuses.values() {
                    for s in statuses {
                        let name = s.name.to_lowercase();
                        if !states
                            .iter()
                            .any(|existing| existing.to_lowercase() == name)
                        {
                            states.push(s.name.clone());
                        }
                    }
                }
                states
            }
            Field::Draft => vec!["true".to_string(), "false".to_string()],
            Field::Assignee | Field::Author | Field::Reviewer | Field::ApprovedBy => {
                let mut names = self.picker_members();
                names.insert(0, "$me".to_string());
                names.push("none".to_string());
                names
            }
            _ => Vec::new(),
        }
    }
}
