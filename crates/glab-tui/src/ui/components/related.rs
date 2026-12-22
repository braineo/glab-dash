use std::sync::Arc;

use glab_core::domain::{Issue, Item, MergeRequest};
use glab_core::domain::{ItemKind, ItemRef, RelatedItem, Relation};
use ratatui::text::{Line, Span};

use crate::app::{App, Overlay};
use crate::cmd::{Effects, EventResult};
use crate::keybindings::KeyAction;
use crate::ui::components::detail_body::{self, DetailBody, Row};
use crate::ui::components::{chord_popup::ChordState, picker::PickerState};
use crate::ui::{styles, wrap};

const ICON_RELATED: &str = "\u{21C4}";
/// Columns the relation is padded to, so the references line up.
const RELATION_WIDTH: usize = 11;

/// Bubbles anything else, and anything aimed at a row holding no relation.
pub fn handle_key(
    action: KeyAction,
    item: &ItemRef,
    body: &DetailBody,
    overlay: &mut Overlay,
    fx: &mut Effects<'_>,
) -> EventResult {
    match action {
        KeyAction::AddLink => *overlay = pick_relation(item.clone()),
        KeyAction::RemoveLink => {
            let engine = &fx.ctx.engine;
            let store = engine.read();
            let Some(target) = find_unlinkable(item.kind, store.related(item), body) else {
                return EventResult::Bubble;
            };
            fx.ctx.report(engine.remove_link(item, target));
        }
        _ => return EventResult::Bubble,
    }
    EventResult::Consumed
}

/// The relation under the cursor, if GitLab stores it as a link an item of
/// `kind` can drop.
fn find_unlinkable<'a>(
    kind: ItemKind,
    related: &'a [RelatedItem],
    body: &DetailBody,
) -> Option<&'a RelatedItem> {
    at_cursor(related, body).filter(|r| r.is_unlinkable(kind))
}

pub fn at_cursor<'a>(related: &'a [RelatedItem], body: &DetailBody) -> Option<&'a RelatedItem> {
    let Row::Related(index) = body.cursor_row() else {
        return None;
    };
    related.get(index)
}

/// Pushes nothing at all when there are none, not even a section rule.
pub fn push(body: &mut DetailBody, related: &[RelatedItem], width: usize) {
    if related.is_empty() {
        return;
    }
    let count = related.len();
    let blocking = related.iter().filter(|r| r.is_blocker()).count();
    let tally = match blocking {
        0 => format!("{count} item{}", detail_body::plural(count)),
        n => format!(
            "{count} item{} \u{00B7} {n} blocking",
            detail_body::plural(count)
        ),
    };
    body.section("LINKED", Some(tally), width);

    // Capped, so one long path cannot shove every title off the row.
    let refs: Vec<String> = related.iter().map(reference).collect();
    let ref_width = refs
        .iter()
        .map(|r| wrap::width(r))
        .max()
        .unwrap_or(0)
        .min(width / 3);

    let rows: Vec<(Row, Line<'static>)> = related
        .iter()
        .zip(refs)
        .enumerate()
        .map(|(i, (item, reference))| (Row::Related(i), row(item, &reference, ref_width, width)))
        .collect();
    body.extend(rows);
}

fn reference(related: &RelatedItem) -> String {
    let kind = match related.item.kind {
        ItemKind::Issue => styles::ICON_ISSUES,
        ItemKind::MergeRequest => styles::ICON_MRS,
    };
    format!("{kind} {}", related.item.reference())
}

/// A settled relation keeps its shape and loses its color.
fn row(related: &RelatedItem, reference: &str, ref_width: usize, width: usize) -> Line<'static> {
    let (icon, tint) = match related.relation {
        Relation::BlockedBy => (styles::ICON_BLOCKED, styles::red()),
        Relation::Blocks => (styles::ICON_BLOCKED, styles::yellow()),
        Relation::Closes | Relation::ClosedBy => (styles::ICON_CHECK, styles::green()),
        Relation::RelatesTo => (ICON_RELATED, styles::text_dim()),
    };
    let (tint, text) = if related.is_open() {
        (tint, styles::text())
    } else {
        (styles::text_dim(), styles::text_dim())
    };
    let relation = format!("{icon} {:<RELATION_WIDTH$}", related.relation.label());
    // By display width: a reference is not all single-column glyphs.
    let pad = " ".repeat(ref_width.saturating_sub(wrap::width(reference)));
    let reference = format!("{reference}{pad}  ");
    let used = wrap::width(&relation) + wrap::width(&reference) + detail_body::LEAD;
    let title = wrap::truncate(&related.title, width.saturating_sub(used));

    let rail = Span::styled(detail_body::RAIL, styles::fg(tint));
    detail_body::indented(
        std::slice::from_ref(&rail),
        Line::from(vec![
            Span::styled(relation, styles::fg(tint)),
            Span::styled(reference, styles::fg(styles::cyan())),
            Span::styled(title, styles::fg(text)),
        ]),
    )
}

#[derive(Clone, Copy)]
enum Choice {
    /// To an item of the view's own kind.
    Link(Relation),
    /// The only way GitLab relates an issue to a merge request.  Named from
    /// the merge request's side, since that is where the line lives.
    Mention(Relation),
}

/// Labelled from `kind`'s own side.
fn choices(kind: ItemKind) -> Vec<(&'static str, Choice)> {
    match kind {
        ItemKind::Issue => vec![
            ("blocked by", Choice::Link(Relation::BlockedBy)),
            ("blocks", Choice::Link(Relation::Blocks)),
            ("relates to", Choice::Link(Relation::RelatesTo)),
            ("closed by MR", Choice::Mention(Relation::Closes)),
            ("related MR", Choice::Mention(Relation::RelatesTo)),
        ],
        ItemKind::MergeRequest => vec![
            ("blocked by", Choice::Link(Relation::BlockedBy)),
            ("blocks", Choice::Link(Relation::Blocks)),
            ("closes", Choice::Mention(Relation::Closes)),
            ("relates to", Choice::Mention(Relation::RelatesTo)),
        ],
    }
}

/// The relation also decides what is picked from.
fn pick_relation(item: ItemRef) -> Overlay {
    let kind = item.kind;
    let choices = choices(kind);
    let labels: Vec<String> = choices
        .iter()
        .map(|(label, _)| (*label).to_string())
        .collect();
    Overlay::Chord {
        state: ChordState::new_for_names("Link Type", labels),
        on_complete: Box::new(move |picked, app| {
            let Some(&(label, choice)) = choices.iter().find(|(l, _)| *l == picked) else {
                return;
            };
            let store = app.ctx.engine.read();
            let (issues, mrs) = (store.issues(), store.mrs());
            app.ui.overlay = match choice {
                Choice::Link(relation) => {
                    let rows = match kind {
                        ItemKind::Issue => issue_rows(issues, &item),
                        ItemKind::MergeRequest => mr_rows(mrs, &item),
                    };
                    pick_target(label, kind, rows, move |app, target| {
                        let engine = &app.ctx.engine;
                        app.ctx.report(engine.add_link(&item, &target, relation));
                    })
                }
                // The merge request holds the line, so each side picks the
                // other kind.
                Choice::Mention(relation) => {
                    let (target_kind, rows) = match kind {
                        ItemKind::Issue => (ItemKind::MergeRequest, mr_rows(mrs, &item)),
                        ItemKind::MergeRequest => (ItemKind::Issue, issue_rows(issues, &item)),
                    };
                    pick_target(label, target_kind, rows, move |app, picked| {
                        let (mr, target) = order_mention(item.clone(), picked);
                        let engine = &app.ctx.engine;
                        app.ctx.report(engine.mention_in_mr(&mr, &target, relation));
                    })
                }
            };
        }),
    }
}

/// The merge request first: it carries the line, whichever side asked.
fn order_mention(view: ItemRef, picked: ItemRef) -> (ItemRef, ItemRef) {
    if view.kind == ItemKind::MergeRequest {
        (view, picked)
    } else {
        (picked, view)
    }
}

/// Label and item travel together, so a pick is never read back out of a
/// label.
struct TargetRow {
    label: String,
    subtitle: String,
    item: ItemRef,
}

/// Also takes a typed reference or URL to an item of `target_kind`.
fn pick_target(
    label: &str,
    target_kind: ItemKind,
    rows: Vec<TargetRow>,
    link: impl Fn(&mut App, ItemRef) + 'static,
) -> Overlay {
    let (labels, subtitles): (Vec<String>, Vec<String>) = rows
        .iter()
        .map(|r| (r.label.clone(), r.subtitle.clone()))
        .unzip();
    let accept: fn(&str) -> bool = match target_kind {
        ItemKind::Issue => |input| parse_as(input, ItemKind::Issue).is_some(),
        ItemKind::MergeRequest => |input| parse_as(input, ItemKind::MergeRequest).is_some(),
    };
    Overlay::Picker {
        state: PickerState::new(&format!("Link \u{2014} {label}"), labels, false)
            .with_subtitles(subtitles)
            .with_free_input(accept, "Type to filter, or paste a URL or reference..."),
        on_complete: Box::new(move |values, app| {
            let Some(value) = values.first() else {
                return;
            };
            let listed = rows.iter().find(|r| &r.label == value);
            let typed = || parse_as(value, target_kind);
            if let Some(target) = listed.map(|r| r.item.clone()).or_else(typed) {
                link(app, target);
            }
        }),
    }
}

fn parse_as(input: &str, kind: ItemKind) -> Option<ItemRef> {
    let input = input.trim();
    ItemRef::from_url(input)
        .or_else(|| ItemRef::from_reference(input))
        .filter(|r| r.kind == kind)
}

/// An issue's custom status beats its raw state.
fn issue_rows(issues: &[Arc<Issue>], this: &ItemRef) -> Vec<TargetRow> {
    rows(issues, this, |i| {
        i.status_name().unwrap_or(&i.state).to_string()
    })
}

fn mr_rows(mrs: &[Arc<MergeRequest>], this: &ItemRef) -> Vec<TargetRow> {
    rows(mrs, this, |m| m.state.clone())
}

/// Leaves out `this`: nothing relates to itself. Open items come first, each
/// group in the order given.
fn rows<T: Item>(items: &[Arc<T>], this: &ItemRef, state: impl Fn(&T) -> String) -> Vec<TargetRow> {
    let this = this.reference();
    let mut items: Vec<&Arc<T>> = items.iter().filter(|i| i.reference() != this).collect();
    items.sort_by_key(|i| !i.is_open());
    items
        .into_iter()
        .map(|i| {
            let assignees: Vec<&str> = i.assignees().iter().map(|a| a.username.as_str()).collect();
            let who = if assignees.is_empty() {
                String::new()
            } else {
                format!("  @{}", assignees.join(" @"))
            };
            TargetRow {
                label: format!("{}  {}", i.reference(), i.title()),
                subtitle: state(i) + &who,
                item: i.item_ref(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use glab_core::domain::{ItemRef, RelatedItem, Relation};

    use super::{Choice, at_cursor, choices, find_unlinkable, order_mention, push};
    use crate::app::Overlay;
    use crate::ui::components::detail_body::{DetailBody, Row};
    use glab_core::domain::ItemKind;

    fn related(relation: Relation, gid: &str, iid: &str) -> RelatedItem {
        RelatedItem {
            relation,
            gid: gid.to_string(),
            item: ItemRef::issue("team/infra", iid),
            title: "a related issue".to_string(),
            state: "opened".to_string(),
            web_url: "https://gitlab.example.com/team/infra/-/issues/1".to_string(),
        }
    }

    fn body(related: &[RelatedItem]) -> DetailBody {
        let mut body = DetailBody::default();
        body.begin();
        body.description(Some("the description"), 60);
        push(&mut body, related, 60);
        body
    }

    #[test]
    fn every_related_row_answers_with_its_own_relation() {
        let items = vec![
            related(Relation::BlockedBy, "gid://gitlab/WorkItem/1", "11"),
            related(Relation::Blocks, "gid://gitlab/WorkItem/2", "12"),
            related(Relation::RelatesTo, "gid://gitlab/WorkItem/3", "13"),
        ];
        let mut body = body(&items);

        let rows = body.rows().iter().filter(|r| matches!(r, Row::Related(_)));
        assert_eq!(rows.count(), 3, "one row per relation: {:?}", body.text());

        for row in 0..body.rows().len() {
            let expected = match body.rows()[row] {
                Row::Related(i) => Some(items[i].gid.clone()),
                _ => None,
            };
            body.set_cursor(row);
            assert_eq!(
                at_cursor(&items, &body).map(|r| r.gid.clone()),
                expected,
                "row {row}"
            );
        }
    }

    #[test]
    fn a_mention_is_written_to_whichever_side_is_the_merge_request() {
        let mr = ItemRef::merge_request("team/infra", "7");
        let issue = ItemRef::issue("team/infra", "1");

        for (view, picked) in [(&issue, &mr), (&mr, &issue)] {
            let written = order_mention(view.clone(), picked.clone());
            assert_eq!(written, (mr.clone(), issue.clone()));
        }
    }

    #[test]
    fn a_typed_reference_or_url_is_offered_above_the_rows() {
        use crate::ui::components::picker::PickerAction;
        use crossterm::event::{KeyCode, KeyEvent};

        let row = super::TargetRow {
            label: "team/infra!3  tracked".to_string(),
            subtitle: String::new(),
            item: ItemRef::merge_request("team/infra", "3"),
        };
        for (kind, input, accepted) in [
            (ItemKind::MergeRequest, "team/infra!7", true),
            (
                ItemKind::MergeRequest,
                "https://gitlab.example.com/team/infra/-/merge_requests/7",
                true,
            ),
            (ItemKind::Issue, "team/infra#7", true),
            (
                ItemKind::Issue,
                "https://gitlab.example.com/team/infra/-/issues/7",
                true,
            ),
            (ItemKind::Issue, "team/infra!7", false),
            (ItemKind::MergeRequest, "!7", false),
        ] {
            let rows = vec![super::TargetRow { ..row_clone(&row) }];
            let Overlay::Picker { mut state, .. } = super::pick_target("x", kind, rows, |_, _| {})
            else {
                panic!("a picker");
            };
            for c in input.chars() {
                state.handle_key(&KeyEvent::from(KeyCode::Char(c)));
            }
            assert_eq!(state.free_row().is_some(), accepted, "{kind:?} {input}");
            if accepted {
                let PickerAction::Picked(values) =
                    state.handle_key(&KeyEvent::from(KeyCode::Enter))
                else {
                    panic!("{input} picks itself");
                };
                assert_eq!(
                    super::parse_as(&values[0], kind).map(|r| r.iid),
                    Some("7".to_string())
                );
            }
        }
    }

    fn row_clone(row: &super::TargetRow) -> super::TargetRow {
        super::TargetRow {
            label: row.label.clone(),
            subtitle: row.subtitle.clone(),
            item: row.item.clone(),
        }
    }

    #[test]
    fn both_kinds_offer_blocking_and_unique_labels() {
        for kind in [ItemKind::Issue, ItemKind::MergeRequest] {
            let links: Vec<Relation> = choices(kind)
                .iter()
                .filter_map(|(_, c)| match c {
                    Choice::Link(r) => Some(*r),
                    Choice::Mention(_) => None,
                })
                .collect();
            assert!(
                links.contains(&Relation::BlockedBy) && links.contains(&Relation::Blocks),
                "{kind:?}: {links:?}"
            );
        }
        for kind in [ItemKind::Issue, ItemKind::MergeRequest] {
            let labels: Vec<&str> = choices(kind).iter().map(|(l, _)| *l).collect();
            let mut unique = labels.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), labels.len(), "the chord keys off the label");
        }
    }

    #[test]
    fn only_a_stored_link_between_two_issues_can_be_unlinked() {
        let mut mr = related(Relation::RelatesTo, "gid://gitlab/MergeRequest/9", "9");
        mr.item = ItemRef::merge_request("team/infra", "9");
        let items = vec![
            related(Relation::ClosedBy, "gid://gitlab/MergeRequest/11", "11"),
            mr,
            related(Relation::RelatesTo, "gid://gitlab/WorkItem/7", "12"),
        ];
        let mut body = body(&items);
        let rows: Vec<usize> = (0..body.rows().len())
            .filter(|&r| matches!(body.rows()[r], Row::Related(_)))
            .collect();
        let unlinkable = |kind: ItemKind, body: &DetailBody| {
            find_unlinkable(kind, &items, body).map(|r| r.gid.clone())
        };

        body.set_cursor(rows[0]);
        assert_eq!(
            unlinkable(ItemKind::Issue, &body),
            None,
            "a derived relation has no link"
        );

        body.set_cursor(rows[1]);
        assert_eq!(
            unlinkable(ItemKind::Issue, &body),
            None,
            "a merge request is not a work item the mutation can name"
        );

        body.set_cursor(rows[2]);
        assert_eq!(
            unlinkable(ItemKind::MergeRequest, &body),
            None,
            "a merge request holds no stored link to an issue"
        );
        assert_eq!(
            unlinkable(ItemKind::Issue, &body).as_deref(),
            Some("gid://gitlab/WorkItem/7"),
            "a stored link between two issues can be dropped"
        );
    }

    #[test]
    fn a_merge_request_drops_only_a_dependency_on_another_merge_request() {
        let dependency = |relation| {
            let mut r = related(relation, "gid://gitlab/MergeRequest/9", "9");
            r.item = ItemRef::merge_request("team/infra", "9");
            r
        };
        let mut mentioned = dependency(Relation::RelatesTo);
        mentioned.gid = "gid://gitlab/MergeRequest/8".to_string();
        let issue = related(Relation::Closes, "gid://gitlab/WorkItem/7", "7");
        for (item, expected) in [
            (dependency(Relation::BlockedBy), true),
            (dependency(Relation::Blocks), true),
            (mentioned, false),
            (issue, false),
        ] {
            assert_eq!(
                item.is_unlinkable(ItemKind::MergeRequest),
                expected,
                "{:?} {:?}",
                item.relation,
                item.item.kind
            );
        }
    }
}
