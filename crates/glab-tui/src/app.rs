mod actions;
mod filter;
mod issue_actions;
mod item_actions;
mod keys;
mod mr_actions;
mod overlay;
mod render;

use std::collections::HashMap;

use anyhow::Result;
use crossterm::event::KeyEvent;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::cmd::Dirty;
use crate::script::{ScriptMsg, Scripts};
use crate::ui::views::Views;
use crate::ui::views::dashboard;
use glab_config::Config;
use glab_core::comment_filter::CommentFilter;
use glab_core::domain::{Item, ItemRef, WorkItemStatus};
use glab_core::filter::{Field, FilterCondition, Op};
use glab_core::sort::SortSpec;
use glab_engine::{Engine, Pending, Revisions, Store};

#[derive(Default, Serialize, Deserialize)]
pub struct ViewState {
    #[serde(default)]
    pub conditions: Vec<FilterCondition>,
    #[serde(default)]
    pub sort_specs: Vec<SortSpec>,
    #[serde(default)]
    pub fuzzy_query: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Dashboard,
    IssueList,
    IssueDetail,
    MrList,
    MrDetail,
    Planning,
}

pub enum Overlay {
    None,
    Help,
    Error(String),
    Confirm {
        title: String,
        message: String,
        on_accept: Option<ConfirmCallback>,
    },
    Chord {
        state: crate::ui::components::chord_popup::ChordState,
        on_complete: ChordCallback,
    },
    Picker {
        state: crate::ui::components::picker::PickerState,
        on_complete: PickerCallback,
    },
    LabelEditor {
        state: crate::ui::components::label_editor::LabelEditorState,
    },
    CommentInput {
        input: Box<crate::ui::components::input::CommentInput>,
        autocomplete: Box<crate::ui::components::autocomplete::AutocompleteState>,
        target: crate::ui::components::input::CommentTarget,
    },
}

/// What to do on the UI thread once work off it has ended.
pub type Done = Box<dyn FnOnce(&mut App) + Send>;

pub struct AppCtx {
    pub engine: Engine,
    pub comment_filter: CommentFilter,
    pub scripts: Scripts,
    done_tx: mpsc::UnboundedSender<Done>,
}

impl AppCtx {
    pub fn config(&self) -> &Config {
        self.engine.config()
    }

    /// Awaits `work` off the UI thread and hands what it ends in to
    /// `on_done` on it.
    pub fn run<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
        on_done: impl FnOnce(&mut App, T) + Send + 'static,
    ) {
        let tx = self.done_tx.clone();
        tokio::spawn(async move {
            let out = work.await;
            let _ = tx.send(Box::new(move |app: &mut App| on_done(app, out)));
        });
    }

    /// For a call whose only news is that it failed.
    pub fn report(&self, call: Pending) {
        self.run(call, App::show_result);
    }
}

pub type ChordCallback = Box<dyn FnOnce(String, &mut App)>;
pub type PickerCallback = Box<dyn FnOnce(Vec<String>, &mut App)>;
pub type ConfirmCallback = Box<dyn FnOnce(&mut App)>;

pub struct UiState {
    pub view: View,
    pub view_stack: Vec<View>,
    pub views: Views,
    pub overlay: Overlay,
    /// Rebuilt on every view or selection change by `refresh_focused`.
    pub focused: Option<ItemRef>,
    /// `None` is the "All" view.
    pub active_team: Option<usize>,
    /// A call the user is waiting on has not ended.
    pub loading: bool,
    pub error: Option<String>,
    /// Gone at the next key press.
    pub notice: Option<String>,
    pub needs_redraw: bool,
    pub dirty: Dirty,
    /// The engine's revisions at the last `reconcile`.
    seen: Revisions,
    pub label_colors: crate::ui::styles::LabelColors,
    pub label_usage: HashMap<String, u32>,
}

pub struct App {
    pub ctx: AppCtx,
    pub ui: UiState,
}

impl App {
    /// `lua` is the state `config.lua` ran in, and `hide_comment` the
    /// function it returned, if any.
    pub fn new(
        engine: Engine,
        lua: mlua::Lua,
        hide_comment: Option<mlua::Function>,
        done_tx: mpsc::UnboundedSender<Done>,
        script_tx: mpsc::UnboundedSender<ScriptMsg>,
    ) -> Result<Self> {
        let comment_filter = hide_comment.map_or_else(CommentFilter::default, |f| {
            CommentFilter::new(lua.clone(), f)
        });
        let mut app = Self {
            ctx: AppCtx {
                engine,
                comment_filter,
                scripts: Scripts::new(lua, script_tx)?,
                done_tx,
            },
            ui: UiState {
                view: View::Dashboard,
                view_stack: Vec::new(),
                views: Views::default(),
                overlay: Overlay::None,
                focused: None,
                active_team: None,
                loading: false,
                error: None,
                notice: None,
                needs_redraw: true,
                dirty: Dirty::default(),
                seen: Revisions::default(),
                label_colors: HashMap::new(),
                label_usage: HashMap::new(),
            },
        };
        app.load_prefs();
        Ok(app)
    }

    fn load_prefs(&mut self) {
        let engine = &self.ctx.engine;
        self.ui.label_usage = engine.get_pref("label_usage").unwrap_or_default();

        // A name no bundled theme goes by is ignored and the default stands.
        if let Some(name) = engine.get_pref::<String>("theme") {
            crate::ui::styles::set_theme(&name);
        }
        if let Some(Some(name)) = engine.get_pref::<Option<String>>("active_team") {
            self.ui.active_team = engine.config().teams.iter().position(|t| t.name == name);
        }

        let vs = self.load_view_state("issues_view", "issue_view_state");
        self.ui.views.issue_list.filter.conditions = vs.conditions;
        self.ui.views.issue_list.filter.sort_specs = vs.sort_specs;
        self.ui.views.issue_list.filter.fuzzy_query = vs.fuzzy_query;
        let vs = self.load_view_state("mrs_view", "mr_view_state");
        self.ui.views.mr_list.filter.conditions = vs.conditions;
        self.ui.views.mr_list.filter.sort_specs = vs.sort_specs;
        self.ui.views.mr_list.filter.fuzzy_query = vs.fuzzy_query;

        self.ui.dirty.team = true;
        self.reconcile();
    }

    fn persist_view_state(&self) {
        let engine = &self.ctx.engine;
        for (key, filter) in [
            ("issues_view", &self.ui.views.issue_list.filter),
            ("mrs_view", &self.ui.views.mr_list.filter),
        ] {
            let state = ViewState {
                conditions: filter.conditions.clone(),
                sort_specs: filter.sort_specs.clone(),
                fuzzy_query: filter.fuzzy_query.clone(),
            };
            engine.set_pref(key, &state);
        }
        let team = self.active_team().map(|t| t.name.clone());
        engine.set_pref("active_team", &team);
        engine.set_pref("theme", crate::ui::styles::theme_name());
    }

    fn refresh_focused(&mut self, store: &Store) {
        let views = &self.ui.views;
        let (issues, mrs) = (store.issues(), store.mrs());
        let issue = match self.ui.view {
            View::IssueDetail => views.issue_detail.item.as_ref(),
            View::IssueList => views.issue_list.selected_issue(issues),
            View::Planning => views.planning.selected_issue(issues),
            View::Dashboard if views.board.health_focused => {
                views.health.as_ref().and_then(|h| h.selected_issue(issues))
            }
            View::Dashboard => views.board.selected_issue(issues),
            View::MrDetail | View::MrList => None,
        };
        let mr = match self.ui.view {
            View::MrDetail => views.mr_detail.item.as_ref(),
            View::MrList => views.mr_list.selected_mr(mrs),
            _ => None,
        };
        self.ui.focused = issue
            .map(|issue| issue.item_ref())
            .or_else(|| mr.map(|mr| mr.item_ref()));
    }

    /// Puts the store's copy under each open detail, and leaves a detail
    /// whose item is gone.
    fn refresh_details(&mut self, store: &Store) {
        let views = &mut self.ui.views;
        let issue = views.issue_detail.item_ref();
        let mr = views.mr_detail.item_ref();
        views.issue_detail.item = issue.as_ref().and_then(|i| store.find_issue(i).cloned());
        views.mr_detail.item = mr.as_ref().and_then(|m| store.find_mr(m).cloned());
        let (shown, kept) = match self.ui.view {
            View::IssueDetail => (issue, views.issue_detail.item.is_some()),
            View::MrDetail => (mr, views.mr_detail.item.is_some()),
            _ => return,
        };
        if let (Some(item), false) = (shown, kept) {
            self.ui.view = self.ui.view_stack.pop().unwrap_or(View::Dashboard);
            self.show_error(format!("{} is gone from GitLab", item.reference()));
        }
    }

    fn refresh_conversations(&mut self, store: &Store) {
        let filter = &self.ctx.comment_filter;
        self.ui.views.issue_detail.read_discussions(store, filter);
        self.ui.views.mr_detail.read_discussions(store, filter);
    }

    /// A view saved under `old_key` comes from when the list held open items
    /// only without a condition saying so.
    fn load_view_state(&self, key: &str, old_key: &str) -> ViewState {
        let engine = &self.ctx.engine;
        if let Some(vs) = engine.get_pref::<ViewState>(key) {
            return vs;
        }
        let mut vs: ViewState = engine.get_pref(old_key).unwrap_or_default();
        if !vs.conditions.iter().any(|c| c.field == Field::State) {
            vs.conditions
                .push(FilterCondition::new(Field::State, Op::Eq, "opened"));
        }
        vs
    }

    fn active_team(&self) -> Option<&glab_core::team::Team> {
        let teams = &self.ctx.config().teams;
        self.ui.active_team.and_then(|i| teams.get(i))
    }

    /// Every configured member in "All" mode, the team's otherwise.
    fn picker_members(&self) -> Vec<String> {
        self.ctx.config().members(self.ui.active_team)
    }

    /// The single place refilter / refresh / health calls live; handlers never
    /// call them directly.
    fn reconcile(&mut self) {
        let d = std::mem::take(&mut self.ui.dirty);
        let engine = self.ctx.engine.clone();
        let store = engine.read();
        let now = store.revisions();
        let was = std::mem::replace(&mut self.ui.seen, now);

        let issues = was.issues != now.issues || d.team;
        let mrs = was.mrs != now.mrs || d.team;
        let iterations = was.iterations != now.iterations || d.team;
        let statuses = was.statuses != now.statuses || d.team;

        if was.labels != now.labels {
            let colored = store.labels().iter();
            self.ui.label_colors = colored
                .filter_map(|l| Some((l.name.clone(), l.color.clone()?)))
                .collect();
        }
        if iterations {
            self.classify_iterations(&store);
        }
        if statuses {
            self.rebuild_iteration_board_columns(&store);
        }
        if issues || d.view_state {
            self.refilter_issues(&store);
        }
        if issues || iterations || d.view_state {
            self.refilter_planning(&store);
        }
        if mrs || d.view_state {
            self.refilter_mrs(&store);
        }
        if issues || iterations || statuses || d.view_state {
            self.refilter_iteration_board(&store);
        }
        if issues || mrs {
            self.refresh_details(&store);
        }
        if was.details != now.details {
            self.refresh_conversations(&store);
        }
        if issues || mrs || iterations || statuses || d.selection || d.view_state {
            self.refresh_focused(&store);
        }
        // `status`: whether the iteration dates are still being read.
        if issues
            || iterations
            || statuses
            || was.iteration_added != now.iteration_added
            || was.status != now.status
        {
            self.compute_iteration_health(&store);
        }
        if d.persist_view_state {
            self.persist_view_state();
        }
    }

    pub fn process_done(&mut self, done: Done) {
        done(self);
        self.process_change();
    }

    pub fn process_script_msg(&mut self, msg: ScriptMsg) {
        match msg {
            ScriptMsg::Notice(notice) => self.ui.notice = Some(notice),
            ScriptMsg::Failed(error) => self.show_error(error),
        }
        self.ui.needs_redraw = true;
    }

    /// The store changed, or may have.
    pub fn process_change(&mut self) {
        self.reconcile();
        self.ui.needs_redraw = true;
    }

    pub fn process_key(&mut self, key: KeyEvent) -> bool {
        self.ui.needs_redraw = true;
        self.ui.notice = None;
        let quit = self.handle_key(key);
        self.reconcile();
        quit
    }

    fn refilter_issues(&mut self, store: &Store) {
        let config = self.ctx.config();
        self.ui.views.issue_list.apply_filters(
            store.issues(),
            config.scope(self.ui.active_team),
            &config.label_sort_orders,
        );
    }

    fn refilter_planning(&mut self, store: &Store) {
        let config = self.ctx.config();
        self.ui.views.planning.partition_issues(
            store.issues(),
            config.scope(self.ui.active_team),
            &config.label_sort_orders,
        );
    }

    fn refilter_iteration_board(&mut self, store: &Store) {
        let config = self.ctx.config();
        let current_iter = self.ui.views.planning.current_iteration.as_ref();
        self.ui.views.board.partition_issues(
            store.issues(),
            current_iter,
            &config.label_sort_orders,
            config.scope(self.ui.active_team),
        );
    }

    fn classify_iterations(&mut self, store: &Store) {
        // In CADENCE_AND_DUE_DATE_ASC order, so the entries next to the
        // current one are the previous and the next.
        let group = self.ctx.config().team_tracking_group(self.ui.active_team);
        let iterations = store.iterations(group);
        let current = iterations.iter().position(|i| i.state == "current");
        let at = |pos: Option<usize>| pos.and_then(|pos| iterations.get(pos)).cloned();

        let planning = &mut self.ui.views.planning;
        let id = |iteration: &Option<glab_core::domain::Iteration>| {
            iteration.as_ref().map(|iteration| iteration.id.clone())
        };
        if id(&planning.current_iteration) != id(&at(current)) {
            self.ui.views.health = None;
        }
        planning.prev_iteration = at(current.and_then(|pos| pos.checked_sub(1)));
        planning.current_iteration = at(current);
        planning.next_iteration = at(current.map(|pos| pos + 1));
    }

    fn rebuild_iteration_board_columns(&mut self, store: &Store) {
        let config = self.ctx.config();
        let mut all_statuses: Vec<WorkItemStatus> = Vec::new();
        for project in config.team_tracking_projects(self.ui.active_team) {
            for s in store.statuses(&project) {
                if !all_statuses.iter().any(|existing| existing.name == s.name) {
                    all_statuses.push(s.clone());
                }
            }
        }
        if !all_statuses.is_empty() {
            self.ui
                .views
                .board
                .build_columns(&all_statuses, &config.kanban_columns);
        }
    }

    fn compute_iteration_health(&mut self, store: &Store) {
        let Some(current_iter) = self.ui.views.planning.current_iteration.as_ref() else {
            self.ui.views.health = None;
            return;
        };
        let none = HashMap::new();
        self.ui.views.health = Some(dashboard::compute_health(
            store.issues(),
            self.ctx.config().scope(self.ui.active_team),
            current_iter,
            store.iteration_added(&current_iter.id).unwrap_or(&none),
            store.sync_status().iteration_added_pending,
            self.ui.views.health.as_ref(),
        ));
    }

    fn refilter_mrs(&mut self, store: &Store) {
        let config = self.ctx.config();
        self.ui.views.mr_list.apply_filters(
            store.mrs(),
            config.scope(self.ui.active_team),
            &config.label_sort_orders,
        );
    }
}
