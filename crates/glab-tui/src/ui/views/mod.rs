use glab_core::domain::{Item, ItemKind, RelatedItem};

use ratatui::Frame;
use ratatui::layout::Rect;

use crate::app::{Overlay, View};
use crate::binding_group;
use crate::cmd::{Effects, EventResult};
use crate::keybindings::{BindingGroup, KeyAction};
use crate::ui::components::conversation::{self, Conversation};
use crate::ui::components::detail_body::DetailBody;
use crate::ui::components::related;

pub struct DetailCtx<'a> {
    pub kind: ItemKind,
    pub gid: String,
    pub related: &'a [RelatedItem],
}

impl<'a> DetailCtx<'a> {
    pub fn of(item: &impl Item, related: &'a [RelatedItem]) -> Self {
        Self {
            kind: item.kind(),
            gid: item.gid().to_string(),
            related,
        }
    }
}

binding_group! {
    /// Innermost in the chain, so `c` here means "reply to this thread" rather
    /// than the focused item's "add comment".
    pub DETAIL_NAV_GROUP: "Conversation" {
        ('j') => MoveDown | "j/k" "Move down/up",
        (key Down) => MoveDown,
        (ctrl 'n') => MoveDown,
        ('k') => MoveUp,
        (key Up) => MoveUp,
        (ctrl 'p') => MoveUp,
        ('J') => NextUnresolved | "J/K" "Next / prev unresolved",
        ('K') => PrevUnresolved,
        ('g') => Top | "g/G" "First / last row",
        ('G') => Bottom,
        (ctrl 'v') => PageDown | "^v/M-v" "Page down/up",
        (alt 'v') => PageUp,
        ('c') => ReplyThread | "c" "Reply to this thread",
        ('C') => NewThread | "C" "Start a new thread",
        ('e') => EditComment | "e" "Edit this comment",
        (' ') => ResolveThread | "Space" "Resolve / unresolve",
        (key Tab) => ToggleThread | "Tab" "Fold thread",
    }
}

/// Shared by the issue and merge request details.
pub struct DetailState<T> {
    /// A snapshot, not keys to look one up by: a refresh drops a closed item
    /// from the app's data while its detail is still on screen.
    pub item: Option<T>,
    pub body: DetailBody,
    pub conversation: Conversation,
}

impl<T> Default for DetailState<T> {
    fn default() -> Self {
        Self {
            item: None,
            body: DetailBody::default(),
            conversation: Conversation::default(),
        }
    }
}

impl<T> DetailState<T> {
    pub fn handle_key(
        &mut self,
        action: Option<KeyAction>,
        cx: &DetailCtx<'_>,
        overlay: &mut Overlay,
        fx: &mut Effects<'_>,
    ) -> EventResult {
        let Some(action) = action else {
            return EventResult::Bubble;
        };
        if self.body.handle_key(action) {
            return EventResult::Consumed;
        }
        if related::handle_key(action, cx, &self.body, overlay, fx).handled() {
            return EventResult::Consumed;
        }
        self.conversation
            .handle_key(action, &mut self.body, overlay)
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn open(&mut self, item: T) {
        self.reset();
        self.item = Some(item);
        self.conversation.loading = true;
    }

    /// Everything under the header.
    pub fn render_body(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        description: Option<&str>,
        related: &[RelatedItem],
    ) {
        let width = usize::from(area.width);
        self.body.begin();
        self.body.description(description, width);
        related::push(&mut self.body, related, width);
        conversation::push(&mut self.body, &self.conversation, width);
        self.body.render(frame, area);
        conversation::render_sticky_head(frame, area, &self.conversation, &self.body);
    }
}

pub mod dashboard;
pub mod issue_detail;
pub mod issue_list;
pub mod list_model;
pub mod mr_detail;
pub mod mr_list;
pub mod planning;

/// One `App` field, so it borrows separately from the shared data and a view
/// can handle its own keys.
#[derive(Default)]
pub struct Views {
    pub issue_list: issue_list::IssueListState,
    pub mr_list: mr_list::MrListState,
    pub issue_detail: issue_detail::IssueDetailState,
    pub mr_detail: mr_detail::MrDetailState,
    pub planning: planning::PlanningViewState,
    pub board: dashboard::IterationBoardState,
    pub health: Option<dashboard::IterationHealth>,
}

static LIST_CHAIN: &[&BindingGroup] = &[&list_model::LIST_NAV_GROUP, &list_model::FILTER_GROUP];

/// The board's keys go ahead of the list's, so its `Tab` wins over the filter
/// bar's.
static BOARD_CHAIN: &[&BindingGroup] = &[
    &dashboard::BOARD_NAV_GROUP,
    &list_model::LIST_NAV_GROUP,
    &list_model::FILTER_GROUP,
];

static PLANNING_CHAIN: &[&BindingGroup] = &[
    &planning::PLANNING_NAV_GROUP,
    &list_model::LIST_NAV_GROUP,
    &list_model::FILTER_GROUP,
];

/// A detail view has no list and nothing to filter, so it composes neither.
static ISSUE_DETAIL_CHAIN: &[&BindingGroup] = &[&issue_detail::ISSUE_LINK_GROUP, &DETAIL_NAV_GROUP];

static MR_DETAIL_CHAIN: &[&BindingGroup] = &[&mr_detail::MR_LINK_GROUP, &DETAIL_NAV_GROUP];

impl Views {
    /// Innermost first.
    pub fn binding_groups(view: View) -> &'static [&'static BindingGroup] {
        match view {
            View::Dashboard => BOARD_CHAIN,
            View::IssueList | View::MrList => LIST_CHAIN,
            View::IssueDetail => ISSUE_DETAIL_CHAIN,
            View::MrDetail => MR_DETAIL_CHAIN,
            View::Planning => PLANNING_CHAIN,
        }
    }
}
