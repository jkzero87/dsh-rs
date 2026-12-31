//! The sidebar's groups: the group enum and its heading, the list item model, the row height key, the overdraw and the hits heading.
use super::*;

// ---------------------------------------------------------------------------
// Design task step 4: the grouped sidebar. Rows are bucketed by the local
// date of the last update (the row text is the engine's `label`, sidebar task
// step 2). The app has no date crate, so the local UTC offset is read once
// from libc's `localtime_r` (no new crate: an `extern "C"` declaration only).
// ---------------------------------------------------------------------------

/// The four sidebar groups (design task step 4), in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SidebarGroup {
    Today,
    Yesterday,
    Last7Days,
    Older,
}

impl SidebarGroup {
    /// The heading that heads the group (design task step 4). Rustia
    /// redesign 2 (Juan 2026-12-24): normal case, no slashes.
    fn label(self) -> &'static str {
        match self {
            SidebarGroup::Today => "Today",
            SidebarGroup::Yesterday => "Yesterday",
            SidebarGroup::Last7Days => "Last 7 days",
            SidebarGroup::Older => "Older",
        }
    }
}

/// Which group a session falls into for a given local day (design task step
/// 4). `today` is today's local day number; days at or after it are Today, the
/// day before is Yesterday, the rest within seven days are Last7Days, and
/// anything older is Older.
pub(crate) fn sidebar_group(row_day: i64, today: i64) -> SidebarGroup {
    if row_day >= today {
        SidebarGroup::Today
    } else if row_day == today - 1 {
        SidebarGroup::Yesterday
    } else if row_day >= today - 7 {
        SidebarGroup::Last7Days
    } else {
        SidebarGroup::Older
    }
}

/// The heading that heads a sidebar group (design task step 4). Rustia
/// redesign 2 (Juan 2026-12-24): no longer the 12 px mono hud label —
/// 16 px bold, nn_dim_ink, normal case without the slashes.
pub(super) fn group_header(group: SidebarGroup) -> AnyElement {
    div()
        .px_3()
        .pt_3()
        .pb_1()
        .text_size(px(16.))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::nn_dim_ink())
        .child(group.label())
        .into_any_element()
}

/// The 2026-12-26 task: one item of the virtualized sidebar list — a
/// group label, a session row, the "In conversations" heading, a search
/// hit or the "Archived (n)" toggle, in today's order. The list builds
/// only the visible items (plus a little overdraw); the model drives
/// the splice.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SidebarItem {
    Group(SidebarGroup),
    /// A session row: its index in `ChatView::rows` — the model is
    /// rebuilt every frame before the list lays out, so the index is
    /// valid while the row is built — and its height key.
    Row { ix: usize, key: RowHeightKey },
    HitsHeader,
    Hit { id: String },
    ArchivedToggle,
}

/// The height-relevant facts of a sidebar row (the 2026-12-26 task):
/// the shape (quick / task / running), whether a running row carries
/// its current task item, and the label's length — a task row's title
/// wraps to two lines. The item model carries it, so a change splices
/// the list and the row is measured again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RowHeightKey {
    pub(super) kind: RowKind,
    pub(super) has_current: bool,
    pub(super) title_len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowKind {
    Quick,
    Task,
    Running,
}

/// The 2026-12-26 task: the list's overdraw — 40 px past the visible
/// area ("a little"), so scrolling does not pop cards in.
pub(crate) const SIDEBAR_LIST_OVERDRAW: Pixels = px(40.);

/// The "In conversations" heading (Sessions task STEP 3) — the
/// group-heading style: 16 px bold, nn_dim_ink.
pub(super) fn hits_header() -> AnyElement {
    div()
        .id("in-conversations")
        .px_3()
        .pt_3()
        .pb_1()
        .text_size(px(16.))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::nn_dim_ink())
        .child("In conversations")
        .test_support()
        .into_any_element()
}
