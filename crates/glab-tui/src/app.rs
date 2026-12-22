mod actions;
mod async_msg;
mod execute;
mod fetch;
mod filter;
mod issue_actions;
mod item_actions;
mod keys;
mod mr_actions;
mod overlay;
mod render;

use anyhow::Result;
use crossterm::event::KeyEvent;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::cmd::{Cmd, Dirty};
use crate::ui::views::Views;
use crate::ui::views::dashboard;
use glab_api::{GitLabClient, UserMrRole};
use glab_config::Config;
use glab_core::comment_filter::CommentFilter;
use glab_core::domain::{Issue, Item, Iteration, MergeRequest, ProjectLabel, WorkItemStatus};
use glab_core::domain::{ItemRef, RelatedItem};
use glab_core::filter::{Field, FilterCondition, Op};
use glab_core::sort::SortSpec;
use glab_store::Db;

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

/// Rebuilt on every view or selection change by `refresh_focused`.
#[derive(Debug, Clone)]
pub enum FocusedItem {
    Issue {
        project: String,
        id: String,
        iid: String,
    },
    Mr {
        project: String,
        iid: String,
    },
}

impl FocusedItem {
    pub fn item_ref(&self) -> ItemRef {
        match self {
            FocusedItem::Issue { project, iid, .. } => ItemRef::issue(project, iid),
            FocusedItem::Mr { project, iid } => ItemRef::merge_request(project, iid),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClosedWalk {
    Namespace(String),
    Member(String),
    MrProject(String),
    MrMember(String, UserMrRole),
}

/// What a full refresh leaves out: closed issues, and merge requests in a
/// state other than open.
pub enum ClosedPage {
    Issues(Vec<Issue>),
    Mrs(Vec<MergeRequest>),
}

/// `walk` has stored everything updated up to `updated_at`, and once `done`
/// everything: the refresh cursor covers what changes after that.
#[derive(Clone, Serialize, Deserialize)]
pub struct ClosedSync {
    pub walk: ClosedWalk,
    pub updated_at: Option<chrono::DateTime<chrono::Utc>>,
    pub done: bool,
}

/// What listing the open items again turned up.  `gone` are stored as open
/// and no longer on GitLab under that reference.
pub struct OpenRecheck {
    pub issues: Vec<Issue>,
    pub mrs: Vec<MergeRequest>,
    pub gone: Vec<ItemRef>,
}

pub enum AsyncMsg {
    IssuesLoaded(Result<Vec<Issue>>),
    /// The items of one page the store lacked or held an older copy of.
    /// `reached` is the `updatedAt` the page ended on; `last` is the walk's
    /// final page.
    ClosedPage {
        walk: ClosedWalk,
        page: Result<ClosedPage>,
        reached: Option<chrono::DateTime<chrono::Utc>>,
        last: bool,
    },
    OpenRechecked(Result<OpenRecheck>),
    MrsLoaded(Result<Vec<MergeRequest>>),
    DiscussionsLoaded(Result<Vec<glab_core::domain::Discussion>>),
    /// GitLab answered 404 for it.
    ItemGone(ItemRef),
    RelatedLoaded(Result<Vec<RelatedItem>>, String),
    ActionDone(Result<()>),
    IssueUpdated(Result<Issue>),
    MrUpdated(Result<MergeRequest>),
    /// (`project_path`, iid, `new_status_name`)
    IssueStatusUpdated(Result<(String, String, String)>),
    LabelsLoaded(Vec<ProjectLabel>),
    /// (statuses, project, (`issue_db_id`, iid) of the chord to open or `None` in the background, `close_only`)
    StatusesLoaded(
        Result<Vec<WorkItemStatus>>,
        String,
        Option<(String, String)>,
        bool,
    ),
    IterationsLoaded(Result<Vec<Iteration>>),
    /// (result, `issue_id`, `new_iteration`)
    IterationUpdated(Result<()>, String, Option<Iteration>),
    /// `issue_id` → `added_to_iteration_at`
    UnplannedWorkLoaded(Result<std::collections::HashMap<String, chrono::DateTime<chrono::Utc>>>),
    /// From `glab.notify`.
    Notice(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FetchState {
    #[default]
    Idle,
    InFlight,
    Done,
}

pub struct AppCtx {
    pub config: Config,
    pub comment_filter: CommentFilter,
    pub scripts: crate::script::Scripts,
    pub client: GitLabClient,
    pub async_tx: mpsc::UnboundedSender<AsyncMsg>,
    pub db: Db,
}

impl AppCtx {
    /// Runs `work` off the UI thread and delivers the message it ends in.
    pub fn spawn<Fut>(&self, work: impl FnOnce(GitLabClient) -> Fut) -> tokio::task::JoinHandle<()>
    where
        Fut: Future<Output = AsyncMsg> + Send + 'static,
    {
        let tx = self.async_tx.clone();
        let work = work(self.client.clone());
        tokio::spawn(async move {
            let _ = tx.send(work.await);
        })
    }
}

pub struct AppData {
    /// Every state, every team: views filter it, nothing copies it.  Views
    /// hold indices into it, so a removal must set the matching `dirty` flag.
    pub issues: Vec<Issue>,
    /// As `issues`.
    pub mrs: Vec<MergeRequest>,
    pub labels: Vec<ProjectLabel>,
    pub label_color_map: crate::ui::styles::LabelColors,
    pub iterations: Vec<Iteration>,
    pub work_item_statuses: std::collections::HashMap<String, Vec<WorkItemStatus>>,
    pub related_by_gid: std::collections::HashMap<String, Vec<RelatedItem>>,
    pub label_usage: std::collections::HashMap<String, u32>,
    pub unplanned_work_cache: std::collections::HashMap<String, chrono::DateTime<chrono::Utc>>,
    pub unplanned_work_state: FetchState,
}

pub type ChordCallback = Box<dyn FnOnce(String, &mut App)>;
pub type PickerCallback = Box<dyn FnOnce(Vec<String>, &mut App)>;
pub type ConfirmCallback = Box<dyn FnOnce(&mut App)>;

pub struct UiState {
    pub view: View,
    pub view_stack: Vec<View>,
    pub views: Views,
    pub overlay: Overlay,
    pub focused: Option<FocusedItem>,
    pub active_team: Option<usize>,
    pub loading: bool,
    pub error: Option<String>,
    /// Gone at the next key press.
    pub notice: Option<String>,
    pub last_fetched_at: Option<u64>,
    pub fetch_started_at: Option<std::time::Instant>,
    /// Promoted to `last_fetched_at` only when every leg succeeds.
    pub fetch_pending_at: Option<u64>,
    pub fetch_legs_left: u8,
    /// Non-empty means a refresh is in flight; one failed leg aborts the
    /// rest.
    pub fetch_tasks: Vec<tokio::task::JoinHandle<()>>,
    /// Not a fetch leg: it can run for minutes, and neither the spinner nor
    /// the next refresh waits on it.
    pub closed_fetch: Option<tokio::task::JoinHandle<()>>,
    /// One per walk, in config order; empty until the first closed fetch.
    pub closed_syncs: Vec<ClosedSync>,
    pub open_recheck: Option<tokio::task::JoinHandle<()>>,
    pub last_fetch_ms: Option<u64>,
    pub needs_redraw: bool,
    pub dirty: Dirty,
    pub pending_cmds: Vec<Cmd>,
}

pub struct App {
    pub ctx: AppCtx,
    pub data: AppData,
    pub ui: UiState,
}

pub(super) fn issue_by_id<'a>(data: &'a AppData, id: &str) -> Option<&'a Issue> {
    data.issues.iter().find(|i| i.id == id)
}

impl AppData {
    pub fn related_of(&self, gid: &str) -> &[RelatedItem] {
        self.related_by_gid.get(gid).map_or(&[], Vec::as_slice)
    }
}

pub(super) fn mr_position(data: &AppData, project: &str, iid: &str) -> Option<usize> {
    data.mrs
        .iter()
        .position(|m| m.iid == iid && m.project_path() == project)
}

impl App {
    /// `lua` is the state `config.lua` ran in, and `hide_comment` the
    /// function it returned, if any.
    pub fn new(
        config: Config,
        lua: mlua::Lua,
        hide_comment: Option<mlua::Function>,
        client: GitLabClient,
        async_tx: mpsc::UnboundedSender<AsyncMsg>,
        db: Db,
    ) -> Result<Self> {
        let comment_filter = hide_comment.map_or_else(CommentFilter::default, |f| {
            CommentFilter::new(lua.clone(), f)
        });
        let scripts = crate::script::Scripts::new(lua, async_tx.clone())?;
        Ok(Self {
            ctx: AppCtx {
                config,
                comment_filter,
                scripts,
                client,
                async_tx,
                db,
            },
            data: AppData {
                issues: Vec::new(),
                mrs: Vec::new(),
                labels: Vec::new(),
                label_color_map: std::collections::HashMap::new(),
                iterations: Vec::new(),
                work_item_statuses: std::collections::HashMap::new(),
                related_by_gid: std::collections::HashMap::new(),
                label_usage: std::collections::HashMap::new(),
                unplanned_work_cache: std::collections::HashMap::new(),
                unplanned_work_state: FetchState::default(),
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
                last_fetched_at: None,
                fetch_started_at: None,
                fetch_pending_at: None,
                fetch_legs_left: 0,
                fetch_tasks: Vec::new(),
                closed_fetch: None,
                closed_syncs: Vec::new(),
                open_recheck: None,
                last_fetch_ms: None,
                needs_redraw: true,
                dirty: Dirty::default(),
                pending_cmds: Vec::new(),
            },
        })
    }

    pub fn load_from_db(&mut self) {
        self.data.issues = self.ctx.db.load_issues().unwrap_or_default();
        self.data.mrs = self.ctx.db.load_mrs().unwrap_or_default();
        self.data.labels = self.ctx.db.load_labels().unwrap_or_default();
        self.data.work_item_statuses = self.ctx.db.load_work_item_statuses().unwrap_or_default();

        if let Ok(Some(usage)) = self.ctx.db.get_kv("label_usage") {
            self.data.label_usage = usage;
        }
        if let Ok(Some(ts)) = self.ctx.db.get_kv::<u64>("last_fetched_at") {
            self.ui.last_fetched_at = Some(ts);
        }

        // A name no bundled theme goes by is ignored and the default stands.
        if let Ok(Some(name)) = self.ctx.db.get_kv::<String>("theme") {
            crate::ui::styles::set_theme(&name);
        }

        if let Ok(Some(Some(name))) = self.ctx.db.get_kv::<Option<String>>("active_team") {
            self.ui.active_team = self.ctx.config.teams.iter().position(|t| t.name == name);
        }

        let vs = self.load_view_state("issues_view", "issue_view_state");
        self.ui.views.issue_list.filter.conditions = vs.conditions;
        self.ui.views.issue_list.filter.sort_specs = vs.sort_specs;
        self.ui.views.issue_list.filter.fuzzy_query = vs.fuzzy_query;
        let vs = self.load_view_state("mrs_view", "mr_view_state");
        self.ui.views.mr_list.filter.conditions = vs.conditions;
        self.ui.views.mr_list.filter.sort_specs = vs.sort_specs;
        self.ui.views.mr_list.filter.fuzzy_query = vs.fuzzy_query;

        // Before the health data, which classifies against them.
        self.data.iterations = self.ctx.db.load_iterations().unwrap_or_default();
        if !self.data.iterations.is_empty() {
            self.classify_iterations();
        }

        if let Ok(Some(dates)) = self.ctx.db.get_kv("unplanned_work_dates") {
            self.data.unplanned_work_cache = dates;
            self.data.unplanned_work_state = FetchState::Done;
        }

        self.rebuild_label_color_map();
        self.refilter_issues();
        self.refilter_mrs();
        self.rebuild_iteration_board_columns();
        self.refilter_iteration_board();
        self.refilter_planning();
        self.compute_iteration_health();
    }

    fn refresh_focused(&mut self) {
        let views = &self.ui.views;
        let issue = match self.ui.view {
            View::IssueDetail => self.current_detail_issue(),
            View::IssueList => views.issue_list.selected_issue(&self.data.issues),
            View::Planning => views.planning.selected_issue(&self.data.issues),
            View::Dashboard if views.board.health_focused => views
                .health
                .as_ref()
                .and_then(|h| h.selected_issue(&self.data.issues)),
            View::Dashboard => views.board.selected_issue(&self.data.issues),
            View::MrDetail | View::MrList => None,
        };
        let mr = match self.ui.view {
            View::MrDetail => self.current_detail_mr(),
            View::MrList => views.mr_list.selected_mr(&self.data.mrs),
            _ => None,
        };
        self.ui.focused = issue
            .map(|item| FocusedItem::Issue {
                project: item.project_path().to_string(),
                id: item.id.clone(),
                iid: item.iid.clone(),
            })
            .or_else(|| {
                mr.map(|item| FocusedItem::Mr {
                    project: item.project_path().to_string(),
                    iid: item.iid.clone(),
                })
            });
    }

    /// A view saved under `old_key` comes from when the list held open items
    /// only without a condition saying so.
    fn load_view_state(&self, key: &str, old_key: &str) -> ViewState {
        if let Ok(Some(vs)) = self.ctx.db.get_kv::<ViewState>(key) {
            return vs;
        }
        let mut vs: ViewState = self
            .ctx
            .db
            .get_kv(old_key)
            .ok()
            .flatten()
            .unwrap_or_default();
        if !vs.conditions.iter().any(|c| c.field == Field::State) {
            vs.conditions
                .push(FilterCondition::new(Field::State, Op::Eq, "opened"));
        }
        vs
    }

    /// `None` is the "All" view.
    fn active_team(&self) -> Option<&glab_core::team::Team> {
        self.ui
            .active_team
            .and_then(|i| self.ctx.config.teams.get(i))
    }

    /// Every configured member in "All" mode, the team's otherwise.
    fn picker_members(&self) -> Vec<String> {
        self.ctx.config.members(self.ui.active_team)
    }

    fn rebuild_label_color_map(&mut self) {
        self.data.label_color_map = self
            .data
            .labels
            .iter()
            .filter_map(|l| Some((l.name.clone(), l.color.clone()?)))
            .collect();
    }

    /// The single place refilter / refresh / health calls live; handlers never
    /// call them directly.
    fn reconcile(&mut self) {
        let d = std::mem::take(&mut self.ui.dirty);
        if !d.any() {
            return;
        }

        if d.labels {
            self.rebuild_label_color_map();
        }
        if d.issues || d.view_state {
            self.refilter_issues();
        }
        if d.issues || d.iterations || d.view_state {
            self.refilter_planning();
        }
        if d.mrs || d.view_state {
            self.refilter_mrs();
        }
        if d.statuses {
            self.rebuild_iteration_board_columns();
        }
        if d.issues || d.iterations || d.statuses || d.view_state {
            self.refilter_iteration_board();
        }
        if d.issues || d.mrs || d.iterations || d.selection || d.view_state || d.statuses {
            self.refresh_focused();
        }
        if d.issues || d.iterations || d.statuses {
            self.compute_iteration_health();
        }
    }

    pub fn process_async_msg(&mut self, msg: AsyncMsg) {
        self.ui.dirty = Dirty::default();
        self.ui.pending_cmds.clear();
        self.handle_async_msg(msg);
        self.reconcile();
        self.execute_pending_cmds();
    }

    pub fn process_key(&mut self, key: KeyEvent) -> bool {
        self.ui.dirty = Dirty::default();
        self.ui.pending_cmds.clear();
        self.ui.needs_redraw = true;
        self.ui.notice = None;
        let quit = self.handle_key(key);
        self.reconcile();
        self.execute_pending_cmds();
        quit
    }

    fn refilter_issues(&mut self) {
        self.ui.views.issue_list.apply_filters(
            &self.data.issues,
            self.ctx.config.scope(self.ui.active_team),
            &self.ctx.config.label_sort_orders,
        );
    }

    pub fn refilter_planning(&mut self) {
        self.ui.views.planning.partition_issues(
            &self.data.issues,
            self.ctx.config.scope(self.ui.active_team),
            &self.ctx.config.label_sort_orders,
        );
    }

    pub fn refilter_iteration_board(&mut self) {
        let current_iter = self.ui.views.planning.current_iteration.as_ref();
        self.ui.views.board.partition_issues(
            &self.data.issues,
            current_iter,
            &self.ctx.config.label_sort_orders,
            self.ctx.config.scope(self.ui.active_team),
        );
    }

    fn classify_iterations(&mut self) {
        // Iterations arrive sorted by CADENCE_AND_DUE_DATE_ASC, so the entries
        // adjacent to the current one are previous and next.
        let current_pos = self
            .data
            .iterations
            .iter()
            .position(|i| i.state == "current");

        let new_current = current_pos.map(|pos| self.data.iterations[pos].clone());

        let iter_changed = match (&self.ui.views.planning.current_iteration, &new_current) {
            (Some(old), Some(new)) => old.id != new.id,
            (None, Some(_)) | (Some(_), None) => true,
            (None, None) => false,
        };
        if iter_changed {
            self.data.unplanned_work_cache.clear();
            self.data.unplanned_work_state = FetchState::Idle;
            self.ui.views.health = None;
        }

        self.ui.views.planning.current_iteration = new_current;

        self.ui.views.planning.prev_iteration = current_pos
            .and_then(|pos| pos.checked_sub(1))
            .map(|pos| self.data.iterations[pos].clone());

        self.ui.views.planning.next_iteration = current_pos
            .and_then(|pos| self.data.iterations.get(pos + 1))
            .cloned();

        self.rebuild_iteration_board_columns();
    }

    fn rebuild_iteration_board_columns(&mut self) {
        let mut all_statuses: Vec<WorkItemStatus> = Vec::new();
        for project in self.ctx.config.team_tracking_projects(self.ui.active_team) {
            if let Some(statuses) = self.data.work_item_statuses.get(&project) {
                for s in statuses {
                    if !all_statuses.iter().any(|existing| existing.name == s.name) {
                        all_statuses.push(s.clone());
                    }
                }
            }
        }
        if !all_statuses.is_empty() {
            self.ui
                .views
                .board
                .build_columns(&all_statuses, &self.ctx.config.kanban_columns);
        }
    }

    fn compute_iteration_health(&mut self) {
        let Some(current_iter) = self.ui.views.planning.current_iteration.as_ref() else {
            self.ui.views.health = None;
            return;
        };

        self.ui.views.health = Some(dashboard::compute_health(
            &self.data.issues,
            self.ctx.config.scope(self.ui.active_team),
            current_iter,
            &self.data.unplanned_work_cache,
            self.data.unplanned_work_state != FetchState::Done,
            self.ui.views.health.as_ref(),
        ));
    }

    fn refilter_mrs(&mut self) {
        self.ui.views.mr_list.apply_filters(
            &self.data.mrs,
            self.ctx.config.scope(self.ui.active_team),
            &self.ctx.config.label_sort_orders,
        );
    }
}
