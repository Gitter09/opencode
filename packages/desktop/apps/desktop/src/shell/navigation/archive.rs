//! Removal-selection helper for New navigation
//! (`packages/app/src/shell/navigation/archive.ts`, `opencode#67795`).

use rune::Tx;

use super::view_model::{ListView, Row, SectionKind, ViewInput};
use crate::App;

/// Walk the original order once. Prefer the next surviving row, then the previous one.
fn next_after_removal<'a>(
    before: &'a ListView,
    current: &str,
    survivor: impl Fn(&'a Row) -> Option<&'a str>,
) -> Option<String> {
    let mut previous = None;
    let mut leaving = false;
    for row in before.sections.iter().flat_map(|section| &section.rows) {
        if row.uid() == current {
            if survivor(row).is_some() { return None; }
            leaving = true;
        } else if let Some(uid) = survivor(row) {
            if leaving { return Some(uid.to_owned()); }
            previous = Some(uid);
        }
    }
    if leaving { previous.map(str::to_owned) } else { None }
}

/// A hide can split or join aliases. Only the new projection knows which
/// rows survived. Hidden can still contain the open session while collapsed.
pub(super) fn next_after_hide(before: &ListView, current: &str, input: &ViewInput, after: &ListView) -> Option<String> {
    let active = after.sections.iter().filter(|s| s.kind != SectionKind::Hidden).flat_map(|s| &s.rows);
    if active.clone().any(|row| Some(row.selection_key()) == input.selected.as_deref()) {
        return None;
    }
    let survivors: rustc_hash::FxHashSet<_> = active.map(Row::uid).collect();
    next_after_removal(before, current, |row| {
        let uid = match row {
            Row::Session(r) if r.archived => return (r.uid() == current).then_some(r.uid()),
            Row::Session(r) => input.replacement(&r.session.server, &r.session.id)
                .map_or(r.uid(), |owner| &*owner.uid),
            Row::Draft(_) => row.uid(),
        };
        survivors.contains(uid).then_some(uid)
    })
}

/// Lets a sidebar action's row moves (a pin, an archive, a status change) ride the list's
/// springs, unless the action switched the open page away from `before`: that switch, and the
/// list with it, land at once (the 0 ms switch).
pub fn animate_unless_switched(s: &App, before: &crate::Route, tx: &mut Tx) {
    if *s.route == *before {
        tx.animated();
    }
}

/// The displayed row can belong to a different connection than the open route.
pub(crate) fn visible_uid(s: &App, server: &opencode_kit::servers::ServerKey, id: &str) -> String {
    if s.nav_surface() == crate::tabs::actions::NavSurface::Sessions
        && crate::servers::runtime::sidecar_http_alias().is_some()
    {
        return super::cached_view(s).0.visible_uid(server, id);
    }
    crate::tabs::session_uid(server, id)
}

pub(super) fn select_after_draft_close(s: &mut App, uid: &str, tx: &mut Tx) {
    if s.nav_surface() != crate::tabs::actions::NavSurface::Sessions || s.nav_current().as_deref() != Some(uid) {
        return;
    }
    let (_, view) = super::cached_view(s);
    if let Some(next_uid) = next_after_removal(&view, uid, |row| (row.uid() != uid).then_some(row.uid())) {
        s.nav_select_uid(&next_uid, tx);
    }
}

/// Periodic navigation housekeeping: places the open session (`Placed`) and resurfaces hidden
/// sessions that replied or whose time ran out, their rows moving on the list's springs.
pub fn poll(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
    // A held key stepping through the list places each session it opens at once, so rows don't
    // fade out from under the keyboard on every step (`OpenMode::RapidRepeat`).
    let placed = crate::session::meta::open::repeating(s) && super::place_open(s);
    let moved = super::list::animate_moves(s, tx, |s, _| {
        let placed = super::place_open(s);
        let replied = super::hide::prune_replied(s);
        let expired = super::hide::show_expired(s);
        placed || replied || expired
    });
    placed || moved
}
