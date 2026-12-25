use std::rc::Rc;

use opencode_kit::servers::ServerKey;
use rustc_hash::{FxHashMap, FxHashSet};

use super::super::hide::is_hidden_until_reply;
use super::{NavSession, Status, ViewInput};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Alias {
    local: usize,
    http: usize,
    // None means both original rows must remain independently actionable.
    display: Option<usize>,
}

#[derive(Default)]
struct Family {
    needs_local: bool,
    needs_http: bool,
    prefer_http: bool,
}

enum Visibility {
    Normal,
    Hidden(usize),
    Separate,
}

impl Family {
    fn display(&self, local: usize, http: usize) -> Option<usize> {
        match (self.needs_local, self.needs_http) {
            (true, true) => None,
            (false, true) => Some(http),
            (false, false) if self.prefer_http => Some(http),
            _ => Some(local),
        }
    }
}

fn completed_after(row: &NavSession, run: &NavSession) -> bool {
    run.status == Status::Working && row.activity > run.activity && run.run_since.is_some_and(|t| t < row.activity)
}

fn actionable(row: &NavSession, other: &NavSession, manual: &impl Fn(&NavSession) -> bool) -> bool {
    match row.status {
        Status::Approval | Status::Question => true,
        Status::Unread | Status::Failed => row.status != other.status || row.activity != other.activity || manual(row),
        Status::Working if other.status != Status::Working => !completed_after(other, row),
        Status::Working | Status::Idle => completed_after(row, other),
    }
}

impl ViewInput {
    pub(crate) fn paired(&self, server: &ServerKey, id: &str) -> bool {
        self.peer(server, id).is_some()
    }

    pub(crate) fn replacement(&self, server: &ServerKey, id: &str) -> Option<&NavSession> {
        let pair = self.aliases.get(id)?;
        let keep = pair.display?;
        let skip = if keep == pair.local { pair.http } else { pair.local };
        (&self.sessions[skip].server == server).then(|| &*self.sessions[keep])
    }

    fn peer(&self, server: &ServerKey, id: &str) -> Option<&NavSession> {
        let pair = self.aliases.get(id)?;
        if server.is_sidecar() {
            Some(&self.sessions[pair.http])
        } else if self.sidecar_alias.as_ref() == Some(server) {
            Some(&self.sessions[pair.local])
        } else {
            None
        }
    }

    pub(crate) fn visible_uid(&self, server: &ServerKey, id: &str) -> String {
        self.replacement(server, id).map_or_else(|| crate::tabs::session_uid(server, id), |row| row.uid.to_string())
    }

    pub(crate) fn shares_row(&self, a: &ServerKey, b: &ServerKey, id: &str) -> bool {
        a == b || self.replacement(a, id).is_some_and(|r| &r.server == b)
            || self.replacement(b, id).is_some_and(|r| &r.server == a)
    }

    pub(crate) fn hide_baseline(&self, server: &ServerKey, id: &str, live: i64) -> i64 {
        self.peer(server, id).map_or(live, |peer| live.max(peer.activity))
    }

    pub(crate) fn hidden_until_reply(&self, row: &NavSession) -> bool {
        is_hidden_until_reply(row, row.hidden_at)
            && self.peer(&row.server, &row.id).is_none_or(|peer| is_hidden_until_reply(peer, row.hidden_at))
    }

    // A single hide owns visibility unless a request needs attention. Two
    // independent hides must each retain their own restore action.
    fn visibility(&self, local: usize, http: usize, has_request: bool) -> Visibility {
        let (l, h) = (&self.sessions[local], &self.sessions[http]);
        let hidden = |s: &NavSession| s.hidden || self.hidden_until_reply(s);
        match (hidden(l), hidden(h)) {
            (false, false) => Visibility::Normal,
            (true, true) => Visibility::Separate,
            _ if has_request => Visibility::Separate,
            (true, false) => Visibility::Hidden(local),
            (false, true) => Visibility::Hidden(http),
        }
    }

    pub(crate) fn select_aliases(&mut self, previous: Option<&Self>, subagents: bool, manual: impl Fn(&NavSession) -> bool) {
        let Some(alias) = &self.sidecar_alias else { return };
        let mut rows: FxHashMap<&str, [Option<usize>; 2]> = FxHashMap::default();
        for (i, row) in self.sessions.iter().enumerate() {
            if row.server.is_sidecar() || &row.server == alias {
                rows.entry(&row.id).or_default()[usize::from(!row.server.is_sidecar())] = Some(i);
            }
        }
        let pairs = Rc::make_mut(&mut self.aliases);
        for &[local, http] in rows.values() {
            if let (Some(local), Some(http)) = (local, http) {
                pairs.insert(self.sessions[local].id.clone(), Alias { local, http, display: None });
            }
        }
        if pairs.is_empty() { return; }

        // Each parent link is visited once. A previously visited, unresolved ID
        // marks a cycle or conflicting ancestry: leave those rows independent.
        // Track which connections actually contain the entire path. A shared
        // session ID alone doesn't make a grandchild reachable on both sides.
        let mut roots = FxHashMap::default();
        let mut path = Vec::new();
        for &id in rows.keys() {
            let mut cur = id;
            let (root, mut complete) = loop {
                if let Some(&known) = roots.get(cur) { break known; }
                let Some(&[local, http]) = rows.get(cur) else { break (Some(cur), [false; 2]) };
                roots.insert(cur, (None, [false; 2]));
                path.push((cur, local.is_some(), http.is_some()));
                if let (Some(a), Some(b)) = (local, http)
                    && self.sessions[a].parent_id != self.sessions[b].parent_id { break (None, [false; 2]); }
                let Some(parent) = local.or(http).and_then(|i| self.sessions[i].parent_id.as_deref()) else {
                    break (Some(cur), [true; 2]);
                };
                cur = parent;
            };
            for (member, local, http) in path.drain(..).rev() {
                complete[0] &= local;
                complete[1] &= http;
                roots.insert(member, (root, complete));
            }
        }

        let pins: FxHashSet<_> = self.pins.iter().map(String::as_str).collect();
        let sectioned: FxHashSet<_> = self.user_sections.iter().flat_map(|u| u.members.iter().map(String::as_str)).collect();
        let placed = |s: &NavSession| pins.contains(&*s.key) || sectioned.contains(&*s.uid);
        let required = |s: &NavSession, other: &NavSession| placed(s)
            || actionable(s, other, &manual) || (other.archived && !s.archived);
        let previous = previous.filter(|prev| prev.sidecar_alias.as_ref() == Some(alias));
        let mut families: FxHashMap<&str, Family> = FxHashMap::default();
        // Use projection's own request targets, including those inherited
        // by a root when subagent rows are disabled.
        let inherited = if !subagents && self.sessions.iter().any(|s| s.parent_id.is_some() && s.request_since.is_some()) {
            super::super::view_model::family_requests(&self.sessions, false)
        } else {
            FxHashMap::default()
        };
        let mut choices = Vec::new();
        for (&id, &[local, http]) in &rows {
            let (Some(root), complete) = roots[id] else {
                // A child attached to different parents needs both original paths.
                for idx in [local, http].into_iter().flatten() {
                    if let Some(pid) = self.sessions[idx].parent_id.as_deref()
                        && let Some(&(Some(parent), _)) = roots.get(pid)
                    {
                        let family = families.entry(parent).or_default();
                        family.needs_local = true;
                        family.needs_http = true;
                    }
                }
                continue;
            };
            let family = families.entry(root).or_default();
            let (Some(a), Some(b)) = (local, http) else {
                // Passive children can follow the displayed parent. A sole root
                // or a child with an action still needs its own connection.
                if let Some(i) = local.or(http) {
                    let s = &self.sessions[i];
                    if s.parent_id.is_none() || s.status != Status::Idle || placed(s) {
                        family.needs_local |= local.is_some();
                        family.needs_http |= http.is_some();
                    }
                }
                continue;
            };
            let (l, h) = (&self.sessions[a], &self.sessions[b]);
            // Fold state belongs to the root's connection. Keep it across child
            // and unrelated selections unless a root is opened or an action owns it.
            if id == root {
                family.prefer_http = match self.selected.as_deref() {
                    Some(key) if key == &*h.key => true,
                    Some(key) if key == &*l.key => false,
                    _ => previous.and_then(|prev| prev.aliases.get(root))
                        .is_some_and(|pair| pair.display == Some(pair.http)),
                };
            }
            let local_request = l.request_since.is_some() || inherited.contains_key(&a);
            let http_request = h.request_since.is_some() || inherited.contains_key(&b);
            let owner = match self.visibility(a, b, local_request || http_request) {
                // A selected orphan would otherwise be promoted to a second root.
                // Redirect passive copies only; never steal an independent action.
                Visibility::Normal if complete[0] != complete[1] => {
                    let (reachable, orphan) = if complete[0] { (a, b) } else { (b, a) };
                    if required(&self.sessions[orphan], &self.sessions[reachable]) { continue; }
                    Some(reachable)
                }
                Visibility::Normal => {
                    family.needs_local |= local_request || required(l, h);
                    family.needs_http |= http_request || required(h, l);
                    None
                }
                Visibility::Hidden(owner) => {
                    family.needs_local |= owner == a;
                    family.needs_http |= owner == b;
                    Some(owner)
                }
                Visibility::Separate => {
                    family.needs_local = true;
                    family.needs_http = true;
                    continue;
                }
            };
            choices.push((root, a, b, owner));
        }
        let pairs = Rc::make_mut(&mut self.aliases);
        for (root, a, b, owner) in choices {
            let Some(keep) = owner.or_else(|| families[root].display(a, b)) else { continue };
            let skip = if keep == a { b } else { a };
            if self.selected.as_deref() == Some(&*self.sessions[skip].key) {
                self.selected = Some(self.sessions[keep].key.to_string());
            }
            if let Some(pair) = pairs.get_mut(&self.sessions[keep].id) {
                pair.display = Some(keep);
            }
        }
    }
}
