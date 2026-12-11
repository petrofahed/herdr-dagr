//! Contract → render model. Where a hand-painted mock fixes its scene,
//! here every row is *derived*
//! from contract data — tree shape from primary deps, attempt nesting from
//! cause chains (a fix round nests under the review that sent it back),
//! dotted futures from declared policy, join strips from gate inputs.
//! The renderer invents nothing (CONTRACT.md, non-goals).

use crate::contract::{Attempt, Doc, Project, Task};
use crate::herdr::Hints;
use crate::style::{self, Style};

#[derive(Clone)]
pub struct Seg(pub String, pub Style);

#[derive(Clone)]
pub struct Row {
    /// Selection identity: attempt id, task id, or future node id.
    pub key: String,
    pub task_id: String,
    pub rail: String,
    pub dotted: bool,
    /// Paint ↩ over the rail's branch position: loop re-entry.
    pub reentry: bool,
    pub glyph: char,
    pub glyph_color: u8,
    pub hot: bool,
    pub name: String,
    pub title: String,
    /// The task's kind, empty for other rows.
    pub kind: String,
    pub title_dim: bool,
    /// Canceled work: the row's words are struck through. Its glyph, state
    /// word and rail are not.
    pub struck: bool,
    /// Inline annotations, placed after the title.
    pub chips: Vec<Seg>,
    /// Lines of their own under a task: what it comes after, its note.
    pub under: Vec<Seg>,
    /// A group's description, drawn under its title.
    pub explain: Option<String>,
    pub model: String,
    /// The status word and its mark or target: what the status column shows.
    pub status: Vec<Seg>,
    /// What a state says beyond that, drawn in the row's note.
    pub status_note: Vec<Seg>,
    /// The open PR the task's work is in (`#42`), on the row that stands
    /// for the task until it is merged. Drawn after the status where the
    /// pane has room.
    pub pr: String,
    /// A fold control standing over a working task: the live view blinks it.
    pub holds_working: bool,
    /// The mark the animation puts in front of the id on this frame.
    pub moving: Option<(char, u8)>,
    pub agent: String,
    pub selectable: bool,
    pub lit: bool,
    pub state: String,
    /// A synthetic recursive-project heading rather than a task/attempt.
    pub project: bool,
    /// A later try, listed under its task.
    pub retry: bool,
    /// The first try's id when this row stands for the whole task.
    pub alias: Option<String>,
    /// Row key of the parent row in the walk (`None` for roots) — ← jumps here.
    pub parent: Option<String>,
    /// The walk put child rows under this one (foldable / zoomable).
    pub has_kids: bool,
    /// Present when the subtree is folded shut under this row.
    pub fold: Option<FoldChip>,
}

/// The composition a folded aggregate carries — folding compresses history,
/// it must not hide an alarm.
#[derive(Clone)]
pub struct FoldChip {
    /// Strongest attention color inside the fold (compact rows tint the
    /// ▸ marker with it).
    pub hot: Option<u8>,
    pub segs: Vec<Seg>,
}

/// A failed/rejected attempt is immutable history, while the task may be
/// queued again before its next attempt exists. That valid contract shape
/// needs a current task stub so readiness can be shown without repainting
/// the prior attempt.
pub(crate) fn needs_queued_stub(task: &Task) -> bool {
    task.state.as_deref() == Some("queued")
        && task
            .attempts
            .iter()
            .max_by_key(|a| a.n.unwrap_or(0))
            .and_then(|a| a.state.as_deref())
            .is_some_and(|state| !matches!(state, "queued" | "working"))
}

pub(crate) fn needs_current_stub(task: &Task) -> bool {
    (!task.attempts.is_empty() && task.state.as_deref() == Some("canceled"))
        || needs_queued_stub(task)
}

impl Row {
    /// Mark the row canceled (or not), notes and criteria included.
    /// The mark in front of the id: the glyph, or this frame of its movement.
    pub fn mark(&self) -> (char, u8) {
        self.moving.unwrap_or((self.glyph, self.glyph_color))
    }

    /// A folded or open group over working work, or a working task itself.
    pub fn animates(&self) -> bool {
        if self.project {
            self.holds_working
        } else {
            !self.dotted && self.state == "working"
        }
    }

    /// The row as animation step `step` draws it. A working task's mark
    /// spins; a fold control keeps its arrow and alternates its colour.
    pub fn at_step(&self, step: usize) -> Row {
        let mut row = self.clone();
        row.moving = Some(if self.project {
            let blue = (step / BLINK_STEPS).is_multiple_of(2);
            (self.glyph, if blue { style::WORKING } else { self.glyph_color })
        } else {
            (SPINNER[step % SPINNER.len()], style::WORKING)
        });
        row
    }

    fn set_struck(&mut self, on: bool) {
        self.struck = on;
        for Seg(_, style) in &mut self.chips {
            style.strike = on;
        }
    }

    fn blank(key: &str, task_id: &str, state: &str) -> Self {
        Row {
            key: key.into(),
            task_id: task_id.into(),
            rail: String::new(),
            dotted: false,
            reentry: false,
            glyph: '·',
            glyph_color: style::MUTED,
            hot: false,
            name: String::new(),
            title: String::new(),
            kind: String::new(),
            title_dim: false,
            struck: false,
            chips: Vec::new(),
            under: Vec::new(),
            explain: None,
            model: String::new(),
            status: Vec::new(),
            status_note: Vec::new(),
            pr: String::new(),
            holds_working: false,
            moving: None,
            agent: String::new(),
            selectable: false,
            lit: false,
            state: state.into(),
            project: false,
            retry: false,
            alias: None,
            parent: None,
            has_kids: false,
            fold: None,
        }
    }
}

pub struct QueueItem {
    pub task_id: String,
    pub kind: String,
    pub state: String,
    pub label: String,
    pub minutes: i64,
    pub who: String,
}

pub struct Scene {
    pub rows: Vec<Row>,
    pub queue: Vec<QueueItem>,
    pub run_title: String,
    /// The run id and its clock, one whole figure per entry.
    pub run_meta: Vec<String>,
    /// The flow counts (`wip 2`, `rework 0%`), one whole figure per entry.
    pub run_counts: Vec<String>,
    /// The selection normalized to its owning task id — attempt keys and
    /// future-node keys resolve to the task, so panels that think in tasks
    /// (the attention queue) highlight correctly (gpt F18).
    pub selected_task: Option<String>,
    /// Present while the trace is re-rooted at one branch.
    pub zoom: Option<ZoomNote>,
    /// `run.purpose` as one paragraph (at most one entry), drawn under the title.
    pub purpose: Vec<String>,
    /// Rows the purpose may use and stay pinned. `None` is unbounded
    /// (snapshots); `Some(0)` hides it. The interactive view sets it from
    /// the pane height after `build`.
    pub band_rows: Option<usize>,
    pub detail: Detail,
    /// The run's team as drawn (see `team.rs`). `build` leaves it `None`;
    /// the view and snapshots fill it, so records without a team draw as
    /// before.
    pub team: Option<crate::team::TeamView>,
    pub recovery: Option<crate::resume::Recovery>,
    pub recovery_expanded: bool,
    pub recovery_disk_error: Option<String>,
    /// Rows the team section may use in the cockpit layout. `None` is
    /// unbounded (snapshots, and the sidecar panel, which scrolls).
    pub team_rows: Option<usize>,
    /// Lines from the top of the frame that the sidecar's right column may
    /// reach before the queue's entries are capped. `None` is unbounded
    /// (snapshots, and a pane that holds the whole column).
    pub column_rows: Option<usize>,
    /// The live view's animation step. `None` (snapshots, and the `*` glyph
    /// override) draws the fixed marks.
    pub anim: Option<usize>,
}

/// Animation steps a fold control spends in each of its two colours.
const BLINK_STEPS: usize = 3;

/// The working task's mark, one terminal column each and text, not emoji.
pub const SPINNER: [char; 8] = ['·', '✢', '✶', '✻', '✽', '✻', '✶', '✢'];

/// Zoom state the renderer surfaces: which row the trace is re-rooted at,
/// and how many attention items live OUTSIDE the zoom — a zoom narrows the
/// view, it must not hide an alarm silently.
pub struct ZoomNote {
    pub root: String,
    pub outside: usize,
}

/// How much the view shows: `-` and `+` move between the levels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Detail {
    /// Phase titles and one entry per task.
    Less,
    #[default]
    Normal,
    /// Also every task's note and what it comes after.
    More,
}

/// Interactive view state that shapes the scene: zoom re-roots the walk at
/// one row, folds collapse subtrees into their top row. Tests pass
/// `&ViewOpts::default()`, which folds nothing.
#[derive(Default)]
pub struct ViewOpts<'a> {
    pub zoom: Option<&'a str>,
    pub folded: Option<&'a std::collections::HashSet<String>>,
    /// `Some` folds the phases that are not current (see [`default_folded`]),
    /// except the ones named here, which the viewer opened.
    pub opened: Option<&'a std::collections::HashSet<String>>,
    pub detail: Detail,
    /// `p`: leave the phase explanations out.
    pub quiet: bool,
}

/// Minutes since epoch from an ISO-8601 timestamp. Real validation, not a
/// shape check: calendar ranges (leap years included), optional seconds
/// and fraction, and a `Z` / `±HH:MM` offset that is normalized into UTC
/// before any arithmetic. `None` for anything invalid — the renderer then
/// claims no duration rather than a wrong one, and `dagr check` E180
/// rides the same parser so the two can never disagree.
pub fn parse_min(ts: &str) -> Option<i64> {
    let b = ts.as_bytes();
    if b.len() < 16 {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| -> Option<i64> {
        let s = ts.get(r)?;
        if s.bytes().all(|c| c.is_ascii_digit()) { s.parse().ok() } else { None }
    };
    if b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b' ') || b[13] != b':' {
        return None;
    }
    let (y, m, d) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hh, mm) = (digits(11..13)?, digits(14..16)?);
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let mdays = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if !(1..=mdays).contains(&d) || hh > 23 || mm > 59 {
        return None;
    }
    // optional :SS(.fraction), then Z / ±HH:MM / nothing (bare = UTC)
    let mut i = 16;
    if b.get(i) == Some(&b':') {
        let ss = digits(i + 1..i + 3)?;
        if ss > 60 {
            return None; // leap second tolerated, 61+ is not
        }
        i += 3;
        if b.get(i) == Some(&b'.') {
            i += 1;
            let frac = i;
            while b.get(i).is_some_and(|c| c.is_ascii_digit()) {
                i += 1;
            }
            if i == frac {
                return None;
            }
        }
    }
    let off_min: i64 = match b.get(i) {
        None => 0,
        Some(b'Z') if i + 1 == b.len() => 0,
        Some(sign @ (b'+' | b'-')) => {
            let oh = digits(i + 1..i + 3)?;
            if b.get(i + 3) != Some(&b':') || i + 6 != b.len() {
                return None;
            }
            let om = digits(i + 4..i + 6)?;
            if oh > 23 || om > 59 {
                return None;
            }
            let v = oh * 60 + om;
            if *sign == b'+' { v } else { -v }
        }
        _ => return None,
    };
    // days_from_civil (Howard Hinnant), no external deps
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 1440 + hh * 60 + mm - off_min)
}

/// Seconds since epoch from the same timestamps [`parse_min`] accepts (it
/// does the validation); seconds come from `:SS` when present, a leap
/// second counts as 59.
pub fn parse_secs(ts: &str) -> Option<i64> {
    let min = parse_min(ts)?;
    let ss = match ts.as_bytes().get(16) {
        Some(b':') => ts.get(17..19)?.parse::<i64>().ok()?.min(59),
        _ => 0,
    };
    Some(min * 60 + ss)
}

fn clock(ts: &str) -> &str {
    ts.get(11..16).unwrap_or(ts)
}

/// Bounded streak marks. Streaks are small in practice; a hostile value
/// must render as ink, not as a terminal-width (or memory-width) of glyphs.
pub fn streak_marks(streak: Option<u64>) -> String {
    let s = streak.unwrap_or(1).max(1);
    if s <= 3 {
        "✗".repeat(s as usize)
    } else {
        format!("✗×{s}")
    }
}

// ── node graph over attempts ────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum NodeRef {
    A(usize, usize), // task index, attempt index
    T(usize),        // task with no attempts (stub row)
}

struct Ix<'a> {
    tasks: &'a [Task],
    projects: &'a [Project],
    task_by_id: std::collections::HashMap<&'a str, usize>,
    project_by_id: std::collections::HashMap<&'a str, usize>,
    attempt_by_id: std::collections::HashMap<&'a str, (usize, usize)>,
    task_selectable: Vec<bool>,
    project_selectable: Vec<bool>,
    attempt_selectable: Vec<Vec<bool>>,
    /// One cycle-safe, memoized visual home per task. Gate fan-in can share
    /// large subgraphs, so resolving this on demand would repeat that work.
    task_projects: Vec<Option<usize>>,
    /// attempt order per task, sorted by n
    order: Vec<Vec<usize>>,
    /// Each task's place in dependency order.
    rank: Vec<usize>,
    team: Vec<crate::contract::TeamMember>,
    #[cfg(test)]
    scope_resolution_calls: usize,
    #[cfg(test)]
    scope_resolution_evaluations: usize,
}

impl<'a> Ix<'a> {
    fn new(doc: &'a Doc) -> Self {
        let tasks: &[Task] = doc.tasks.as_deref().unwrap_or(&[]);
        let projects = doc.projects.as_slice();
        let mut node_counts: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        let mut project_counts: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for task in tasks {
            if let Some(id) = task.id.as_deref().filter(|id| crate::contract::valid_identity(id)) {
                *node_counts.entry(id).or_default() += 1;
            }
            for attempt in &task.attempts {
                if let Some(id) = attempt
                    .id
                    .as_deref()
                    .filter(|id| crate::contract::valid_identity(id))
                {
                    *node_counts.entry(id).or_default() += 1;
                }
            }
        }
        for project in projects {
            if let Some(id) = project
                .id
                .as_deref()
                .filter(|id| crate::contract::valid_identity(id))
            {
                *project_counts.entry(id).or_default() += 1;
            }
        }
        let project_row_keys: std::collections::HashSet<String> = project_counts
            .keys()
            .map(|id| format!("project:{id}"))
            .collect();
        let mut task_by_id = std::collections::HashMap::new();
        let mut project_by_id = std::collections::HashMap::new();
        let mut attempt_by_id = std::collections::HashMap::new();
        let mut task_selectable = Vec::with_capacity(tasks.len());
        let mut attempt_selectable = Vec::with_capacity(tasks.len());
        let mut order = Vec::new();
        for (ti, t) in tasks.iter().enumerate() {
            let task_ok = t.id.as_deref().is_some_and(|id| {
                crate::contract::valid_identity(id)
                    && node_counts.get(id) == Some(&1)
                    && !project_row_keys.contains(id)
            });
            task_selectable.push(task_ok);
            if task_ok {
                task_by_id.insert(t.id.as_deref().expect("validated task id"), ti);
            }
            let mut idx: Vec<usize> = (0..t.attempts.len()).collect();
            idx.sort_by_key(|&ai| t.attempts[ai].n.unwrap_or(0));
            let mut selectable = vec![false; t.attempts.len()];
            for &ai in &idx {
                let attempt_ok = task_ok
                    && t.attempts[ai].id.as_deref().is_some_and(|id| {
                        crate::contract::valid_identity(id) && node_counts.get(id) == Some(&1)
                            && !project_row_keys.contains(id)
                    });
                selectable[ai] = attempt_ok;
                if attempt_ok {
                    attempt_by_id.insert(
                        t.attempts[ai].id.as_deref().expect("validated attempt id"),
                        (ti, ai),
                    );
                }
            }
            attempt_selectable.push(selectable);
            order.push(idx);
        }
        let mut project_selectable = Vec::with_capacity(projects.len());
        for (pi, p) in projects.iter().enumerate() {
            let project_ok = p.id.as_deref().is_some_and(|id| {
                crate::contract::valid_identity(id)
                    && project_counts.get(id) == Some(&1)
                    && !node_counts.contains_key(format!("project:{id}").as_str())
            });
            project_selectable.push(project_ok);
            if project_ok {
                project_by_id.insert(p.id.as_deref().expect("validated project id"), pi);
            }
        }
        let mut ix = Ix {
            tasks,
            projects,
            task_by_id,
            project_by_id,
            attempt_by_id,
            task_selectable,
            project_selectable,
            attempt_selectable,
            task_projects: vec![None; tasks.len()],
            order,
            rank: Vec::new(),
            team: doc.team_members(),
            #[cfg(test)]
            scope_resolution_calls: 0,
            #[cfg(test)]
            scope_resolution_evaluations: 0,
        };
        let mut states = vec![0u8; tasks.len()];
        let mut memo = vec![None; tasks.len()];
        let mut calls = 0usize;
        let mut evaluations = 0usize;
        for ti in 0..tasks.len() {
            ix.resolve_task_project(ti, &mut states, &mut memo, &mut calls, &mut evaluations);
        }
        ix.task_projects = memo.into_iter().map(|scope| scope.unwrap_or(None)).collect();
        ix.rank = ix.dependency_rank();
        #[cfg(test)]
        {
            ix.scope_resolution_calls = calls;
            ix.scope_resolution_evaluations = evaluations;
        }
        ix
    }

    fn task_index(&self, n: NodeRef) -> usize {
        match n {
            NodeRef::A(ti, _) | NodeRef::T(ti) => ti,
        }
    }

    fn project_parent(&self, pi: usize) -> Option<usize> {
        self.projects
            .get(pi)
            .and_then(|p| p.parent.as_deref())
            .and_then(|id| self.project_by_id.get(id).copied())
    }

    /// Nearest shared project; `None` is the run/root project.
    fn project_lca(&self, a: Option<usize>, b: Option<usize>) -> Option<usize> {
        let (Some(a), Some(b)) = (a, b) else { return None };
        let mut ancestors = std::collections::HashSet::new();
        let mut cur = Some(a);
        while let Some(pi) = cur {
            if !ancestors.insert(pi) {
                break;
            }
            cur = self.project_parent(pi);
        }
        let mut seen = std::collections::HashSet::new();
        let mut cur = Some(b);
        while let Some(pi) = cur {
            if !seen.insert(pi) {
                return None;
            }
            if ancestors.contains(&pi) {
                return Some(pi);
            }
            cur = self.project_parent(pi);
        }
        None
    }

    /// Resolve a task's visual home once. State 1 is the active DFS stack and
    /// fails a malformed cycle closed to the run root; state 2 is memoized.
    fn resolve_task_project(
        &self,
        ti: usize,
        states: &mut [u8],
        memo: &mut [Option<Option<usize>>],
        calls: &mut usize,
        evaluations: &mut usize,
    ) -> Option<usize> {
        *calls += 1;
        match states.get(ti).copied() {
            Some(2) => return memo[ti].unwrap_or(None),
            Some(1) | None => return None,
            Some(_) => {}
        }
        states[ti] = 1;
        *evaluations += 1;
        let task = &self.tasks[ti];
        let explicit = task
            .project
            .as_deref()
            .and_then(|id| self.project_by_id.get(id).copied());
        let scope = if explicit.is_some() || task.kind.as_deref() != Some("gate") {
            explicit
        } else {
            let inputs = task.inputs.as_ref().unwrap_or(&task.deps);
            let mut input_tasks =
                inputs.iter().filter_map(|id| self.task_by_id.get(id.as_str()).copied());
            if let Some(first) = input_tasks.next() {
                let mut common =
                    self.resolve_task_project(first, states, memo, calls, evaluations);
                for input in input_tasks {
                    let input_scope =
                        self.resolve_task_project(input, states, memo, calls, evaluations);
                    common = self.project_lca(common, input_scope);
                }
                common
            } else {
                None
            }
        };
        states[ti] = 2;
        memo[ti] = Some(scope);
        scope
    }

    /// A task has one visual home. A gate without an explicit home lives at
    /// the nearest project shared by every input (the run root if streams
    /// cross top-level projects).
    fn task_project(&self, ti: usize) -> Option<usize> {
        self.task_projects.get(ti).copied().flatten()
    }

    fn project_is_within(&self, child: Option<usize>, ancestor: usize) -> bool {
        let mut cur = child;
        let mut seen = std::collections::HashSet::new();
        while let Some(pi) = cur {
            if pi == ancestor {
                return true;
            }
            if !seen.insert(pi) {
                break;
            }
            cur = self.project_parent(pi);
        }
        false
    }

    fn attempt(&self, n: NodeRef) -> Option<&'a Attempt> {
        match n {
            NodeRef::A(ti, ai) => Some(&self.tasks[ti].attempts[ai]),
            NodeRef::T(_) => None,
        }
    }

    fn task_of(&self, n: NodeRef) -> &'a Task {
        match n {
            NodeRef::A(ti, _) | NodeRef::T(ti) => &self.tasks[ti],
        }
    }

    fn latest_attempt(&self, ti: usize) -> Option<NodeRef> {
        self.order[ti].last().map(|&ai| NodeRef::A(ti, ai))
    }

    fn current_node(&self, ti: usize) -> NodeRef {
        if needs_current_stub(&self.tasks[ti]) {
            NodeRef::T(ti)
        } else {
            self.latest_attempt(ti).unwrap_or(NodeRef::T(ti))
        }
    }

    /// Inputs before the tasks that take them, record order otherwise. Tasks
    /// on a cycle keep their record order at the end.
    fn dependency_rank(&self) -> Vec<usize> {
        let n = self.tasks.len();
        let mut waiting = vec![0usize; n];
        let mut feeds: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (ti, task) in self.tasks.iter().enumerate() {
            for id in task.links() {
                if let Some(&dep) = self.task_by_id.get(id) {
                    waiting[ti] += 1;
                    feeds[dep].push(ti);
                }
            }
        }
        let mut ready: std::collections::BTreeSet<usize> = (0..n).filter(|&ti| waiting[ti] == 0).collect();
        let mut rank = vec![usize::MAX; n];
        let mut next = 0usize;
        while let Some(ti) = ready.pop_first() {
            rank[ti] = next;
            next += 1;
            for &to in &feeds[ti] {
                waiting[to] -= 1;
                if waiting[to] == 0 {
                    ready.insert(to);
                }
            }
        }
        for place in rank.iter_mut().filter(|r| **r == usize::MAX) {
            *place = next;
            next += 1;
        }
        rank
    }

    /// Split a scope's own tasks (in dependency order) into those listed
    /// before its child groups and those that take from one of them.
    fn around_groups(&self, nodes: Vec<NodeRef>, groups: &[usize]) -> (Vec<NodeRef>, Vec<NodeRef>) {
        let grouped = |ti: usize| groups.iter().any(|&pi| self.project_is_within(self.task_project(ti), pi));
        let (mut before, mut after) = (Vec::new(), Vec::new());
        let mut later: std::collections::HashSet<usize> = Default::default();
        for n in nodes {
            let ti = self.task_index(n);
            let takes = self.tasks[ti]
                .links()
                .iter()
                .filter_map(|id| self.task_by_id.get(id))
                .any(|&dep| later.contains(&dep) || grouped(dep));
            if takes {
                later.insert(ti);
                after.push(n);
            } else {
                before.push(n);
            }
        }
        (before, after)
    }

    /// The row that stands for task `ti`: its only try, or the task itself.
    fn head(&self, ti: usize) -> NodeRef {
        match self.order[ti][..] {
            [only] if !needs_current_stub(&self.tasks[ti]) => NodeRef::A(ti, only),
            _ => NodeRef::T(ti),
        }
    }

    /// The tries listed under the head: every one after the first, or all of
    /// them while the task waits for its next.
    fn tries(&self, ti: usize) -> &[usize] {
        let order = &self.order[ti][..];
        if needs_current_stub(&self.tasks[ti]) {
            order
        } else {
            order.get(1..).unwrap_or(&[])
        }
    }

    fn key_of(&self, n: NodeRef) -> String {
        match n {
            NodeRef::A(ti, ai) if self.attempt_selectable[ti][ai] => self.tasks[ti].attempts[ai]
                .id
                .clone()
                .expect("selectable attempt has id"),
            NodeRef::A(ti, ai) => format!("\u{1f}invalid:attempt:{ti}:{ai}"),
            NodeRef::T(ti) if self.task_selectable[ti] => self.tasks[ti]
                .id
                .clone()
                .expect("selectable task has id"),
            NodeRef::T(ti) => format!("\u{1f}invalid:task:{ti}"),
        }
    }

    fn node_selectable(&self, n: NodeRef) -> bool {
        match n {
            NodeRef::A(ti, ai) => self.attempt_selectable[ti][ai],
            NodeRef::T(ti) => self.task_selectable[ti],
        }
    }

    fn project_key(&self, pi: usize) -> String {
        if self.project_selectable[pi] {
            format!(
                "project:{}",
                self.projects[pi].id.as_deref().expect("selectable project has id")
            )
        } else {
            format!("\u{1f}invalid:project:{pi}")
        }
    }

    /// Display name: first attempt shows the bare task id, later attempts
    /// their `T·aN` id (the reference grammar).
    fn display_name(&self, n: NodeRef) -> String {
        match n {
            NodeRef::A(ti, ai) => {
                let a = &self.tasks[ti].attempts[ai];
                if a.n.unwrap_or(1) <= 1 {
                    self.tasks[ti].id.clone().unwrap_or_default()
                } else {
                    a.id.clone().unwrap_or_default()
                }
            }
            NodeRef::T(ti) => self.tasks[ti].id.clone().unwrap_or_default(),
        }
    }

    /// The role on the team behind a session name, or the name itself.
    fn role(&self, name: &str, pane: Option<&str>) -> String {
        let is = |field: &Option<String>| field.as_deref().is_some_and(|f| f.eq_ignore_ascii_case(name));
        self.team
            .iter()
            .find(|m| !name.is_empty() && (is(&m.agent) || is(&m.role)))
            .or_else(|| self.team.iter().find(|m| pane.is_some() && m.pane.as_deref() == pane))
            .and_then(|m| m.role.clone())
            .unwrap_or_else(|| name.to_string())
    }

    /// Every input that has not completed successfully, in `deps` then
    /// `inputs` order. A failure or cancellation stays unmet: downstream work
    /// does not become ready because its blocker stopped.
    fn unmet(&self, task: &'a Task) -> Vec<(&'a str, u8)> {
        task.links()
            .into_iter()
            .filter_map(|dep| {
                let state = self
                    .task_by_id
                    .get(dep)
                    .and_then(|&ti| self.tasks[ti].state.as_deref())
                    .unwrap_or("queued");
                (state != "done").then(|| (dep, style::state_color(state)))
            })
            .collect()
    }

    /// One queued projection shared by rows, projects, folds, focus and the
    /// attention queue. Only an assignment claims work: an owner alone does
    /// not.
    fn queued_signal(&self, ti: usize) -> &'static str {
        let task = &self.tasks[ti];
        if !self.unmet(task).is_empty() {
            return "waiting";
        }
        if task.kind.as_deref() == Some("question") || task.delivery().needs == Some("approval") {
            return "needs_answer";
        }
        match self.attempt(self.current_node(ti)).and_then(Attempt::accepted) {
            Some(false) => "waits_reply",
            Some(true) => "working",
            None => "unclaimed",
        }
    }

    /// One task-level projection shared by rows, projects, folds, focus and
    /// the attention queue. Readiness remains derived from declared facts.
    fn task_signal(&self, ti: usize) -> &'static str {
        let task = &self.tasks[ti];
        let raw = task.state.as_deref().unwrap_or("");
        let latest = self.latest_attempt(ti).and_then(|n| self.attempt(n));
        let attempt_state = latest.and_then(|a| a.state.as_deref());
        if raw == "canceled" {
            if task.attempts.iter().any(|a| a.state.as_deref() == Some("lost")) {
                return "lost";
            }
            if task.attempts.iter().any(|a| a.state.as_deref() == Some("working")) {
                return "working";
            }
            return "canceled";
        }
        if raw == "blocked" {
            return "blocked";
        }
        if raw == "review" {
            // a review by the owner of the run is theirs to answer
            let yours = task.owner.as_deref().is_some_and(|o| ["owner", "you"].contains(&o));
            return if yours { "needs_answer" } else { "review" };
        }
        match attempt_state {
            Some("lost") => return "lost",
            Some("settled_unverified") => return "settled_unverified",
            _ => {}
        }
        if raw == "working" || attempt_state == Some("working") {
            return if latest.and_then(Attempt::accepted) == Some(false) { "waits_reply" } else { "working" };
        }
        match raw {
            "queued" => self.queued_signal(ti),
            "done" => {
                let d = task.delivery();
                if d.needs == Some("approval") {
                    "needs_answer"
                } else if d.installed.is_some() && !matches!(d.needs, Some("merge" | "install")) {
                    "live"
                } else if d.merged.is_some() {
                    "merged"
                } else {
                    "done"
                }
            }
            "failed" | "rejected" => "failed",
            "settled_unverified" => "settled_unverified",
            _ => "invalid",
        }
    }
}

// ── scene build ─────────────────────────────────────────────────────

/// The node forest the walk draws: every attempt (or task stub), its
/// children, and the roots — shared by `build`, `settled_roots`, and
/// nothing else, so the two can never disagree about tree shape.
struct Forest {
    all: Vec<NodeRef>,
    children: Vec<Vec<NodeRef>>,
    index: std::collections::HashMap<NodeRef, usize>,
    roots: Vec<NodeRef>,
}

fn forest(ix: &Ix) -> Forest {
    let mut by_rank: Vec<usize> = (0..ix.tasks.len()).collect();
    by_rank.sort_by_key(|&ti| ix.rank[ti]);
    let mut all = Vec::new();
    let mut children = Vec::new();
    let mut roots = Vec::new();
    for ti in by_rank {
        let head = ix.head(ti);
        let tries: Vec<NodeRef> = ix.tries(ti).iter().map(|&ai| NodeRef::A(ti, ai)).collect();
        roots.push(head);
        all.push(head);
        children.push(tries.clone());
        for node in tries {
            all.push(node);
            children.push(Vec::new());
        }
    }
    let index = all.iter().enumerate().map(|(i, &n)| (n, i)).collect();
    Forest { all, children, index, roots }
}

/// The state a row displays: the task's own for its current node, the
/// attempt's for history. Fold summaries ride this, so a fold can never hide
/// what the trace would have shown.
fn effective_state(ix: &Ix, n: NodeRef) -> String {
    let ti = ix.task_index(n);
    match ix.attempt(n) {
        Some(a) if ix.current_node(ti) != n => a.state.as_deref().unwrap_or("queued").to_string(),
        None if ix.task_of(n).state.as_deref() == Some("canceled") => "canceled".to_string(),
        _ => ix.task_signal(ti).to_string(),
    }
}

/// The right column of a row in state `signal`: one word per state. `task`
/// is set for the row that stands for the task, which alone tells what the
/// task still needs.
fn status_words(ix: &Ix, ti: usize, n: NodeRef, signal: &str, task: bool) -> Vec<Seg> {
    let t = &ix.tasks[ti];
    let attempt = ix.attempt(n);
    let who = |name: Option<&str>| {
        let pane = attempt.and_then(|a| a.locator.as_ref()).and_then(|l| l.pane.as_deref());
        name.map(|name| ix.role(name, pane)).filter(|role| !role.is_empty())
    };
    let one = |word: &str, style: Style| vec![Seg(word.into(), style)];
    let named = |word: &str, style: Style, name: Option<&str>, name_style: Style| {
        let mut out = vec![Seg(word.into(), style)];
        if let Some(role) = who(name) {
            out.push(Seg(" · ".into(), style));
            out.push(Seg(role, name_style));
        }
        out
    };
    let actor = attempt.and_then(|a| a.actor.as_deref()).or(t.owner.as_deref());
    let queued = Style::bold(style::QUEUED);
    let needs = |more: &str, mut out: Vec<Seg>| {
        out.push(Seg(format!(" · waits {more}"), Style::fg(style::QUEUED)));
        out
    };
    match signal {
        "waiting" => {
            let mut out = one("waits ", Style::dim(style::QUEUED));
            for (i, (id, color)) in ix.unmet(t).into_iter().enumerate() {
                if i > 0 {
                    out.push(Seg(", ".into(), Style::dim(style::QUEUED)));
                }
                out.push(Seg(id.to_string(), Style::bold(color)));
            }
            out
        }
        "unclaimed" => one("unclaimed", queued),
        "waits_reply" => named("waits reply", queued, actor, queued),
        "working" => {
            let blue = Style::bold(style::WORKING);
            named("working", blue, actor, blue)
        }
        "review" => {
            let amber = Style::bold(style::REVIEW);
            named("waits review", amber, t.owner.as_deref(), amber)
        }
        "needs_answer" => one("waits you", Style::bold(style::REVIEW)),
        "blocked" => one("blocked", Style::bold(style::BLOCKED)),
        "lost" => one("lost", Style::bold(style::BLOCKED)),
        "settled_unverified" => one("unverified", Style::fg(style::EV_HEURISTIC)),
        "failed" | "rejected" => {
            let sent_back = attempt.and_then(|a| a.state.as_deref()) == Some("rejected")
                || t.kind.as_deref() == Some("review");
            one("failed", Style::fg(if sent_back { style::REJECTED } else { style::FAILED }))
        }
        "canceled" => one("canceled", Style::dim(style::MUTED)),
        "done" | "merged" | "live" => {
            let out = one(signal, Style::fg(style::DONE));
            match t.delivery().needs.filter(|_| task) {
                Some("merge") if signal == "done" => needs("merge", out),
                Some("install") if signal == "merged" => needs("install", out),
                _ => out,
            }
        }
        _ => one("queued", Style::dim(style::QUEUED)),
    }
}

/// Every state a task can be counted under, strongest attention first, with
/// the word a count uses.
const SIGNALS: [(&str, &str); 14] = [
    ("blocked", "blocked"),
    ("lost", "lost"),
    ("review", "waits review"),
    ("needs_answer", "waits you"),
    ("settled_unverified", "unverified"),
    ("working", "working"),
    ("waiting", "waiting"),
    ("unclaimed", "unclaimed"),
    ("waits_reply", "waits reply"),
    ("failed", "failed"),
    ("canceled", "canceled"),
    ("done", "done"),
    ("merged", "merged"),
    ("live", "live"),
];
const SIGNAL_KINDS: usize = SIGNALS.len();

/// The word for a state wherever it stands alone: rows, counts and headings.
pub fn state_word(signal: &str) -> &str {
    SIGNALS.iter().find(|(s, _)| *s == signal).map_or(signal, |(_, word)| word)
}

fn tally_signal(state: &str, states: &mut [usize; SIGNAL_KINDS]) {
    let state = if state == "rejected" { "failed" } else { state };
    let done = SIGNALS.iter().position(|(s, _)| *s == "done").expect("done is a signal");
    states[SIGNALS.iter().position(|(s, _)| *s == state).unwrap_or(done)] += 1;
}

/// Finished or canceled tasks in a tally.
fn closed(counts: &[usize; SIGNAL_KINDS]) -> usize {
    counts[10..].iter().sum()
}

/// The composition a fold hides. These are counts, not a second rendering of
/// the folded root task.
fn fold_chip(states: &[usize; SIGNAL_KINDS]) -> FoldChip {
    let mut segs = Vec::new();
    let mut hot = None;
    for ((state, label), &count) in SIGNALS.iter().zip(states) {
        if count == 0 {
            continue;
        }
        let col = style::state_color(state);
        // activity/settled categories show but do not make the fold an alarm
        let live = signal_is_hot(state);
        if live && hot.is_none() {
            hot = Some(col);
        }
        segs.push(Seg(
            format!(" · {} {count} {label}", style::state_glyph(state)),
            if live { Style::bold(col) } else { Style::dim(col) },
        ));
    }
    FoldChip { hot, segs }
}

/// Row keys of what `z` folds: the topmost groups whose tasks are all
/// settled, and the tries of other settled tasks. Attention states never fold
/// away.
pub fn settled_roots(doc: &Doc) -> Vec<String> {
    let ix = Ix::new(doc);
    let settled = |ti: usize| matches!(ix.task_signal(ti), "done" | "merged" | "live" | "failed" | "canceled");
    let group_settled = |pi: usize| {
        let mut inside = (0..ix.tasks.len()).filter(|&ti| ix.project_is_within(ix.task_project(ti), pi)).peekable();
        inside.peek().is_some() && inside.all(settled)
    };
    let groups: Vec<usize> = (0..ix.projects.len()).filter(|&pi| group_settled(pi)).collect();
    let mut out: Vec<String> = groups
        .iter()
        .filter(|&&pi| !ix.project_parent(pi).is_some_and(|parent| groups.contains(&parent)))
        .map(|&pi| ix.project_key(pi))
        .collect();
    for ti in 0..ix.tasks.len() {
        let hidden = groups.iter().any(|&pi| ix.project_is_within(ix.task_project(ti), pi));
        if !hidden && settled(ti) && !ix.tries(ti).is_empty() {
            out.push(ix.key_of(ix.head(ti)));
        }
    }
    out
}

/// Row keys of `key`'s ancestors, nearest first — the fold path that must
/// open for the row to be visible. A task's first try is its own row, so its
/// id leads to the task.
pub fn ancestors(doc: &Doc, key: &str) -> Vec<String> {
    let ix = Ix::new(doc);
    let mut out = Vec::new();
    let mut project_cur = key
        .strip_prefix("project:")
        .and_then(|id| ix.project_by_id.get(id).copied());
    let task = ix
        .attempt_by_id
        .get(key)
        .map(|&(ti, _)| ti)
        .or_else(|| ix.task_by_id.get(key).copied());
    if let Some(ti) = task {
        let head = ix.key_of(ix.head(ti));
        if head != key {
            out.push(head);
        }
        project_cur = ix.task_project(ti);
    }
    let mut seen_projects = std::collections::HashSet::new();
    while let Some(pi) = project_cur {
        if !seen_projects.insert(pi) {
            break;
        }
        if key != ix.project_key(pi) {
            out.push(ix.project_key(pi));
        }
        project_cur = ix.project_parent(pi);
    }
    out
}

/// Does this row key still name a task or attempt in the document?
/// Zoom stacks and fold sets are pruned with this across reloads.
pub fn key_exists(doc: &Doc, key: &str) -> bool {
    let ix = Ix::new(doc);
    ix.attempt_by_id.contains_key(key)
        || ix.task_by_id.contains_key(key)
        || key
            .strip_prefix("project:")
            .is_some_and(|id| ix.project_by_id.contains_key(id))
}

/// Effective state for one unambiguous interactive identity. Focus cards use
/// this rather than re-deriving lifecycle semantics independently.
pub fn selection_state(doc: &Doc, key: &str) -> Option<String> {
    let ix = Ix::new(doc);
    if let Some(&(ti, ai)) = ix.attempt_by_id.get(key) {
        return Some(effective_state(&ix, NodeRef::A(ti, ai)));
    }
    if let Some(&ti) = ix.task_by_id.get(key) {
        return Some(effective_state(&ix, ix.current_node(ti)));
    }
    key.strip_prefix("project:")
        .and_then(|id| ix.project_by_id.get(id).copied())
        .map(|pi| project_row(&ix, pi, "").state)
}

/// The tasks inside project `id`, nested projects included.
pub fn tasks_in<'a>(doc: &'a Doc, id: &str) -> Vec<&'a Task> {
    let ix = Ix::new(doc);
    let Some(&pi) = ix.project_by_id.get(id) else { return Vec::new() };
    (0..ix.tasks.len())
        .filter(|&ti| ix.project_is_within(ix.task_project(ti), pi))
        .map(|ti| &ix.tasks[ti])
        .collect()
}

/// Does a row answer this search? Matched fields: row key, display name,
/// title, agent, and owning task id.
pub fn row_matches(r: &Row, q: &str) -> bool {
    let q = q.to_lowercase();
    [&r.key, &r.name, &r.title, &r.agent, &r.task_id]
        .into_iter()
        .any(|s| s.to_lowercase().contains(&q))
}

fn project_row(ix: &Ix, pi: usize, rail: &str) -> Row {
    let project = &ix.projects[pi];
    let id = project.id.as_deref().unwrap_or("?");
    let mut row = Row::blank(&ix.project_key(pi), "", "queued");
    row.project = true;
    row.selectable = ix.project_selectable[pi];
    row.rail = rail.to_string();
    row.glyph = '▾';
    row.glyph_color = style::MUTED;
    row.name = id.to_string();
    row.title = project.title.clone().unwrap_or_default();
    row.agent = project.owner.clone().unwrap_or_default();

    // Match the fold aggregate's vocabulary. A project summary is where a
    // collapsed organizational scope reports its health, so it must not
    // turn failures, lost attempts, or unverified settlements into the
    // reassuring word "settled".
    let counts = project_counts(ix, pi);
    if phase_kind(&counts) == PhaseKind::NotStarted {
        row.status.push(Seg("not started".into(), Style::dim(style::MUTED)));
    }
    for ((state, label), &count) in SIGNALS.iter().zip(&counts) {
        if count == 0 {
            continue;
        }
        if !row.status.is_empty() {
            row.status.push(Seg(" · ".into(), Style::dim(style::MUTED)));
        }
        let color = style::state_color(state);
        let style = if signal_is_hot(state) { Style::bold(color) } else { Style::dim(color) };
        row.status.push(Seg(format!("{count} {label}"), style));
    }
    let strongest = strongest_signal(&counts);
    row.state = strongest.into();
    row.hot = signal_is_hot(strongest);
    // `canceled` can be the strongest signal beside done work, so the strike
    // asks for every task
    row.set_struck(all_canceled(&counts));
    row.holds_working = counts[5] > 0;
    row
}

/// Every task in the tally was canceled; an empty scope was not.
fn all_canceled(counts: &[usize; SIGNAL_KINDS]) -> bool {
    counts[10] > 0 && counts[10] == counts.iter().sum::<usize>()
}

/// The task-signal tally over every task inside project `pi` (nested
/// projects included). One tally feeds the project row and the summary band.
fn project_counts(ix: &Ix, pi: usize) -> [usize; SIGNAL_KINDS] {
    let mut counts = [0usize; SIGNAL_KINDS];
    for ti in 0..ix.tasks.len() {
        if !ix.project_is_within(ix.task_project(ti), pi) {
            continue;
        }
        tally_signal(ix.task_signal(ti), &mut counts);
    }
    counts
}

/// The strongest signal in a tally: attention first, then activity, then
/// readiness, then settled history. An all-zero tally reads as `done`, so
/// callers that care about empty scopes check the total first.
fn strongest_signal(counts: &[usize; SIGNAL_KINDS]) -> &'static str {
    // attention, then activity, then readiness, then settled history
    [0, 1, 2, 3, 4, 9, 5, 8, 6, 7, 10]
        .into_iter()
        .find(|&i| counts[i] > 0)
        .map_or("done", |i| SIGNALS[i].0)
}

fn signal_is_hot(signal: &str) -> bool {
    matches!(
        signal,
        "blocked" | "lost" | "review" | "needs_answer" | "settled_unverified" | "failed"
    )
}

// ── phases ──────────────────────────────────────────────────────────

/// Where a project stands, from the same signal tally as its row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhaseKind {
    /// Something is moving, needs attention or can start.
    Current,
    /// Every task is done, or a mix of done and canceled.
    Finished,
    /// Every task was canceled.
    Canceled,
    /// Nothing happened yet and every open task waits.
    NotStarted,
    /// No task lives in it.
    Empty,
}

fn phase_kind(counts: &[usize; SIGNAL_KINDS]) -> PhaseKind {
    let total: usize = counts.iter().sum();
    if total == 0 {
        PhaseKind::Empty
    } else if all_canceled(counts) {
        PhaseKind::Canceled
    } else if closed(counts) == total {
        PhaseKind::Finished
    } else if counts[6] + counts[10] == total {
        PhaseKind::NotStarted
    } else {
        PhaseKind::Current
    }
}

fn default_folded_in(ix: &Ix) -> std::collections::HashSet<String> {
    (0..ix.projects.len())
        .filter(|&pi| ix.project_parent(pi).is_none())
        .filter(|&pi| {
            matches!(
                phase_kind(&project_counts(ix, pi)),
                PhaseKind::Finished | PhaseKind::Canceled | PhaseKind::NotStarted
            )
        })
        .map(|pi| ix.project_key(pi))
        .collect()
}

/// The row keys of the phases: the top-level projects.
pub fn phase_keys(doc: &Doc) -> Vec<String> {
    let ix = Ix::new(doc);
    (0..ix.projects.len()).filter(|&pi| ix.project_parent(pi).is_none()).map(|pi| ix.project_key(pi)).collect()
}

/// The phases (top-level projects) the view starts folded: finished,
/// canceled and not yet started ones.
pub fn default_folded(doc: &Doc) -> std::collections::HashSet<String> {
    default_folded_in(&Ix::new(doc))
}

/// Text on one line: whitespace runs, line breaks included, collapse to one
/// space. Empty reads as absent.
fn one_line(text: &str) -> Option<String> {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!joined.is_empty()).then_some(joined)
}

/// Minutes as `25m`, `3h 5m` or `2d 4h`.
fn span(min: i64) -> String {
    match min {
        ..=59 => format!("{min}m"),
        60..=2879 => format!("{}h {}m", min / 60, min % 60),
        _ => format!("{}d {}h", min / 1440, min % 1440 / 60),
    }
}

/// `flow_chip` is the precomputed `stats::header_chip` for this doc —
/// computed once per (re)load by the caller, not per frame: the full
/// flow DFS has no business running 3×/s for a number that only changes
/// when the document does.
pub fn build(
    doc: &Doc,
    selected: Option<&str>,
    hints: Option<&Hints>,
    flow_chip: Option<&str>,
    opts: &ViewOpts,
) -> Scene {
    let ix = Ix::new(doc);
    let tasks = ix.tasks;

    // header
    let (run_title, mut run_meta) = match &doc.run {
        Some(r) => {
            let mut meta: Vec<String> = Vec::new();
            if let Some(s) = r.started_at.as_deref() {
                meta.push(format!("started {}", clock(s)));
            }
            (r.title.clone().unwrap_or_else(|| "(untitled run)".into()), meta)
        }
        None => ("(no run block)".into(), Vec::new()),
    };
    let now_min = doc.generated_at.as_deref().and_then(parse_min);
    let started_min = doc
        .run
        .as_ref()
        .and_then(|r| r.started_at.as_deref())
        .and_then(parse_min);
    let mut all_tasks = [0usize; SIGNAL_KINDS];
    for ti in 0..tasks.len() {
        tally_signal(ix.task_signal(ti), &mut all_tasks);
    }
    if let (Some(n), Some(s)) = (now_min, started_min) {
        if n >= s {
            let over = !tasks.is_empty() && closed(&all_tasks) == tasks.len();
            run_meta.push(format!("{} {}", if over { "ran" } else { "running" }, span(n - s)));
        }
    }
    // counts that are not zero, in the rows' words; then the flow figures
    let run_counts: Vec<String> = [(5, "working"), (0, "blocked")]
        .into_iter()
        .filter(|&(i, _)| all_tasks[i] > 0)
        .map(|(i, word)| format!("{} {word}", all_tasks[i]))
        .chain(flow_chip.into_iter().flat_map(|f| f.split(" · ").map(str::to_string)))
        .collect();

    // selection → owning task id (for lighting + future unroll)
    let selected_task: Option<String> = selected.and_then(|k| {
        if let Some(&(ti, _)) = ix.attempt_by_id.get(k) {
            tasks[ti].id.clone()
        } else if ix.task_by_id.contains_key(k) {
            Some(k.to_string())
        } else {
            // future node ids select their owning task
            for t in tasks {
                if let Some(p) = &t.policy {
                    for f in &p.futures {
                        if f.node.as_ref().and_then(|n| n.id.as_deref()) == Some(k) {
                            return t.id.clone();
                        }
                    }
                }
            }
            None
        }
    });

    // nodes + children
    let Forest { all, children, index, roots } = forest(&ix);

    // zoom: re-root the walk at one row; an unknown key draws the full run
    let zoom_project = opts
        .zoom
        .and_then(|z| z.strip_prefix("project:"))
        .and_then(|id| ix.project_by_id.get(id).copied());
    let zoom_node = if zoom_project.is_some() {
        None
    } else {
        opts.zoom.and_then(|z| all.iter().copied().find(|&n| ix.key_of(n) == z))
    };
    let walk_roots: Vec<NodeRef> = match zoom_node {
        Some(n) => vec![n],
        None => roots.clone(),
    };

    // what the viewer folded, plus the phases that start folded
    let mut folded = opts.folded.cloned().unwrap_or_default();
    if let Some(opened) = opts.opened {
        // a zoom is an explicit look: the way to it stays open
        let way: Vec<String> = opts
            .zoom
            .map(|z| ancestors(doc, z).into_iter().chain([z.to_string()]).collect())
            .unwrap_or_default();
        folded.extend(
            default_folded_in(&ix).into_iter().filter(|k| !opened.contains(k) && !way.contains(k)),
        );
    }
    let folded = &folded;
    // every node the walk accounted for — emitted as a row OR hidden
    // inside a fold. This is also the cycle guard for malformed graphs,
    // and keeps the unreachable-node fallback below from resurrecting
    // folded work as flat rows.
    let mut covered: std::collections::HashSet<NodeRef> = std::collections::HashSet::new();

    let mut rows: Vec<Row> = Vec::new();
    struct Walker<'a, 'b> {
        ix: &'b Ix<'a>,
        all: &'b [NodeRef],
        children: &'b [Vec<NodeRef>],
        index: &'b std::collections::HashMap<NodeRef, usize>,
        rows: &'b mut Vec<Row>,
        selected_task: Option<&'b str>,
        now_min: Option<i64>,
        hints: Option<&'b Hints>,
        folded: &'b std::collections::HashSet<String>,
        covered: &'b mut std::collections::HashSet<NodeRef>,
        detail: Detail,
        quiet: bool,
    }
    impl<'a, 'b> Walker<'a, 'b> {
        fn pos(&self, n: NodeRef) -> usize {
            self.index[&n]
        }
        fn walk(&mut self, n: NodeRef, prefix: &str, is_root: bool, is_last: bool, parent: Option<&str>) {
            let key = self.ix.key_of(n);
            if !self.covered.insert(n) {
                return;
            }
            let rail = if is_root {
                " ".to_string()
            } else {
                format!("{prefix}{} ", if is_last { '╰' } else { '├' })
            };
            let reentry = self
                .ix
                .attempt(n)
                .and_then(|a| a.cause.as_ref())
                .and_then(|c| c.cause_type.as_deref())
                .map(|t| t == "sent_back" || t == "gate_failed")
                .unwrap_or(false);
            let ti = self.ix.task_index(n);
            let is_head = self.ix.head(ti) == n;
            let row = if is_head {
                head_row(self.ix, ti, &rail, reentry, self.now_min, self.hints)
            } else {
                retry_row(self.ix, n, &rail, reentry, self.now_min, self.hints)
            };
            self.rows.push(row);
            self.rows.last_mut().expect("row just pushed").parent = parent.map(str::to_string);

            let child_prefix = if is_root {
                prefix.to_string()
            } else {
                format!("{prefix}{}", if is_last { "  " } else { "│ " })
            };

            let task = self.ix.task_of(n);
            let tid = task.id.as_deref().unwrap_or("");
            let mut kids = self.children[self.pos(n)].clone();
            // the least detail is one entry per task: no tries, no next steps
            if self.detail == Detail::Less {
                self.covered.extend(kids.drain(..));
            }
            self.rows.last_mut().expect("row just pushed").has_kids = !kids.is_empty();
            // folding a task hides its tries; the row stays the task's own
            if !kids.is_empty() && self.folded.contains(&key) {
                self.covered.extend(kids.iter().copied());
                let row = self.rows.last_mut().expect("row just pushed");
                let tries = if kids.len() == 1 { "try" } else { "tries" };
                let chip = Seg(format!("▸ {} {tries} folded", kids.len()), Style::dim(style::MUTED));
                row.fold = Some(FoldChip { hot: None, segs: vec![chip] });
                return;
            }
            // Declared next steps of a working or blocked task, and no others.
            let live = self
                .ix
                .attempt(self.ix.current_node(ti))
                .is_some_and(|a| a.state.as_deref() == Some("working"));
            let blocked = task.state.as_deref() == Some("blocked");
            let dotted = if is_head && (live || blocked) && self.detail != Detail::Less {
                future_rows(task, &child_prefix, self.selected_task == Some(tid))
            } else {
                Vec::new()
            };
            for (j, &k) in kids.iter().enumerate() {
                let last = j == kids.len() - 1 && dotted.is_empty();
                self.walk(k, &child_prefix, false, last, Some(&key));
            }
            self.rows.extend(dotted);
        }
    }

    #[derive(Clone, Copy)]
    struct ProjectPos<'p> {
        row_prefix: &'p str,
        is_root: bool,
        is_last: bool,
    }

    fn walk_project<'a, 'b>(
        w: &mut Walker<'a, 'b>,
        pi: usize,
        pos: ProjectPos<'_>,
        parent: Option<&str>,
        scoped: &std::collections::HashMap<Option<usize>, Vec<NodeRef>>,
        project_children: &[Vec<usize>],
        project_seen: &mut std::collections::HashSet<usize>,
    ) {
        if !project_seen.insert(pi) {
            return;
        }
        let tasks = scoped.get(&Some(pi)).cloned().unwrap_or_default();
        let children = project_children.get(pi).map(Vec::as_slice).unwrap_or(&[]);
        let key = w.ix.project_key(pi);
        // A nested group is a branch of its parent's rail; a top-level one
        // stands on its own.
        let rail = if pos.is_root {
            pos.row_prefix.to_string()
        } else {
            format!("{}{}", pos.row_prefix, if pos.is_last { "╰ " } else { "├ " })
        };
        let mut row = project_row(w.ix, pi, &rail);
        row.parent = parent.map(str::to_string);
        row.has_kids = !tasks.is_empty() || !children.is_empty();
        let kind = phase_kind(&project_counts(w.ix, pi));
        let open = !(row.has_kids && w.folded.contains(&key));
        // a canceled phase is one line; a waiting one explains itself folded
        let explained = if open {
            kind != PhaseKind::Canceled || w.detail == Detail::More
        } else {
            kind == PhaseKind::NotStarted
        };
        if explained && w.detail != Detail::Less && !w.quiet {
            row.explain = w.ix.projects[pi].description_text().and_then(one_line);
        }
        w.rows.push(row);

        if !open {
            for &n in w.all {
                if w.ix.project_is_within(w.ix.task_project(w.ix.task_index(n)), pi) {
                    w.covered.insert(n);
                }
            }
            let mut stack = children.to_vec();
            while let Some(child) = stack.pop() {
                if project_seen.insert(child) {
                    stack.extend(
                        project_children
                            .get(child)
                            .map(Vec::as_slice)
                            .unwrap_or(&[]),
                    );
                }
            }
            let row = w.rows.last_mut().expect("project row just pushed");
            let chip = fold_chip(&project_counts(w.ix, pi));
            row.glyph = '▸';
            row.glyph_color = chip.hot.unwrap_or(style::MUTED);
            row.hot = chip.hot.is_some();
            row.fold = Some(chip);
            return;
        }

        let (tasks, joins) = w.ix.around_groups(tasks, children);

        // The group's content hangs from the arrow's own column. If a later
        // sibling follows a nested group, its parent's rail stays open
        // through every row of the group.
        let prefix = if pos.is_root {
            pos.row_prefix.to_string()
        } else {
            format!("{}{}", pos.row_prefix, if pos.is_last { "  " } else { "│ " })
        };
        let content_n = tasks.len() + children.len() + joins.len();
        let mut content_i = 0usize;
        for n in tasks {
            content_i += 1;
            w.walk(n, &prefix, false, content_i == content_n, Some(&key));
        }
        for &child in children {
            content_i += 1;
            walk_project(
                w,
                child,
                ProjectPos {
                    row_prefix: &prefix,
                    is_root: false,
                    is_last: content_i == content_n,
                },
                Some(&key),
                scoped,
                project_children,
                project_seen,
            );
        }
        for n in joins {
            content_i += 1;
            w.walk(n, &prefix, false, content_i == content_n, Some(&key));
        }
    }

    let mut scoped: std::collections::HashMap<Option<usize>, Vec<NodeRef>> =
        std::collections::HashMap::new();
    for &root in &roots {
        scoped.entry(ix.task_project(ix.task_index(root))).or_default().push(root);
    }
    let mut project_children = vec![Vec::new(); ix.projects.len()];
    let mut top_projects = Vec::new();
    for pi in 0..ix.projects.len() {
        match ix.project_parent(pi) {
            Some(parent) if parent < project_children.len() => project_children[parent].push(pi),
            _ => top_projects.push(pi),
        }
    }
    let mut project_seen = std::collections::HashSet::new();
    {
        let mut w = Walker {
            ix: &ix,
            all: &all,
            children: &children,
            index: &index,
            rows: &mut rows,
            selected_task: selected_task.as_deref(),
            now_min,
            hints,
            folded,
            covered: &mut covered,
            detail: opts.detail,
            quiet: opts.quiet,
        };
        if zoom_node.is_some() {
            for (i, &r) in walk_roots.iter().enumerate() {
                w.walk(r, " ", true, i == walk_roots.len() - 1, None);
            }
        } else if let Some(pi) = zoom_project {
            let parent = ix.project_parent(pi).map(|parent| ix.project_key(parent));
            walk_project(
                &mut w,
                pi,
                ProjectPos { row_prefix: "", is_root: true, is_last: true },
                parent.as_deref(),
                &scoped,
                &project_children,
                &mut project_seen,
            );
        } else if ix.projects.is_empty() {
            for (i, &r) in walk_roots.iter().enumerate() {
                w.walk(r, " ", true, i + 1 == walk_roots.len(), None);
            }
        } else {
            let root_nodes = scoped.get(&None).cloned().unwrap_or_default();
            let (ordinary, joins) = ix.around_groups(root_nodes, &top_projects);
            for (i, &r) in ordinary.iter().enumerate() {
                w.walk(r, " ", true, i + 1 == ordinary.len(), None);
            }
            for pi in top_projects {
                walk_project(
                    &mut w,
                    pi,
                    ProjectPos { row_prefix: "", is_root: true, is_last: true },
                    None,
                    &scoped,
                    &project_children,
                    &mut project_seen,
                );
            }
            // A malformed project cycle has no top-level member. Keep every
            // project visible exactly once while the validator names the cycle.
            for pi in 0..ix.projects.len() {
                if !project_seen.contains(&pi) {
                    walk_project(
                        &mut w,
                        pi,
                        ProjectPos { row_prefix: "", is_root: true, is_last: true },
                        None,
                        &scoped,
                        &project_children,
                        &mut project_seen,
                    );
                }
            }
            for (i, &r) in joins.iter().enumerate() {
                w.walk(r, " ", true, i + 1 == joins.len(), None);
            }
        }
    }
    // Malformed graphs (parent cycles) leave nodes unreachable from any
    // root. They still exist: emit them flat so the contract-error banner
    // has visible rows to explain, instead of silently dropping work.
    // (Skipped under zoom: out-of-subtree nodes are excluded on purpose.)
    if zoom_node.is_none() && zoom_project.is_none() {
        for &n in &all {
            if !covered.contains(&n) {
                rows.push(node_row(&ix, n, " ", false, now_min, hints));
            }
        }
    }

    // under a task: what a working one comes after; at the most detail, what
    // every task comes after, and its note
    for row in rows.iter_mut().filter(|r| !r.project && !r.dotted && !r.retry) {
        let Some(&ti) = ix.task_by_id.get(row.task_id.as_str()) else { continue };
        let task = &tasks[ti];
        let finished =
            |id: &str| ix.task_by_id.get(id).is_some_and(|&d| tasks[d].state.as_deref() == Some("done"));
        let after: Vec<&str> = match opts.detail {
            Detail::Normal if row.state == "working" => {
                task.links().into_iter().filter(|&id| finished(id)).collect()
            }
            Detail::More => task.links(),
            _ => Vec::new(),
        };
        let mut under = Vec::new();
        if !after.is_empty() {
            under.push(format!("after {}", after.join(", ")));
        }
        if opts.detail == Detail::More {
            // producers sometimes lead a note with an arrow
            under.extend(task.note.as_deref().and_then(|n| one_line(n.trim_start_matches("⇠ "))));
        }
        let style = Style::dim(style::MUTED).struck(row.struck);
        row.under = under.into_iter().map(|line| Seg(line, style)).collect();
    }

    // lighting: accent ink on what the selection takes from and feeds
    if let Some(sel) = selected_task.as_deref() {
        let mut linked: std::collections::HashSet<&str> =
            ix.task_by_id.get(sel).map(|&ti| tasks[ti].links().into_iter().collect()).unwrap_or_default();
        linked.extend(
            tasks.iter().filter(|t| t.links().contains(&sel)).filter_map(|t| t.id.as_deref()),
        );
        for row in rows.iter_mut() {
            row.lit = !row.dotted && !row.retry && linked.contains(row.task_id.as_str());
        }
    }

    // attention queue: blocked → lost/unverified → review/question → working.
    // Readiness and assignment stay on rows; only a human question joins the
    // attention queue, otherwise a large unstarted plan would become noise.
    let rank = |s: &str| match s {
        "blocked" => 0,
        "lost" => 1,
        "settled_unverified" => 2,
        "review" => 3,
        "needs_answer" => 4,
        "working" => 5,
        _ => 9,
    };
    let mut queue: Vec<QueueItem> = tasks
        .iter()
        .enumerate()
        .filter_map(|(ti, t)| {
            if !ix.task_selectable[ti] {
                return None;
            }
            let last = ix.order[ti].last().map(|&ai| &t.attempts[ai]);
            let state = ix.task_signal(ti).to_string();
            if rank(&state) >= 9 {
                return None;
            }
            Some((t, last, state))
        })
        .map(|(t, last, state)| {
            let started = last
                .and_then(|a| a.started_at.as_deref())
                .and_then(parse_min);
            let minutes = match (now_min, started) {
                (Some(n), Some(s)) if n >= s => n - s,
                _ => 0,
            };
            let role = |name: Option<&str>| ix.role(name.unwrap_or("?"), None);
            let who = match state.as_str() {
                "blocked" => format!("→ {}", role(t.unblock.as_deref())),
                "review" | "needs_answer" => format!("→ {}", role(t.owner.as_deref())),
                _ => role(t.owner.as_deref().or(Some(""))),
            };
            QueueItem {
                task_id: t.id.clone().unwrap_or_default(),
                kind: t.kind.clone().unwrap_or_default(),
                state,
                label: t.title.clone().unwrap_or_default(),
                minutes,
                who,
            }
        })
        .collect();
    queue.sort_by_key(|q| (rank(&q.state), -q.minutes));

    // zoom narrows the queue to the subtree — but attention outside the
    // zoom is counted, never dropped silently
    let zoom = zoom_node.map(|zn| {
        let mut keep = std::collections::HashSet::new();
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![zn];
        while let Some(n) = stack.pop() {
            if !seen.insert(n) {
                continue;
            }
            if let Some(id) = ix.task_of(n).id.clone() {
                keep.insert(id);
            }
            stack.extend(children[index[&n]].iter().copied());
        }
        let outside = queue
            .iter()
            .filter(|q| !keep.contains(&q.task_id))
            .filter(|q| {
                matches!(
                    q.state.as_str(),
                    "blocked" | "lost" | "review" | "needs_answer" | "settled_unverified"
                )
            })
            .count();
        queue.retain(|q| keep.contains(&q.task_id));
        ZoomNote { root: ix.key_of(zn), outside }
    }).or_else(|| {
        zoom_project.map(|pi| {
            let keep: std::collections::HashSet<String> = tasks
                .iter()
                .enumerate()
                .filter(|(ti, _)| ix.project_is_within(ix.task_project(*ti), pi))
                .filter_map(|(_, task)| task.id.clone())
                .collect();
            let outside = queue
                .iter()
                .filter(|item| !keep.contains(&item.task_id))
                .filter(|item| {
                    matches!(
                        item.state.as_str(),
                        "blocked"
                            | "lost"
                            | "review"
                            | "needs_answer"
                            | "settled_unverified"
                    )
                })
                .count();
            queue.retain(|item| keep.contains(&item.task_id));
            ZoomNote { root: ix.project_key(pi), outside }
        })
    });

    let purpose: Vec<String> = doc
        .run
        .as_ref()
        .and_then(|r| r.purpose_text())
        .and_then(one_line)
        .into_iter()
        .collect();

    Scene {
        rows,
        queue,
        run_title,
        run_meta,
        run_counts,
        selected_task,
        zoom,
        purpose,
        band_rows: None,
        detail: opts.detail,
        team: None,
        recovery: None,
        recovery_expanded: false,
        recovery_disk_error: None,
        team_rows: None,
        column_rows: None,
        anim: None,
    }
}

// ── row constructors ────────────────────────────────────────────────

/// The row for a task. With retries it carries the task's current facts
/// under the task's own id.
fn head_row(
    ix: &Ix,
    ti: usize,
    rail: &str,
    reentry: bool,
    now_min: Option<i64>,
    hints: Option<&Hints>,
) -> Row {
    let head = ix.head(ti);
    let latest = ix.latest_attempt(ti).filter(|_| head == NodeRef::T(ti) && !needs_current_stub(&ix.tasks[ti]));
    let Some(latest) = latest else {
        return node_row(ix, head, rail, reentry, now_min, hints);
    };
    let task = &ix.tasks[ti];
    let mut row = node_row(ix, latest, rail, false, now_min, hints);
    row.key = ix.key_of(head);
    row.name = task.id.clone().unwrap_or_default();
    row.title = task.title.clone().unwrap_or_default();
    row.title_dim = false;
    row.selectable = ix.node_selectable(head);
    row.alias = ix.order[ti].first().map(|&ai| ix.key_of(NodeRef::A(ti, ai)));
    row.set_struck(row.state == "canceled");
    row
}

/// A later try under its task: `try 2` and why it exists.
fn retry_row(
    ix: &Ix,
    n: NodeRef,
    rail: &str,
    reentry: bool,
    now_min: Option<i64>,
    hints: Option<&Hints>,
) -> Row {
    let mut row = node_row(ix, n, rail, reentry, now_min, hints);
    row.retry = true;
    let ti = ix.task_index(n);
    let finished = ix.attempt(n).and_then(|a| a.state.as_deref()) == Some("done");
    if finished && matches!(row.state.as_str(), "merged" | "live" | "needs_answer") {
        row.state = "done".into();
    }
    row.status = status_words(ix, ti, n, &row.state, false);
    // the PR belongs to the task, which its own row shows
    row.pr.clear();
    if let Some(a) = ix.attempt(n) {
        row.name = format!("try {}", a.n.unwrap_or(1));
        row.title = a
            .cause
            .as_ref()
            .and_then(|c| c.reason.clone())
            .or_else(|| a.outcome.as_ref().and_then(|o| o.reason.clone()))
            .unwrap_or_default();
    }
    row
}

fn node_row(
    ix: &Ix,
    n: NodeRef,
    rail: &str,
    reentry: bool,
    now_min: Option<i64>,
    hints: Option<&Hints>,
) -> Row {
    let task = ix.task_of(n);
    let ti = ix.task_index(n);
    let tid = task.id.as_deref().unwrap_or("?");
    let kind = task.kind.as_deref().unwrap_or("");
    let mut row = Row::blank(&ix.key_of(n), tid, "");
    row.rail = rail.to_string();
    row.reentry = reentry;
    row.selectable = ix.node_selectable(n);
    row.name = ix.display_name(n);
    row.title = task.title.clone().unwrap_or_default();
    row.kind = kind.to_string();

    let attempt = ix.attempt(n);
    let signal = effective_state(ix, n);
    // work that is finished keeps its filled mark while it waits on you
    let mark = if signal == "needs_answer" && task.state.as_deref() == Some("done") {
        "done"
    } else {
        signal.as_str()
    };
    row.glyph = style::state_glyph(mark);
    row.glyph_color = style::state_color(mark);
    row.hot = matches!(signal.as_str(), "working" | "blocked" | "lost" | "review" | "needs_answer");
    row.status = status_words(ix, ti, n, &signal, ix.current_node(ti) == n);
    if ix.current_node(ti) == n && task.delivery().merged.is_none() {
        row.pr = task.pr_label().unwrap_or_default();
    }
    row.title_dim = matches!(signal.as_str(), "failed" | "rejected" | "canceled");
    row.agent = match attempt {
        Some(a) => a.actor.clone().unwrap_or_default(),
        None => task.owner.clone().unwrap_or_default(),
    };
    if signal == "blocked" {
        let unblock = ix.role(task.unblock.as_deref().unwrap_or("?"), None);
        row.status_note = vec![Seg(format!("→ {unblock}"), Style::bold(style::BLOCKED))];
    }

    if let Some(a) = attempt {
        let st = a.state.as_deref().unwrap_or("queued");
        row.model = a.model.clone().unwrap_or_default();
        if matches!(signal.as_str(), "failed" | "rejected") {
            row.glyph_color = row.status.first().and_then(|s| s.1.fg).unwrap_or(row.glyph_color);
            // name the wound inline, dimmed, like the reference
            if let Some(reason) = a.outcome.as_ref().and_then(|o| o.reason.as_deref()) {
                row.title = format!("{} · {}", row.title, reason);
            }
        }
        if signal == "working" {
            if let (Some(now), Some(last)) = (
                now_min,
                a.liveness.as_ref().and_then(|l| l.last_output_at.as_deref()).and_then(parse_min),
            ) {
                if now - last >= 5 {
                    let silent = format!("{}m silent", now - last);
                    row.status_note.push(Seg(silent, Style::bold(style::BLOCKED)));
                } // progress lives in the focus card
            }
        }
        // herdr overlay: a live attempt whose locator pane no longer exists.
        // Claimed only while the link is connected — no herdr, no claim.
        if matches!(st, "working" | "queued" | "lost") {
            if let (Some(h), Some(p)) = (hints, a.locator.as_ref().and_then(|l| l.pane.as_deref())) {
                if h.pane(p) == Some(None) {
                    row.status_note.push(Seg("⚠ pane gone".into(), Style::bold(style::BLOCKED)));
                    row.hot = true;
                }
            }
        }
    }
    row.state = signal;
    row.set_struck(row.state == "canceled");
    row
}

/// Dotted future rows for a live attempt, from declared policy only.
/// At rest: first-level futures (no `after`). Selected: the whole chain,
/// `after`-nesting drawn one rail step deeper each link.
fn future_rows(task: &Task, prefix: &str, unroll: bool) -> Vec<Row> {
    let Some(policy) = &task.policy else { return Vec::new() };
    let tid = task.id.as_deref().unwrap_or("");
    // a future naming an existing task is a link, not something under this
    // one: the details list it
    let firsts: Vec<usize> = (0..policy.futures.len())
        .filter(|&i| policy.futures[i].after.is_none() && policy.futures[i].reference.is_none())
        .collect();
    let mut out = Vec::new();

    // depth of each future via `after` chain
    let depth_of = |i: usize| -> usize {
        let mut d = 0;
        let mut cur = policy.futures[i].after.as_deref();
        while let Some(aid) = cur {
            d += 1;
            cur = policy
                .futures
                .iter()
                .find(|f| f.node.as_ref().and_then(|n| n.id.as_deref()) == Some(aid))
                .and_then(|f| f.after.as_deref());
            if d > 8 {
                break;
            }
        }
        d
    };

    let shown: Vec<usize> = if unroll {
        (0..policy.futures.len()).filter(|&i| policy.futures[i].reference.is_none()).collect()
    } else {
        firsts.clone()
    };

    for (pos, &i) in shown.iter().enumerate() {
        let f = &policy.futures[i];
        let depth = depth_of(i);
        let last_at_depth = !shown[pos + 1..].iter().any(|&j| depth_of(j) == depth);
        let lead = if last_at_depth { '╰' } else { '├' };
        let rail = format!("{prefix}{}{}┄", "  ".repeat(depth), lead);
        let cond = {
            match f.on.as_deref() {
                Some("pass") => Seg("if ✓".into(), Style::fg(style::DONE)),
                _ => Seg(format!("if {}", streak_marks(f.streak)), Style::fg(style::REJECTED)),
            }
        };
        if let Some(node) = &f.node {
            let nid = node.id.clone().unwrap_or_default();
            let loopy = f.loop_back.unwrap_or(false);
            let mut row = Row::blank(&nid, tid, "future");
            row.rail = rail;
            row.dotted = true;
            row.glyph = if loopy { '⟲' } else { '○' };
            row.glyph_color = if loopy { style::REJECTED } else { style::GHOST };
            row.name = nid;
            row.title = node.title.clone().unwrap_or_default();
            row.title_dim = true;
            row.model = node.model.clone().unwrap_or_default();
            let predicted = node.attribution.as_deref() == Some("predicted");
            let actor = node.actor.clone().unwrap_or_default();
            row.agent = if predicted { format!("≈ {actor}") } else { actor };
            // no detail view names a future's actor, so its note does
            if !row.agent.is_empty() {
                row.chips.push(Seg(row.agent.clone(), Style::dim(style::GHOST)));
            }
            row.status = vec![cond];
            if let Some(src) = f.source.as_deref() {
                let _ = src; // provenance shown in the focus card, not the row
            }
            out.push(row);
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Groups, a dependency listed after its dependent, a gate with two
    /// inputs, and a task with a retry.
    fn layout_doc() -> Doc {
        serde_json::from_value(serde_json::json!({
            "dagr": 3,
            "run": {"id": "layout"},
            "projects": [{"id": "one", "title": "One"}, {"id": "two", "title": "Two"}],
            "tasks": [
                {"id": "G", "title": "Join", "kind": "gate", "project": "one", "state": "queued",
                 "deps": ["B"], "inputs": ["B", "C"]},
                {"id": "B", "title": "Second", "project": "one", "state": "queued", "deps": ["A"]},
                {"id": "A", "title": "First", "project": "one", "state": "done", "deps": [], "attempts": [
                    {"id": "A·a1", "n": 1, "state": "rejected", "actor": "w"},
                    {"id": "A·a2", "n": 2, "state": "done", "actor": "w",
                     "cause": {"type": "sent_back", "ref": "A·a1", "reason": "tests missing"}}]},
                {"id": "C", "title": "Third", "project": "one", "state": "done", "deps": [],
                 "attempts": [{"id": "C·a1", "n": 1, "state": "done", "actor": "w"}]},
                {"id": "D", "title": "Elsewhere", "project": "two", "state": "queued", "deps": ["B"],
                 "policy": {"futures": [{"on": "pass", "ref": "G"}]}}
            ]
        }))
        .unwrap()
    }

    fn drawn_rows(doc: &Doc, selected: Option<&str>, opts: &ViewOpts) -> Vec<(String, String)> {
        build(doc, selected, None, None, opts).rows.iter().map(|r| (r.rail.clone(), r.name.clone())).collect()
    }

    fn pairs(rows: &[(&str, &str)]) -> Vec<(String, String)> {
        rows.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn indent_means_belongs_to_and_tasks_follow_their_dependencies() {
        let doc = layout_doc();
        // every task one level under its group, inputs before dependents, a
        // retry under its task
        let expected = pairs(&[
            ("", "one"), ("├ ", "A"), ("│ ╰ ", "try 2"), ("├ ", "B"), ("├ ", "C"), ("╰ ", "G"),
            ("", "two"), ("╰ ", "D"),
        ]);
        assert_eq!(drawn_rows(&doc, None, &ViewOpts::default()), expected);
        // selecting a gate adds no rows: its links are lit instead
        assert_eq!(drawn_rows(&doc, Some("G"), &ViewOpts::default()), expected);
    }

    #[test]
    fn a_selection_lights_its_inputs_and_its_dependents() {
        let doc = layout_doc();
        let lit = |selected: &str| {
            build(&doc, Some(selected), None, None, &ViewOpts::default())
                .rows
                .iter()
                .filter(|r| r.lit)
                .map(|r| r.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(lit("B"), ["A", "G", "D"]);
        assert_eq!(lit("G"), ["B", "C"]);
    }

    #[test]
    fn the_task_row_keeps_its_own_state_over_its_tries_and_folds_them() {
        let doc = layout_doc();
        let scene = build(&doc, None, None, None, &ViewOpts::default());
        let head = scene.rows.iter().find(|r| r.name == "A").unwrap();
        assert_eq!((head.key.as_str(), head.state.as_str(), head.title.as_str()), ("A", "done", "First"));
        let retry = scene.rows.iter().find(|r| r.name == "try 2").unwrap();
        assert_eq!((retry.key.as_str(), retry.title.as_str()), ("A·a2", "tests missing"));
        assert_eq!(ancestors(&doc, "A·a2"), ["A", "project:one"]);
        assert_eq!(ancestors(&doc, "A·a1"), ["A", "project:one"], "the first try is the task row");

        let folded: std::collections::HashSet<String> = ["A".to_string()].into();
        let scene = build(&doc, None, None, None, &ViewOpts { zoom: None, folded: Some(&folded), ..Default::default() });
        let head = scene.rows.iter().find(|r| r.name == "A").unwrap();
        assert_eq!((head.glyph, head.title.as_str()), (style::state_glyph("done"), "First"));
        assert!(head.fold.as_ref().unwrap().segs.iter().any(|Seg(t, _)| t.contains("1 try folded")));
        assert!(scene.rows.iter().all(|r| r.name != "try 2"));
    }

    /// One task per status word.
    pub(crate) fn words_doc() -> Doc {
        let sent = serde_json::json!({"id": "L-1", "version": 2, "delivery_id": "d2",
            "recipient": {"provider": "claude", "session_id": "s-1"}});
        let receipt = |accepts: bool, version: u64, delivery: &str| {
            serde_json::json!({"kind": "received", "accepts": accepts, "assignment_id": "L-1",
                "version": version, "delivery_id": delivery, "recipient_session": "s-1"})
        };
        let done = |id: &str, delivery: serde_json::Value| {
            serde_json::json!({"id": id, "title": id, "state": "done", "delivery": delivery, "attempts": [
                {"id": format!("{id}·a1"), "n": 1, "state": "done", "outcome": {"result": "done", "evidence": "verified"}}]})
        };
        let sent_task = |id: &str, state: &str, receipts: Vec<serde_json::Value>| {
            serde_json::json!({"id": id, "title": id, "state": state, "attempts": [
                {"id": format!("{id}·a1"), "n": 1, "state": state, "actor": "w-1",
                 "assignment": sent, "receipts": receipts}]})
        };
        let mut tasks = vec![
            serde_json::json!({"id": "OPEN", "title": "open", "state": "queued", "owner": "w-1"}),
            serde_json::json!({"id": "K", "title": "k", "state": "queued"}),
            serde_json::json!({"id": "WAITS", "title": "waits", "kind": "gate", "state": "queued",
                "deps": ["OPEN", "PLAIN"], "inputs": ["K", "OPEN"]}),
            sent_task("SENT", "queued", vec![receipt(false, 2, "d2")]),
            sent_task("OLD", "working", vec![receipt(true, 1, "d1")]),
            sent_task("TAKEN", "working", vec![receipt(false, 2, "d2"), receipt(true, 2, "d2")]),
            serde_json::json!({"id": "BARE", "title": "bare", "state": "working", "attempts": [
                {"id": "BARE·a1", "n": 1, "state": "working", "actor": "stranger"}]}),
            serde_json::json!({"id": "REVIEW", "title": "review", "state": "review", "owner": "r-1", "attempts": [
                {"id": "REVIEW·a1", "n": 1, "state": "working", "actor": "w-1"}]}),
            serde_json::json!({"id": "BLOCK", "title": "block", "state": "blocked", "unblock": "r-1"}),
            serde_json::json!({"id": "FAIL", "title": "fail", "state": "failed", "attempts": [
                {"id": "FAIL·a1", "n": 1, "state": "failed"}]}),
            serde_json::json!({"id": "GONE", "title": "gone", "state": "canceled"}),
            serde_json::json!({"id": "ASK", "title": "ask", "kind": "question", "state": "queued"}),
            done("PLAIN", serde_json::Value::Null),
            done("TOMERGE", serde_json::json!({"needs": "merge"})),
            done("CLAIMED", serde_json::json!({"needs": "install"})),
            done("MERGED", serde_json::json!({"merged": "PR #1"})),
            done("TOINSTALL", serde_json::json!({"merged": "PR #1", "needs": "install"})),
            done("LIVE", serde_json::json!({"merged": "PR #1", "installed": "0.4.4"})),
            done("APPROVE", serde_json::json!({"needs": "approval", "merged": "PR #1"})),
        ];
        tasks.iter_mut().for_each(|t| t["project"] = "P".into());
        serde_json::from_value(serde_json::json!({
            "dagr": 3,
            "run": {"id": "words"},
            "projects": [{"id": "P", "title": "All"}],
            "team": [{"role": "Writer", "agent": "w-1"}, {"role": "Reviewer", "agent": "r-1"}],
            "tasks": tasks
        }))
        .unwrap()
    }

    #[test]
    fn a_try_says_what_became_of_it_and_a_queue_label_keeps_its_words() {
        let mut doc = words_doc();
        let tasks = doc.tasks.as_mut().unwrap();
        let task = tasks.iter_mut().find(|t| t.id.as_deref() == Some("LIVE")).unwrap();
        task.attempts.push(
            serde_json::from_value(serde_json::json!({"id": "LIVE·a2", "n": 2, "state": "done"})).unwrap(),
        );
        let blocked = tasks.iter_mut().find(|t| t.id.as_deref() == Some("BLOCK")).unwrap();
        blocked.title = Some("Shopping list: group items by aisle".into());
        blocked.kind = Some("impl".into());
        let scene = build(&doc, None, None, None, &ViewOpts::default());
        let words = |key: &str| -> String {
            scene.rows.iter().find(|r| r.key == key).unwrap().status.iter().map(|s| s.0.as_str()).collect()
        };
        assert_eq!(words("LIVE"), "live");
        assert_eq!(words("LIVE·a2"), "done");
        let item = scene.queue.iter().find(|q| q.task_id == "BLOCK").unwrap();
        assert_eq!(item.kind, "impl");
        assert_eq!(item.label, "Shopping list: group items by aisle");
    }

    #[test]
    fn every_state_has_one_status_word() {
        let scene = build(&words_doc(), None, None, None, &ViewOpts::default());
        let text = |segs: &[Seg]| segs.iter().map(|s| s.0.as_str()).collect::<String>();
        let row = |id: &str| scene.rows.iter().find(|r| r.name == id).unwrap_or_else(|| panic!("{id}"));
        let done = style::state_glyph("done");
        let open = style::state_glyph("unclaimed");
        let working = style::state_glyph("working");
        for (id, words, glyph) in [
            ("OPEN", "unclaimed", open),
            ("WAITS", "waits OPEN, K", open),
            ("SENT", "waits reply · Writer", open),
            ("OLD", "waits reply · Writer", open),
            ("TAKEN", "working · Writer", working),
            ("BARE", "working · stranger", working),
            ("REVIEW", "waits review · Reviewer", open),
            ("BLOCK", "blocked", '■'),
            ("FAIL", "failed", '✗'),
            ("GONE", "canceled", '×'),
            ("ASK", "waits you", open),
            ("PLAIN", "done", done),
            ("TOMERGE", "done · waits merge", done),
            ("CLAIMED", "done", done),
            ("MERGED", "merged", done),
            ("TOINSTALL", "merged · waits install", done),
            ("LIVE", "live", done),
            ("APPROVE", "waits you", done),
        ] {
            assert_eq!((text(&row(id).status).as_str(), row(id).glyph), (words, glyph), "{id}");
        }
        assert_eq!(text(&row("BLOCK").status_note), "→ Reviewer");
        let role = row("TAKEN").status.last().unwrap();
        assert_eq!(role.1.fg, Some(style::WORKING), "the role is blue");
        let open_row = row("OPEN");
        assert_ne!(open_row.glyph_color, style::DONE, "green means finished");
        assert!(open_row.status.iter().all(|s| s.1.fg != Some(style::DONE)), "green means finished");
        assert!(scene.rows.iter().all(|r| r.glyph != '◎'));
        // the group counts with the same words
        assert_eq!(
            text(&row("P").status),
            "1 blocked · 1 waits review · 2 waits you · 2 working · 1 waiting · 2 unclaimed · \
             2 waits reply · 1 failed · 1 canceled · 3 done · 2 merged · 1 live"
        );
        assert!(scene.queue.iter().any(|q| q.task_id == "APPROVE" && q.state == "needs_answer"));
    }

    #[test]
    fn z_folds_settled_groups_and_settled_tries() {
        let mut raw = layout_doc();
        assert_eq!(settled_roots(&raw), ["A"]);
        for task in raw.tasks.as_mut().unwrap() {
            if task.project.as_deref() == Some("one") {
                task.state = Some("done".into());
            }
        }
        assert_eq!(settled_roots(&raw), ["project:one"]);
    }

    /// A·a1 ── B·a1 ── D (stub, done)
    ///      ╰─ C·a1 (working attempt, task blocked)
    fn mini() -> Doc {
        serde_json::from_str(
            r#"{
              "dagr": 1,
              "run": {"id": "r", "title": "mini"},
              "generated_at": "2026-08-16T12:00:00Z",
              "tasks": [
                {"id": "A", "title": "impl: a", "state": "done", "deps": [],
                 "attempts": [{"id": "A·a1", "n": 1, "state": "done",
                               "started_at": "2026-08-16T10:00:00Z", "ended_at": "2026-08-16T10:10:00Z"}]},
                {"id": "B", "title": "impl: b", "state": "done", "deps": ["A"],
                 "attempts": [{"id": "B·a1", "n": 1, "state": "done",
                               "started_at": "2026-08-16T10:20:00Z", "ended_at": "2026-08-16T10:30:00Z"}]},
                {"id": "C", "title": "impl: c", "state": "blocked", "unblock": "operator", "deps": ["A"],
                 "attempts": [{"id": "C·a1", "n": 1, "state": "working",
                               "started_at": "2026-08-16T10:25:00Z"}]},
                {"id": "D", "title": "impl: d", "state": "done", "deps": ["B"], "attempts": []}
              ]
            }"#,
        )
        .expect("mini doc parses")
    }

    fn queued_tasks(tasks: serde_json::Value) -> Doc {
        serde_json::from_value(serde_json::json!({
            "dagr": 1,
            "run": {"id": "r", "title": "queued"},
            "tasks": tasks
        }))
        .expect("queued doc parses")
    }

    fn keys(scene: &Scene) -> Vec<&str> {
        scene.rows.iter().map(|r| r.key.as_str()).collect()
    }

    #[test]
    fn the_full_walk_emits_every_task_as_its_own_root() {
        let doc = mini();
        let scene = build(&doc, None, None, None, &ViewOpts::default());
        assert_eq!(keys(&scene), ["A·a1", "B·a1", "C·a1", "D"]);
        assert!(scene.rows.iter().all(|r| r.parent.is_none() && !r.has_kids && r.rail == " "));
    }

    #[test]
    fn cyclic_queued_dependencies_do_not_loop_in_full_zoomed_or_folded_walks() {
        let doc = queued_tasks(serde_json::json!([
            {"id": "A", "title": "a", "state": "queued", "deps": ["C"], "attempts": []},
            {"id": "B", "title": "b", "state": "queued", "deps": ["A"], "attempts": []},
            {"id": "C", "title": "c", "state": "queued", "deps": ["B"], "attempts": []}
        ]));

        let full = build(&doc, None, None, None, &ViewOpts::default());
        assert_eq!(keys(&full), ["A", "B", "C"], "a cycle keeps record order");
        assert!(ancestors(&doc, "A").is_empty());

        let fold_set: std::collections::HashSet<String> = ["A".to_string()].into();
        let zoomed = build(&doc, None, None, None, &ViewOpts { zoom: Some("A"), folded: Some(&fold_set), ..Default::default() });
        assert_eq!(keys(&zoomed), ["A"]);
    }

    #[test]
    fn all_stub_fanin_is_listed_after_its_lanes_not_inside_one() {
        let doc = queued_tasks(serde_json::json!([
            {"id": "R", "title": "root", "state": "queued", "deps": [], "attempts": []},
            {"id": "A1", "title": "lane a plan", "state": "queued", "deps": ["R"], "attempts": []},
            {"id": "A2", "title": "lane a review", "state": "queued", "deps": ["A1"], "attempts": []},
            {"id": "B1", "title": "lane b plan", "state": "queued", "deps": ["R"], "attempts": []},
            {"id": "B2", "title": "lane b review", "state": "queued", "deps": ["B1"], "attempts": []},
            {"id": "G", "title": "join lanes", "kind": "gate", "state": "queued",
             "deps": ["A2", "B2"], "attempts": []},
            {"id": "OUT", "title": "integration", "state": "queued", "deps": ["G"], "attempts": []}
        ]));

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        assert_eq!(keys(&scene), ["R", "A1", "A2", "B1", "B2", "G", "OUT"]);
        let gate = scene.rows.iter().find(|r| r.key == "G").expect("gate row");
        assert_eq!(gate.parent, None);
        assert_eq!(gate.status.iter().map(|s| s.0.as_str()).collect::<String>(), "waits A2, B2");
        assert_eq!(scene.rows.iter().find(|r| r.key == "OUT").unwrap().parent, None);
    }

    #[test]
    fn all_stub_fanin_without_a_shared_ancestor_stays_at_root() {
        let doc = queued_tasks(serde_json::json!([
            {"id": "A", "title": "a", "state": "queued", "deps": [], "attempts": []},
            {"id": "B", "title": "b", "state": "queued", "deps": [], "attempts": []},
            {"id": "G", "title": "join", "kind": "gate", "state": "queued",
             "deps": ["A", "B"], "attempts": []}
        ]));

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        assert_eq!(
            scene.rows.iter().find(|r| r.key == "G").unwrap().parent,
            None
        );
    }

    #[test]
    fn deep_retry_history_never_claims_ownership_of_a_gate() {
        let retries = |task: &str| {
            (1..=10)
                .map(|n| {
                    let mut attempt = serde_json::json!({
                        "id": format!("{task}·a{n}"),
                        "n": n,
                        "state": "failed"
                    });
                    if n > 1 {
                        attempt["cause"] = serde_json::json!({
                            "type": "followup",
                            "ref": format!("{task}·a{}", n - 1)
                        });
                    }
                    attempt
                })
                .collect::<Vec<_>>()
        };
        let doc = queued_tasks(serde_json::json!([
            {"id": "R", "title": "root", "state": "done", "deps": [], "attempts": [
                {"id": "R·a1", "n": 1, "state": "done"}
            ]},
            {"id": "AW", "title": "lane a history", "state": "failed", "deps": ["R"],
             "attempts": retries("AW")},
            {"id": "A", "title": "lane a input", "state": "queued", "deps": ["AW"], "attempts": []},
            {"id": "BW", "title": "lane b history", "state": "failed", "deps": ["R"],
             "attempts": retries("BW")},
            {"id": "B", "title": "lane b input", "state": "queued", "deps": ["BW"], "attempts": []},
            {"id": "G", "title": "join", "kind": "gate", "state": "queued",
             "deps": ["A", "B"], "attempts": []}
        ]));

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        assert_eq!(scene.rows.iter().find(|r| r.key == "G").unwrap().parent, None);
    }

    #[test]
    fn attempted_inputs_do_not_change_gate_placement() {
        let doc = queued_tasks(serde_json::json!([
            {"id": "A", "title": "a", "state": "done", "deps": [], "attempts": [
                {"id": "A·a1", "n": 1, "state": "done", "started_at": "2026-08-16T10:00:00Z"}
            ]},
            {"id": "B", "title": "b", "state": "done", "deps": [], "attempts": [
                {"id": "B·a1", "n": 1, "state": "done", "started_at": "2026-08-16T10:10:00Z"}
            ]},
            {"id": "G", "title": "join", "kind": "gate", "state": "queued",
             "deps": ["A", "B"], "attempts": []}
        ]));

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        assert_eq!(keys(&scene), ["A·a1", "B·a1", "G"]);
        assert_eq!(scene.rows.iter().find(|r| r.key == "G").unwrap().parent, None);
    }

    #[test]
    fn recursive_projects_place_local_shared_and_global_gates_at_their_scope() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "r", "title": "projects"},
            "projects": [
                {"id": "P", "title": "Product"},
                {"id": "A", "title": "Stream A", "parent": "P"},
                {"id": "B", "title": "Stream B", "parent": "P"},
                {"id": "C", "title": "Independent"}
            ],
            "tasks": [
                {"id": "A1", "title": "a", "project": "A", "state": "queued", "deps": [], "attempts": []},
                {"id": "A2", "title": "a2", "project": "A", "state": "queued", "deps": ["A1"], "attempts": []},
                {"id": "AG", "title": "local gate", "kind": "gate", "state": "queued", "deps": ["A1", "A2"], "attempts": []},
                {"id": "B1", "title": "b", "project": "B", "state": "queued", "deps": [], "attempts": []},
                {"id": "PG", "title": "product gate", "kind": "gate", "state": "queued", "deps": ["A2", "B1"], "attempts": []},
                {"id": "C1", "title": "c", "project": "C", "state": "queued", "deps": [], "attempts": []},
                {"id": "RG", "title": "run gate", "kind": "gate", "state": "queued", "deps": ["PG", "C1"], "attempts": []}
            ]
        }))
        .unwrap();

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        let pos = |key: &str| scene.rows.iter().position(|r| r.key == key).unwrap();
        assert!(pos("project:A") < pos("AG"), "local gate stays in stream A");
        assert!(pos("project:B") < pos("PG"), "shared gate follows both child streams");
        assert!(pos("PG") < pos("project:C"), "product gate remains inside product project");
        assert!(pos("project:C") < pos("RG"), "cross-project gate is a run-level milestone");
        assert_eq!(scene.rows.iter().find(|r| r.key == "AG").unwrap().rail, "│ ╰ ");
        assert_eq!(scene.rows.iter().find(|r| r.key == "PG").unwrap().rail, "╰ ");
        assert_eq!(scene.rows.iter().find(|r| r.key == "RG").unwrap().rail, " ");
    }

    #[test]
    fn project_milestone_keeps_the_rail_open_through_the_preceding_branch() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "project-rail"},
            "projects": [{"id": "P", "title": "Project"}],
            "tasks": [
                {"id": "A", "title": "first", "kind": "impl", "project": "P",
                 "state": "queued", "deps": [], "attempts": []},
                {"id": "B", "title": "second", "kind": "impl", "project": "P",
                 "state": "queued", "deps": ["A"], "attempts": []},
                {"id": "G", "title": "milestone", "kind": "gate", "project": "P",
                 "state": "queued", "deps": ["B"], "attempts": []}
            ]
        }))
        .unwrap();

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        let rail = |key: &str| {
            scene
                .rows
                .iter()
                .find(|row| row.key == key)
                .unwrap()
                .rail
                .as_str()
        };
        assert_eq!(rail("project:P"), "");
        assert_eq!(rail("A"), "├ ", "a later milestone keeps the project rail open");
        assert_eq!(rail("B"), "├ ", "a task never nests under its dependency");
        assert_eq!(rail("G"), "╰ ", "only the final project item closes the rail");
    }

    #[test]
    fn shared_fanin_scope_resolution_is_memoized_per_task() {
        let mut tasks = vec![
            serde_json::json!({
                "id": "F0", "kind": "impl", "project": "P", "state": "done",
                "deps": [], "attempts": []
            }),
            serde_json::json!({
                "id": "F1", "kind": "impl", "project": "P", "state": "done",
                "deps": [], "attempts": []
            }),
        ];
        for i in 2..32 {
            tasks.push(serde_json::json!({
                "id": format!("F{i}"), "kind": "gate", "state": "queued", "deps": [],
                "inputs": [format!("F{}", i - 1), format!("F{}", i - 2)], "attempts": []
            }));
        }
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 3,
            "run": {"id": "shared-fanin"},
            "projects": [{"id": "P", "title": "Core"}],
            "tasks": tasks
        }))
        .unwrap();

        let ix = Ix::new(&doc);
        assert_eq!(ix.scope_resolution_evaluations, 32, "each task body resolves once");
        assert!(
            ix.scope_resolution_calls <= 32 * 3,
            "one outer lookup plus at most two fan-in edges per task: {} calls",
            ix.scope_resolution_calls
        );
        assert!((0..32).all(|ti| ix.task_project(ti) == Some(0)));
    }

    #[test]
    fn project_summary_does_not_hide_lost_failed_or_unverified_work() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "r"},
            "projects": [{"id": "P", "title": "Product"}],
            "tasks": [
                {"id": "L", "title": "lost", "project": "P", "state": "failed", "deps": [],
                 "attempts": [{"id": "L·a1", "n": 1, "state": "lost"}]},
                {"id": "F", "title": "failed", "project": "P", "state": "failed", "deps": [], "attempts": []},
                {"id": "U", "title": "unverified", "project": "P", "state": "settled_unverified", "deps": [],
                 "attempts": [{"id": "U·a1", "n": 1, "state": "settled_unverified"}]},
                {"id": "C", "title": "canceled", "project": "P", "state": "canceled", "deps": [], "attempts": []},
                {"id": "D", "title": "done", "project": "P", "state": "done", "deps": [], "attempts": []}
            ]
        }))
        .unwrap();

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        let project = scene.rows.iter().find(|r| r.key == "project:P").unwrap();
        let status = project.status.iter().map(|seg| seg.0.as_str()).collect::<String>();
        assert!(status.contains("1 lost"), "{status}");
        assert!(status.contains("1 failed"), "{status}");
        assert!(status.contains("1 unverified"), "{status}");
        assert!(status.contains("1 canceled"), "{status}");
        assert!(status.contains("1 done"), "{status}");
        assert_eq!(project.state, "lost");
        assert!(project.hot);
    }

    #[test]
    fn cross_project_dependency_is_a_status_not_a_false_visual_home() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "r"},
            "projects": [{"id": "A", "title": "A"}, {"id": "B", "title": "B"}],
            "tasks": [
                {"id": "A1", "title": "a", "project": "A", "state": "queued", "deps": [], "attempts": []},
                {"id": "B1", "title": "b", "project": "B", "state": "queued", "deps": ["A1"], "attempts": []}
            ]
        }))
        .unwrap();
        let scene = build(&doc, None, None, None, &ViewOpts::default());
        let b = scene.rows.iter().find(|r| r.key == "B1").unwrap();
        assert_eq!(b.parent.as_deref(), Some("project:B"));
        assert_eq!(b.status.iter().map(|s| s.0.as_str()).collect::<String>(), "waits A1");
    }

    #[test]
    fn a_gate_shows_its_own_state_like_any_task() {
        for (task_state, expected_color, status_word) in [
            ("blocked", style::BLOCKED, "blocked"),
            ("review", style::REVIEW, "waits review"),
        ] {
            let doc = queued_tasks(serde_json::json!([
                {"id": "A", "title": "input", "state": "done", "deps": [], "attempts": [
                    {"id": "A·a1", "n": 1, "state": "done"}
                ]},
                {"id": "G", "title": "join", "kind": "gate", "owner": "reviewer",
                 "unblock": "operator", "state": task_state, "deps": ["A"], "attempts": [
                    {"id": "G·a1", "n": 1, "state": "working"}
                 ]}
            ]));

            let scene = build(&doc, None, None, None, &ViewOpts::default());
            let gate = scene.rows.iter().find(|r| r.name == "G").expect("gate row");
            assert_eq!(gate.glyph, style::state_glyph(task_state));
            assert_eq!(gate.glyph_color, expected_color);
            assert_eq!(gate.status.first().map(|s| s.0.as_str()), Some(status_word));
        }

        let canceled = queued_tasks(serde_json::json!([
            {"id": "A", "title": "input", "state": "done", "deps": [], "attempts": [
                {"id": "A·a1", "n": 1, "state": "done"}
            ]},
            {"id": "G", "title": "withdrawn join", "kind": "gate",
             "state": "canceled", "deps": ["A"], "attempts": []}
        ]));
        let scene = build(&canceled, None, None, None, &ViewOpts::default());
        let gate = scene.rows.iter().find(|r| r.name == "G").expect("gate row");
        assert_eq!(gate.glyph, style::state_glyph("canceled"));
        assert_eq!(gate.glyph_color, style::MUTED);
        assert_eq!(gate.status.first().map(|s| s.0.as_str()), Some("canceled"));
    }

    #[test]
    fn cyclic_all_stub_gates_do_not_recurse_forever() {
        let doc = queued_tasks(serde_json::json!([
            {"id": "G1", "title": "one", "kind": "gate", "state": "queued",
             "deps": ["G2"], "attempts": []},
            {"id": "G2", "title": "two", "kind": "gate", "state": "queued",
             "deps": ["G1"], "attempts": []}
        ]));

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        assert_eq!(keys(&scene), ["G1", "G2"]);
    }

    #[test]
    fn attempt_less_siblings_follow_task_declaration_order() {
        let doc = queued_tasks(serde_json::json!([
            {"id": "R", "title": "root", "state": "queued", "deps": [], "attempts": []},
            {"id": "Z-first", "title": "declared first", "state": "queued", "deps": ["R"], "attempts": []},
            {"id": "A-second", "title": "declared second", "state": "queued", "deps": ["R"], "attempts": []}
        ]));

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        assert_eq!(keys(&scene), ["R", "Z-first", "A-second"]);
    }

    #[test]
    fn queued_signals_are_derived_from_existing_task_facts() {
        let doc = queued_tasks(serde_json::json!([
            {"id": "D", "title": "done", "kind": "impl", "state": "done", "deps": [],
             "attempts": [{"id": "D·a1", "n": 1, "state": "done"}]},
            {"id": "R", "title": "ready", "kind": "impl", "owner": "dev",
             "state": "queued", "deps": ["D"], "attempts": []},
            {"id": "W", "title": "waiting", "kind": "impl", "owner": "dev",
             "state": "queued", "deps": ["R"], "attempts": []},
            {"id": "U", "title": "unassigned", "kind": "impl",
             "state": "queued", "deps": ["D"], "attempts": []},
            {"id": "Q", "title": "choose", "kind": "question", "owner": "operator",
             "state": "queued", "deps": ["D"], "attempts": []},
            {"id": "C", "title": "withdrawn", "kind": "impl",
             "state": "canceled", "deps": ["D"], "attempts": []},
            {"id": "X", "title": "still blocked", "kind": "impl", "owner": "dev",
             "state": "queued", "deps": ["C"], "attempts": []},
            {"id": "G", "title": "unowned join", "kind": "gate",
             "state": "queued", "deps": [], "inputs": ["D"], "attempts": []}
        ]));

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        let status = |key: &str| {
            scene.rows
                .iter()
                .find(|row| row.key == key)
                .unwrap()
                .status
                .iter()
                .map(|seg| seg.0.as_str())
                .collect::<String>()
        };
        assert_eq!(status("R"), "unclaimed", "an owner alone is not an assignment");
        assert_eq!(status("W"), "waits R");
        assert_eq!(status("U"), "unclaimed");
        assert_eq!(status("Q"), "waits you");
        assert_eq!(status("X"), "waits C", "cancellation is not success");
        assert_eq!(status("G"), "unclaimed", "gates use the same assignment rule");
        assert_eq!(scene.queue.len(), 1, "only questions enter attention");
        assert_eq!(scene.queue[0].task_id, "Q");
        assert_eq!(scene.queue[0].state, "needs_answer");
    }

    #[test]
    fn a_queued_attempt_without_an_assignment_is_unclaimed_everywhere() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 3,
            "run": {"id": "attempt-owner"},
            "projects": [{"id": "P", "title": "Core"}],
            "tasks": [
                {"id": "ROOT", "title": "root", "kind": "impl", "project": "P",
                 "state": "done", "deps": [], "attempts": [
                    {"id": "ROOT·a1", "n": 1, "state": "done"}
                 ]},
                {"id": "A", "title": "assigned by attempt", "kind": "impl", "project": "P",
                 "state": "queued", "deps": ["ROOT"], "attempts": [
                    {"id": "A·a1", "n": 1, "state": "queued", "actor": "dev"}
                 ]}
            ]
        }))
        .unwrap();

        let open = build(&doc, None, None, None, &ViewOpts::default());
        let task = open.rows.iter().find(|row| row.task_id == "A").unwrap();
        let task_status = task.status.iter().map(|seg| seg.0.as_str()).collect::<String>();
        assert_eq!((task.state.as_str(), task_status.as_str()), ("unclaimed", "unclaimed"));
        assert_eq!(selection_state(&doc, "A").as_deref(), Some("unclaimed"));
        assert_eq!(selection_state(&doc, "A·a1").as_deref(), Some("unclaimed"));
        let project = open.rows.iter().find(|row| row.key == "project:P").unwrap();
        let project_status = project.status.iter().map(|seg| seg.0.as_str()).collect::<String>();
        assert!(project_status.contains("1 unclaimed"), "{project_status}");
        assert!(open.queue.iter().all(|item| item.task_id != "A"));

        let folded: std::collections::HashSet<String> = ["project:P".to_string()].into();
        let closed = build(
            &doc,
            None,
            None,
            None,
            &ViewOpts { zoom: None, folded: Some(&folded), ..Default::default() },
        );
        let aggregate = closed
            .rows
            .iter()
            .find(|row| row.key == "project:P")
            .and_then(|row| row.fold.as_ref())
            .unwrap()
            .segs
            .iter()
            .map(|seg| seg.0.as_str())
            .collect::<String>();
        assert!(aggregate.contains("1 unclaimed"), "{aggregate}");

        let focus = crate::render::focus_card(&doc, "A", 48, None, &[], None).join("\n");
        assert!(focus.contains("· unclaimed"), "{focus}");
        assert!(!focus.contains("queued"), "{focus}");
    }

    #[test]
    fn cancellation_adds_a_stub_without_repainting_attempt_history() {
        let doc = queued_tasks(serde_json::json!([
            {"id": "C", "title": "withdrawn", "kind": "impl", "state": "canceled",
             "deps": [], "attempts": [
                {"id": "C·a1", "n": 1, "state": "done"},
                {"id": "C·a2", "n": 2, "state": "lost",
                 "cause": {"type": "followup", "ref": "C·a1"}}
             ]}
        ]));

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        let first = scene.rows.iter().find(|row| row.key == "C·a1").unwrap();
        let latest = scene.rows.iter().find(|row| row.key == "C·a2").unwrap();
        let current = scene.rows.iter().find(|row| row.key == "C").unwrap();
        assert_eq!((first.state.as_str(), first.glyph), ("done", '●'));
        assert_eq!((latest.state.as_str(), latest.glyph), ("lost", '?'));
        assert_eq!((current.state.as_str(), current.glyph), ("canceled", '×'));
        assert_eq!(scene.queue.iter().map(|item| item.state.as_str()).collect::<Vec<_>>(), ["lost"]);
        assert!(settled_roots(&doc).is_empty());
    }

    #[test]
    fn a_queued_retry_gets_a_current_stub_without_repainting_history() {
        let doc = queued_tasks(serde_json::json!([
            {"id": "D", "title": "foundation", "kind": "impl", "state": "done",
             "deps": [], "attempts": [{"id": "D·a1", "n": 1, "state": "done"}]},
            {"id": "R", "title": "retry", "kind": "impl", "owner": "dev",
             "state": "queued", "deps": ["D"], "attempts": [
                {"id": "R·a1", "n": 1, "state": "failed"}
             ]},
            {"id": "X", "title": "downstream", "kind": "impl", "owner": "dev",
             "state": "queued", "deps": ["R"], "attempts": []}
        ]));

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        assert_eq!(keys(&scene), ["D·a1", "R", "R·a1", "X"]);
        let failed = scene.rows.iter().find(|row| row.key == "R·a1").unwrap();
        let current = scene.rows.iter().find(|row| row.key == "R").unwrap();
        let downstream = scene.rows.iter().find(|row| row.key == "X").unwrap();
        assert_eq!((failed.state.as_str(), failed.glyph), ("failed", '✗'));
        assert_eq!((current.state.as_str(), current.glyph), ("unclaimed", '○'));
        assert_eq!(failed.parent.as_deref(), Some("R"));
        assert_eq!(downstream.parent, None);
        assert_eq!(
            current.status.iter().map(|seg| seg.0.as_str()).collect::<String>(),
            "unclaimed"
        );
        assert_eq!(
            downstream.status.iter().map(|seg| seg.0.as_str()).collect::<String>(),
            "waits R"
        );
        assert!(settled_roots(&doc).is_empty(), "queued retry prevents auto-fold");
    }

    #[test]
    fn a_fold_hides_the_group_but_not_the_alarm() {
        let mut doc = mini();
        doc.projects = serde_json::from_value(serde_json::json!([{"id": "P", "title": "Group"}])).unwrap();
        for task in doc.tasks.as_mut().unwrap() {
            task.project = Some("P".into());
        }
        let folded: std::collections::HashSet<String> = ["project:P".to_string()].into();
        let scene = build(&doc, None, None, None, &ViewOpts { zoom: None, folded: Some(&folded), ..Default::default() });
        assert_eq!(keys(&scene), ["project:P"], "fallback must not resurrect folded rows");
        let chip = scene.rows[0].fold.as_ref().expect("fold chip");
        // C's working attempt displays as blocked (task state outranks) —
        // the chip must carry that, in blocked ink
        assert_eq!(chip.hot, Some(crate::style::BLOCKED));
        let text: String = chip.segs.iter().map(|Seg(s, _)| s.as_str()).collect();
        assert_eq!(scene.rows[0].glyph, '▸');
        assert_eq!(scene.rows[0].title, "Group", "a folded group keeps its name");
        assert!(text.contains("1 blocked") && text.contains("3 done"), "{text}");
    }

    #[test]
    fn zoom_reroots_and_counts_attention_left_outside() {
        let doc = mini();
        let scene = build(&doc, None, None, None, &ViewOpts { zoom: Some("B·a1"), folded: None, ..Default::default() });
        assert_eq!(keys(&scene), ["B·a1"]);
        let z = scene.zoom.as_ref().expect("zoom note");
        assert_eq!(z.root, "B·a1");
        assert_eq!(z.outside, 1, "blocked C is outside the zoom and must be counted");
        assert!(scene.queue.is_empty(), "C leaves the visible queue under this zoom");
    }

    #[test]
    fn unknown_zoom_key_draws_the_full_run() {
        let doc = mini();
        let scene = build(&doc, None, None, None, &ViewOpts { zoom: Some("nope"), folded: None, ..Default::default() });
        assert_eq!(scene.rows.len(), 4);
        assert!(scene.zoom.is_none());
    }

    #[test]
    fn search_matches_ids_titles_and_agents() {
        let doc = mini();
        let scene = build(&doc, None, None, None, &ViewOpts::default());
        let c = scene.rows.iter().find(|r| r.key == "C·a1").unwrap();
        assert!(row_matches(c, "c·a1") && row_matches(c, "impl: c") && row_matches(c, "C"));
        assert!(!row_matches(c, "impl: d"));
    }

    fn project_navigation_doc() -> Doc {
        serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "projects", "title": "project navigation"},
            "projects": [
                {"id": "ROOT", "title": "Recovery"},
                {"id": "CHILD", "title": "Core", "parent": "ROOT"},
                {"id": "EMPTY", "title": "Empty", "parent": "ROOT"},
                {"id": "OUT", "title": "Outside"}
            ],
            "tasks": [
                {"id": "PLAN", "title": "plan", "kind": "plan", "project": "CHILD",
                 "owner": "lead", "state": "done", "deps": [], "attempts": [
                    {"id": "PLAN·a1", "n": 1, "state": "done"}
                 ]},
                {"id": "DEV", "title": "develop", "kind": "impl", "project": "CHILD",
                 "owner": "dev", "state": "queued", "deps": ["PLAN"], "attempts": []},
                {"id": "OUTSIDE", "title": "outside", "kind": "impl", "project": "OUT",
                 "state": "queued", "deps": [], "attempts": []}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn projects_are_selectable_foldable_nodes_with_connected_navigation() {
        let doc = project_navigation_doc();
        let open = build(&doc, None, None, None, &ViewOpts::default());
        let row = |key: &str| open.rows.iter().find(|row| row.key == key).unwrap();

        assert!(row("project:ROOT").selectable);
        assert!(row("project:ROOT").has_kids);
        assert_eq!(row("project:CHILD").parent.as_deref(), Some("project:ROOT"));
        assert_eq!(row("PLAN·a1").parent.as_deref(), Some("project:CHILD"));
        assert_eq!(row("DEV").parent.as_deref(), Some("project:CHILD"));
        assert_eq!(ancestors(&doc, "DEV"), ["project:CHILD", "project:ROOT"]);
        assert!(key_exists(&doc, "project:CHILD"));

        let folded: std::collections::HashSet<String> = ["project:ROOT".to_string()].into();
        let closed = build(
            &doc,
            Some("project:ROOT"),
            None,
            None,
            &ViewOpts {
                zoom: None,
                folded: Some(&folded),
                ..Default::default()
            },
        );
        assert_eq!(
            closed.rows.iter().map(|row| row.key.as_str()).collect::<Vec<_>>(),
            ["project:ROOT", "project:OUT", "OUTSIDE"]
        );
        let root = closed.rows.iter().find(|row| row.key == "project:ROOT").unwrap();
        assert_eq!(root.glyph, '▸');
        assert!(root.fold.is_some());
        assert_eq!(root.name, "ROOT", "a project fold preserves its identity");

        let zoomed = build(
            &doc,
            Some("project:CHILD"),
            None,
            None,
            &ViewOpts {
                zoom: Some("project:CHILD"),
                folded: None,
                ..Default::default()
            },
        );
        assert_eq!(
            zoomed.rows.iter().map(|row| row.key.as_str()).collect::<Vec<_>>(),
            ["project:CHILD", "PLAN·a1", "DEV"]
        );
    }

    #[test]
    fn local_and_cross_project_gates_have_truthful_structural_parents() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "gates"},
            "projects": [
                {"id": "P", "title": "Product"},
                {"id": "A", "title": "A", "parent": "P"},
                {"id": "B", "title": "B", "parent": "P"},
                {"id": "C", "title": "C"}
            ],
            "tasks": [
                {"id": "A1", "title": "a1", "kind": "impl", "project": "A",
                 "state": "queued", "deps": [], "attempts": []},
                {"id": "A2", "title": "a2", "kind": "impl", "project": "A",
                 "state": "queued", "deps": ["A1"], "attempts": []},
                {"id": "LOCAL", "title": "local", "kind": "gate", "state": "queued",
                 "inputs": ["A1", "A2"], "deps": [], "attempts": []},
                {"id": "B1", "title": "b1", "kind": "impl", "project": "B",
                 "state": "queued", "deps": [], "attempts": []},
                {"id": "SHARED", "title": "shared", "kind": "gate", "state": "queued",
                 "inputs": ["A2", "B1"], "deps": [], "attempts": []},
                {"id": "C1", "title": "c1", "kind": "impl", "project": "C",
                 "state": "queued", "deps": [], "attempts": []},
                {"id": "CROSS", "title": "cross", "kind": "gate", "state": "queued",
                 "inputs": ["SHARED", "C1"], "deps": [], "attempts": []}
            ]
        }))
        .unwrap();

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        let parent = |key: &str| {
            scene
                .rows
                .iter()
                .find(|row| row.key == key)
                .unwrap()
                .parent
                .as_deref()
        };
        assert_eq!(parent("LOCAL"), Some("project:A"));
        assert_eq!(parent("SHARED"), Some("project:P"));
        assert_eq!(parent("CROSS"), None, "cross-top-level gates live at the run root");
    }

    #[test]
    fn folded_and_project_rollups_share_unclaimed_waiting_and_waits_you_signals() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "signals"},
            "projects": [{"id": "P", "title": "Signals"}],
            "tasks": [
                {"id": "ROOT", "title": "root", "kind": "impl", "project": "P",
                 "state": "done", "deps": [], "attempts": [
                    {"id": "ROOT·a1", "n": 1, "state": "done"}
                 ]},
                {"id": "READY", "title": "ready", "kind": "impl", "project": "P",
                 "owner": "dev", "state": "queued", "deps": ["ROOT"], "attempts": []},
                {"id": "WAIT", "title": "waiting", "kind": "impl", "project": "P",
                 "owner": "dev", "state": "queued", "deps": ["READY"], "attempts": []},
                {"id": "QUESTION", "title": "choose", "kind": "question", "project": "P",
                 "owner": "operator", "state": "queued", "deps": ["ROOT"], "attempts": []}
            ]
        }))
        .unwrap();

        let open = build(&doc, None, None, None, &ViewOpts::default());
        let status = |key: &str| {
            open.rows
                .iter()
                .find(|row| row.key == key)
                .unwrap()
                .status
                .iter()
                .map(|seg| seg.0.as_str())
                .collect::<String>()
        };
        assert_eq!(status("READY"), "unclaimed");
        assert_eq!(status("WAIT"), "waits READY");
        assert_eq!(status("QUESTION"), "waits you");
        let project = status("project:P");
        assert!(project.contains("1 unclaimed"), "{project}");
        assert!(project.contains("1 waiting"), "{project}");
        assert!(project.contains("1 waits you"), "{project}");

        let folded: std::collections::HashSet<String> = ["project:P".to_string()].into();
        let closed = build(
            &doc,
            None,
            None,
            None,
            &ViewOpts {
                zoom: None,
                folded: Some(&folded),
                ..Default::default()
            },
        );
        let aggregate = closed
            .rows
            .iter()
            .find(|row| row.key == "project:P")
            .unwrap()
            .fold
            .as_ref()
            .unwrap()
            .segs
            .iter()
            .map(|seg| seg.0.as_str())
            .collect::<String>();
        assert!(aggregate.contains("1 unclaimed"), "{aggregate}");
        assert!(aggregate.contains("1 waiting"), "{aggregate}");
        assert!(aggregate.contains("1 waits you"), "{aggregate}");
    }

    #[test]
    fn canceled_tasks_keep_history_but_only_live_or_lost_work_alarms_rollups() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "canceled"},
            "projects": [{"id": "P", "title": "Canceled"}],
            "tasks": [
                {"id": "QUIET", "title": "quiet", "kind": "impl", "project": "P",
                 "state": "canceled", "deps": [], "attempts": [
                    {"id": "QUIET·a1", "n": 1, "state": "failed"}
                 ]},
                {"id": "LIVE", "title": "live", "kind": "impl", "project": "P",
                 "state": "canceled", "deps": [], "attempts": [
                    {"id": "LIVE·a1", "n": 1, "state": "working"}
                 ]},
                {"id": "LOST", "title": "lost", "kind": "impl", "project": "P",
                 "state": "canceled", "deps": [], "attempts": [
                    {"id": "LOST·a1", "n": 1, "state": "lost"}
                 ]}
            ]
        }))
        .unwrap();

        let scene = build(&doc, None, None, None, &ViewOpts::default());
        for (key, state) in [
            ("QUIET·a1", "failed"),
            ("QUIET", "canceled"),
            ("LIVE·a1", "working"),
            ("LIVE", "canceled"),
            ("LOST·a1", "lost"),
            ("LOST", "canceled"),
        ] {
            assert_eq!(
                scene.rows.iter().find(|row| row.key == key).unwrap().state,
                state,
                "{key}"
            );
        }
        let project = scene.rows.iter().find(|row| row.key == "project:P").unwrap();
        let summary = project.status.iter().map(|seg| seg.0.as_str()).collect::<String>();
        assert!(summary.contains("1 canceled"), "quiet cancellation is counted: {summary}");
        assert!(summary.contains("1 working"), "live exception survives: {summary}");
        assert!(summary.contains("1 lost"), "lost exception survives: {summary}");
        assert!(!summary.contains("failed"), "discarded failure is not project truth: {summary}");
        assert_eq!(
            scene.queue.iter().map(|item| item.state.as_str()).collect::<Vec<_>>(),
            ["lost", "working"]
        );

        let folded: std::collections::HashSet<String> = ["project:P".to_string()].into();
        let closed = build(
            &doc,
            None,
            None,
            None,
            &ViewOpts { zoom: None, folded: Some(&folded), ..Default::default() },
        );
        let aggregate = closed.rows[0]
            .fold
            .as_ref()
            .unwrap()
            .segs
            .iter()
            .map(|seg| seg.0.as_str())
            .collect::<String>();
        assert!(
            aggregate.contains("1 canceled")
                && aggregate.contains("1 working")
                && aggregate.contains("1 lost"),
            "{aggregate}"
        );
        assert!(!aggregate.contains("failed"), "discarded history stays out: {aggregate}");
    }

    #[test]
    fn malformed_row_identities_render_but_are_never_interactive() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "bad-identities"},
            "projects": [
                {"id": "DUP", "title": "left"},
                {"id": "DUP", "title": "right"},
                {"id": "", "title": "empty"},
                {"id": "X", "title": "project-key-collision"}
            ],
            "tasks": [
                {"id": "T", "title": "left", "kind": "impl", "state": "queued",
                 "deps": [], "attempts": []},
                {"id": "T", "title": "right", "kind": "impl", "state": "queued",
                 "deps": [], "attempts": []},
                {"id": "", "title": "empty", "kind": "impl", "state": "queued",
                 "deps": [], "attempts": []},
                {"id": "A", "title": "attempt-left", "kind": "impl", "state": "working",
                 "deps": [], "attempts": [{"id": "ATT", "n": 1, "state": "working"}]},
                {"id": "B", "title": "attempt-right", "kind": "impl", "state": "working",
                 "deps": [], "attempts": [{"id": "ATT", "n": 1, "state": "working"}]},
                {"id": "BAD\u{001b}", "title": "control-id", "kind": "impl", "state": "queued",
                 "deps": [], "attempts": []},
                {"id": "project:X", "title": "task-key-collision", "kind": "impl", "state": "queued",
                 "deps": [], "attempts": []}
            ]
        }))
        .unwrap();

        let scene = build(&doc, Some("T"), None, None, &ViewOpts::default());
        assert_eq!(scene.rows.iter().filter(|row| row.title == "left").count(), 2);
        assert_eq!(scene.rows.iter().filter(|row| row.title == "right").count(), 2);
        assert!(scene
            .rows
            .iter()
            .filter(|row| matches!(row.title.as_str(), "left" | "right" | "empty"))
            .all(|row| !row.selectable));
        assert!(scene
            .rows
            .iter()
            .filter(|row| matches!(row.title.as_str(), "attempt-left" | "attempt-right" | "control-id"))
            .all(|row| !row.selectable));
        assert!(scene
            .rows
            .iter()
            .filter(|row| row.title.ends_with("key-collision"))
            .all(|row| !row.selectable));
        assert!(scene.selected_task.is_none());
        assert!(!key_exists(&doc, "T"));
        assert!(!key_exists(&doc, "project:DUP"));
        assert!(!key_exists(&doc, "ATT"));
        assert!(!key_exists(&doc, "BAD\u{1b}"));
    }

    #[test]
    fn malformed_project_cycles_render_once_and_stop() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "cycle"},
            "projects": [
                {"id": "A", "title": "A", "parent": "B"},
                {"id": "B", "title": "B", "parent": "A"}
            ],
            "tasks": [
                {"id": "T", "title": "task", "kind": "impl", "project": "A",
                 "state": "queued", "deps": [], "attempts": []}
            ]
        }))
        .unwrap();
        let scene = build(&doc, None, None, None, &ViewOpts::default());
        assert_eq!(scene.rows.iter().filter(|row| row.project).count(), 2);
        assert_eq!(scene.rows.iter().filter(|row| row.task_id == "T").count(), 1);
    }

    fn phase_doc() -> Doc {
        let task = |id: &str, project: &str, state: &str, deps: &[&str]| {
            serde_json::json!({"id": id, "title": id, "kind": "impl", "owner": "dev",
                               "project": project, "state": state, "deps": deps,
                               "attempts": []})
        };
        serde_json::from_value(serde_json::json!({
            "dagr": 3,
            "run": {"id": "phases", "title": "Phases"},
            "projects": [
                {"id": "P1", "title": "Done", "description": "All\r\nfinished."},
                {"id": "P2", "title": "Dropped"},
                {"id": "P3", "title": "Building"},
                {"id": "P4", "title": "Next"},
                {"id": "P5", "title": "Nothing yet"},
                {"id": "P6", "title": "Mixed"},
                {"id": "P7", "title": "Stuck"},
                {"id": "P8", "title": "Parent"},
                {"id": "P8a", "title": "Child", "parent": "P8",
                 "description": "nested descriptions do not count"}
            ],
            "tasks": [
                task("D1", "P1", "done", &[]),
                task("C1", "P2", "canceled", &[]),
                task("C2", "P2", "canceled", &[]),
                task("W1", "P3", "working", &[]),
                task("Q1", "P4", "queued", &["W1"]),
                task("M1", "P6", "done", &[]),
                task("M2", "P6", "canceled", &[]),
                task("B1", "P7", "blocked", &["D1"]),
                task("N1", "P8a", "done", &[])
            ]
        }))
        .unwrap()
    }

    #[test]
    fn only_current_phases_start_open() {
        let doc = phase_doc();
        let mut folded: Vec<String> = default_folded(&doc).into_iter().collect();
        folded.sort();
        // finished, canceled, not started and finished-through-a-child; the
        // working, blocked and empty ones stay open, and so do nested groups
        assert_eq!(folded, ["project:P1", "project:P2", "project:P4", "project:P6", "project:P8"]);

        // a phase with work done and the rest waiting has started
        let mut started = phase_doc();
        started.tasks.as_mut().unwrap()[0].project = Some("P4".into());
        assert!(!default_folded(&started).contains("project:P4"));

        // a zoom is an explicit look: what it points at stays open
        let none = std::collections::HashSet::new();
        let opts = ViewOpts { zoom: Some("project:P1"), opened: Some(&none), ..Default::default() };
        assert!(build(&doc, None, None, None, &opts).rows.iter().any(|r| r.key == "D1"));
    }

    #[test]
    fn a_group_row_has_its_counts_and_explains_itself_where_that_helps() {
        let doc = phase_doc();
        let row = |opts: &ViewOpts, id: &str| {
            let key = format!("project:{id}");
            let scene = build(&doc, None, None, None, opts);
            let r = scene.rows.iter().find(|r| r.key == key).unwrap();
            let counts: String = r.status.iter().map(|s| s.0.as_str()).collect();
            (counts, r.explain.clone(), r.state.clone())
        };
        let none = std::collections::HashSet::new();
        let first = ViewOpts { opened: Some(&none), ..Default::default() };
        assert_eq!(row(&first, "P4"), ("not started · 1 waiting".into(), None, "waiting".into()));
        assert_eq!(row(&first, "P2").0, "2 canceled");
        assert_eq!(row(&first, "P1").1, None, "a folded finished phase says nothing more");
        assert_eq!(row(&ViewOpts::default(), "P1").1.as_deref(), Some("All finished."), "CRLF joins");
        assert_eq!(row(&first, "P6").2, "canceled", "a mix reads canceled on the row");
        let quiet = ViewOpts { quiet: true, ..Default::default() };
        assert_eq!(row(&quiet, "P1").1, None);
        let less = ViewOpts { detail: Detail::Less, ..Default::default() };
        assert_eq!(row(&less, "P1").1, None);
    }

    #[test]
    fn the_header_counts_only_what_is_not_zero() {
        let mut doc = phase_doc();
        let scene = build(&doc, None, None, None, &ViewOpts::default());
        assert_eq!(scene.run_counts, ["1 working", "1 blocked"]);
        for task in doc.tasks.as_mut().unwrap() {
            task.state = Some("done".into());
        }
        doc.run.as_mut().unwrap().started_at = Some("2026-01-05T10:00:00Z".into());
        doc.generated_at = Some("2026-01-05T13:05:00Z".into());
        let scene = build(&doc, None, None, None, &ViewOpts::default());
        assert!(scene.run_counts.is_empty(), "{:?}", scene.run_counts);
        assert_eq!(scene.run_meta, ["started 10:00", "ran 3h 5m"]);
    }

    #[test]
    fn the_purpose_lines_join_into_one_paragraph() {
        assert_eq!(one_line("first\r\nsecond").as_deref(), Some("first second"));
        assert_eq!(one_line("a\n\n  b  \nc\n").as_deref(), Some("a b c"));
        assert_eq!(one_line(" \r\n "), None);
        // control characters stay for the paint boundary to escape
        assert_eq!(one_line("x\u{1b}[31my").as_deref(), Some("x\u{1b}[31my"));
    }
}
