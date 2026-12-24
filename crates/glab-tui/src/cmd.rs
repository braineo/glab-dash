use crate::app::AppCtx;

/// What a handler changed that the engine's own revisions cannot show.
/// `reconcile` reads these, together with those revisions, and runs the
/// refilter / refresh / health calls they imply.
#[derive(Default)]
#[expect(clippy::struct_excessive_bools)]
pub struct Dirty {
    /// Filter conditions, sort specs or the fuzzy query.
    pub view_state: bool,
    pub selection: bool,
    /// The active team: every list and board is scoped by it.
    pub team: bool,
    /// The filters, team or theme are to be stored.
    pub persist_view_state: bool,
}

/// What a view handler reaches outside itself: what it changed, whether the
/// frame needs repainting, and the engine to ask.
pub struct Effects<'a> {
    pub dirty: &'a mut Dirty,
    pub needs_redraw: &'a mut bool,
    pub ctx: &'a AppCtx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventResult {
    Consumed,
    Bubble,
    Quit,
}

impl EventResult {
    pub fn handled(self) -> bool {
        !matches!(self, Self::Bubble)
    }
}
