//! The run's team in `dagr view`: each session's role, agent, live Herdr
//! state, current work, goal, worktree and branch, plus flags where the
//! record and Herdr disagree.
//!
//! The record (`team[]` and the task/attempt states) is the authority for
//! who is on the team and what they were given. Herdr only says what each
//! member's pane is doing right now. Two sources feed that live state:
//!
//! - on unix, the existing socket link ([`crate::herdr::Link`]), with the
//!   team panes added to its watch set;
//! - on Windows, and wherever the socket link is not connected, a poller
//!   thread here that runs `herdr agent list` every [`LIVE_PERIOD`].
//!
//! A second thread reads git branches for members whose record names a
//! folder but no branch. Both threads run away from drawing: a slow Herdr
//! or git call never delays a redraw, and a slow git never delays a Herdr
//! read. Nothing here writes to Herdr or git.

use crate::contract::{Doc, Task, TeamMember};
use std::collections::HashMap;
use std::ffi::OsString;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Herdr is read once per period, measured from the start of each read so a
/// slow call does not stretch the gap.
pub const LIVE_PERIOD: Duration = Duration::from_millis(400);
/// One `herdr agent list` call; a slower call counts as a failed read.
pub const HERDR_TIMEOUT: Duration = Duration::from_millis(350);
/// A folder's branch is re-read once its cached value is this old.
pub const BRANCH_TTL: Duration = Duration::from_secs(10);
/// One git call.
pub const GIT_TIMEOUT: Duration = Duration::from_millis(800);
/// While a live team is shown, the view checks for fresh live data this
/// often between input polls (see `view::wait_for_input`).
pub const WAKE_SLICE: Duration = Duration::from_millis(50);
/// The most bytes kept from one child's stdout; the rest is read and
/// dropped so the child never stalls on a full pipe.
pub const STDOUT_CAP: u64 = 1024 * 1024;

/// What Herdr reports for one agent pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub status: String,
    pub cwd: Option<String>,
}

/// pane id → what Herdr reports for the agent in that pane.
pub type Agents = HashMap<String, Seen>;

/// The live state the view draws from. `agents: None` means no live basis:
/// every member is drawn from the record alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Live {
    pub agents: Option<Agents>,
    /// folder → its git branch (`None` when the folder is not a checkout or
    /// has not been read yet).
    pub branches: HashMap<String, Option<String>>,
    /// Herdr failed twice in a row while some member has a pane.
    pub record_only: bool,
}

// ── parsing `herdr agent list` ──────────────────────────────────────

/// Parse `herdr agent list` output:
/// `{"result": {"agents": [{"pane_id", "agent_status", "cwd", …}]}}`.
/// `None` for an error object or anything that is not that shape; entries
/// without a string `pane_id` are skipped.
pub fn parse_agent_list(raw: &[u8]) -> Option<Agents> {
    let v: serde_json::Value = serde_json::from_slice(raw).ok()?;
    if v.get("error").is_some() {
        return None;
    }
    let list = v.pointer("/result/agents")?.as_array()?;
    let mut agents = HashMap::new();
    for a in list {
        let Some(pane) = a.get("pane_id").and_then(|p| p.as_str()) else { continue };
        let status = a.get("agent_status").and_then(|s| s.as_str()).unwrap_or("unknown");
        let cwd = a.get("cwd").and_then(|c| c.as_str()).map(str::to_string);
        agents.insert(pane.to_string(), Seen { status: status.to_string(), cwd });
    }
    Some(agents)
}

// ── reading the record ──────────────────────────────────────────────

fn text(value: &Option<String>) -> &str {
    value.as_deref().map(str::trim).unwrap_or("")
}

fn nonblank(value: &Option<String>) -> Option<String> {
    Some(text(value)).filter(|s| !s.is_empty()).map(str::to_string)
}

/// The team members the view draws: those with a nonblank `role`, in
/// record order (`dagr check` reports the others).
pub fn members(doc: &Doc) -> Vec<TeamMember> {
    doc.team_members()
        .into_iter()
        .filter(|m| !text(&m.role).is_empty())
        .collect()
}

/// Whether the team needs the live threads: a member with a pane (Herdr
/// state) or a folder without a branch (git).
pub fn needs_live(team: &[TeamMember]) -> bool {
    team.iter().any(|m| {
        !text(&m.pane).is_empty() || (!text(&m.worktree).is_empty() && text(&m.branch).is_empty())
    })
}

fn has_pane(team: &[TeamMember]) -> bool {
    team.iter().any(|m| !text(&m.pane).is_empty())
}

/// `"working"`, `"review"` or `None`: the member's busiest task or attempt
/// in the record. An attempt counts when its `actor` names the member's role
/// or agent (any case); a busy task with no busy attempt is its `owner`'s.
pub fn recorded(doc: &Doc, member: &TeamMember) -> Option<&'static str> {
    let names: Vec<String> = [&member.role, &member.agent]
        .into_iter()
        .map(|v| text(v).to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let named = |who: &Option<String>| {
        let who = text(who).to_lowercase();
        !who.is_empty() && names.contains(&who)
    };
    let busy = |state: &Option<String>| matches!(state.as_deref(), Some("working" | "review"));
    let (mut working, mut review) = (false, false);
    let mut mark = |state: &Option<String>| match state.as_deref() {
        Some("working") => working = true,
        Some("review") => review = true,
        _ => {}
    };
    for task in doc.tasks.as_deref().unwrap_or(&[]) {
        let mut any_busy = false;
        for a in task.attempts.iter().filter(|a| busy(&a.state)) {
            any_busy = true;
            if named(&a.actor) {
                mark(&a.state);
            }
        }
        if !any_busy && busy(&task.state) && named(&task.owner) {
            mark(&task.state);
        }
    }
    if working {
        Some("working")
    } else if review {
        Some("review")
    } else {
        None
    }
}

/// The assignment behind `recorded(doc, member) == Some("working")`: the
/// first working attempt whose `actor` names the member, as (task,
/// attempt); else a working task with no busy attempt that the member
/// owns, as (task, None).
pub fn working_assignment(doc: &Doc, member: &TeamMember) -> Option<(String, Option<String>)> {
    let names: Vec<String> = [&member.role, &member.agent]
        .into_iter()
        .map(|v| text(v).to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let named = |who: &Option<String>| {
        let who = text(who).to_lowercase();
        !who.is_empty() && names.contains(&who)
    };
    let busy = |state: &Option<String>| matches!(state.as_deref(), Some("working" | "review"));
    let tasks = doc.tasks.as_deref().unwrap_or(&[]);
    for task in tasks {
        for a in task.attempts.iter().filter(|a| a.state.as_deref() == Some("working")) {
            if named(&a.actor) {
                return Some((text(&task.id).to_string(), nonblank(&a.id)));
            }
        }
    }
    tasks
        .iter()
        .find(|t| {
            t.state.as_deref() == Some("working") && named(&t.owner) && !t.attempts.iter().any(|a| busy(&a.state))
        })
        .map(|t| (text(&t.id).to_string(), None))
}

/// `word` appears in `text` as a whole word, ignoring case (`team LEAD`
/// yes, `Leader` and `lead_dev` no).
fn has_word(text: &str, word: &str) -> bool {
    let lower = text.to_lowercase();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    lower.match_indices(word).any(|(i, _)| {
        let before = lower[..i].chars().next_back();
        let after = lower[i + word.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

/// The orchestrator: the member on `run.orchestrator.pane`, else (no such
/// pane in the record) a member whose role contains the word "lead". It
/// coordinates without a task row of its own, so it is never flagged as
/// missing from the record.
pub fn coordinates(doc: &Doc, member: &TeamMember) -> bool {
    let pane = doc
        .run
        .as_ref()
        .and_then(|r| r.orchestrator.as_ref())
        .map(|o| text(&o.pane))
        .unwrap_or("");
    if !pane.is_empty() {
        return text(&member.pane) == pane;
    }
    has_word(text(&member.role), "lead")
}

/// Folders whose branch git should read: each member's record worktree,
/// else the folder Herdr reports for its pane, when the record names no
/// branch. Deduplicated, in record order.
pub fn branch_folders(team: &[TeamMember], agents: Option<&Agents>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in team {
        if !text(&m.branch).is_empty() {
            continue;
        }
        if let Some(folder) = folder_of(m, agents) {
            if !out.contains(&folder) {
                out.push(folder);
            }
        }
    }
    out
}

fn folder_of(m: &TeamMember, agents: Option<&Agents>) -> Option<String> {
    nonblank(&m.worktree).or_else(|| {
        let pane = text(&m.pane);
        if pane.is_empty() {
            return None;
        }
        agents?.get(pane)?.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
    })
}

/// Pane folders as listing entries without a state, for [`branch_folders`].
fn folders_only(cwds: &HashMap<String, String>) -> Agents {
    cwds.iter()
        .map(|(pane, cwd)| (pane.clone(), Seen { status: "unknown".into(), cwd: Some(cwd.clone()) }))
        .collect()
}

/// The live state while the unix socket link is connected: each team
/// pane's state and folder from the link, with the branches the git
/// thread read (`polled`).
pub fn from_socket(team: &[TeamMember], hints: &crate::herdr::Hints, polled: Live) -> Live {
    let agents = team
        .iter()
        .filter_map(|m| {
            let pane = text(&m.pane);
            let status = hints.pane_status.get(pane)?;
            let cwd = hints.pane_cwd.get(pane).cloned();
            Some((pane.to_string(), Seen { status: status.clone(), cwd }))
        })
        .collect();
    Live { agents: Some(agents), branches: polled.branches, record_only: false }
}

// ── the view model ──────────────────────────────────────────────────

pub const FLAG_RECORD_WORKING: &str = "⚠ record says working";
pub const FLAG_NOT_IN_RECORD: &str = "⚠ not in record";

/// One member as drawn: active ones get a line each, the others share one.
#[derive(Clone, Debug, PartialEq)]
pub struct MemberView {
    pub role: String,
    pub agent: String,
    /// `working | blocked | idle | done | unknown`.
    pub state: &'static str,
    pub active: bool,
    /// Active: `doing`. Inactive: `doing`, else the task's description,
    /// else its title, else the task id.
    pub work: String,
    /// The tasks the record has the member working on.
    pub on: Vec<String>,
    pub flag: Option<&'static str>,
    pub goal: Option<String>,
    /// `folder · branch`, or whichever of the two is known.
    pub place: Option<String>,
    /// The open PR of the tasks the line names (`on`), when they all have
    /// the same one (`#42`).
    pub pr: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TeamView {
    pub members: Vec<MemberView>,
    /// Live state is unavailable although a member has a pane.
    pub record_only: bool,
    /// The `--alert-lead` status line (`alerts on · 2 sent · …`); `None`
    /// when alerts are off.
    pub alerts: Option<String>,
}

/// The tasks the record gives `member` right now: the ones whose running
/// attempt (or, without one, owner) names it, working or under review, and
/// blocked ones while the member is blocked. Else the member's own `task`
/// if it is one of those.
fn on_tasks(doc: &Doc, member: &TeamMember, blocked: bool) -> Vec<String> {
    let names: Vec<String> = [&member.role, &member.agent]
        .into_iter()
        .map(|v| text(v).to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let named = |who: Option<&str>| who.is_some_and(|w| names.contains(&w.trim().to_lowercase()));
    let busy = |state: Option<&str>| match state {
        Some("working" | "review") => true,
        Some("blocked") => blocked,
        _ => false,
    };
    let tasks = doc.tasks.as_deref().unwrap_or(&[]);
    let mine: Vec<String> = tasks
        .iter()
        .filter(|t| busy(t.state.as_deref()))
        .filter(|t| {
            let latest = t.attempts.iter().max_by_key(|a| a.n.unwrap_or(0));
            named(latest.map_or(t.owner.as_deref(), |a| a.actor.as_deref()))
        })
        .filter_map(|t| t.id.clone())
        .collect();
    if !mine.is_empty() {
        return mine;
    }
    let own = text(&member.task);
    tasks
        .iter()
        .find(|t| !own.is_empty() && t.id.as_deref() == Some(own) && busy(t.state.as_deref()))
        .and_then(|t| t.id.clone())
        .into_iter()
        .collect()
}

fn live_state(status: &str) -> &'static str {
    match status {
        "working" => "working",
        "blocked" => "blocked",
        "idle" => "idle",
        "done" => "done",
        _ => "unknown",
    }
}

/// Build the team as drawn from the record and the live state. `None` when
/// the record has no team member with a role: such runs draw as before.
pub fn view(doc: &Doc, live: &Live) -> Option<TeamView> {
    let team = members(doc);
    if team.is_empty() {
        return None;
    }
    let tasks = doc.tasks.as_deref().unwrap_or(&[]);
    let mut out = Vec::with_capacity(team.len());
    for m in &team {
        let pane = text(&m.pane);
        let seen = if pane.is_empty() {
            None
        } else {
            live.agents.as_ref().and_then(|a| a.get(pane))
        };
        let record = recorded(doc, m);
        let (state, flag) = match seen {
            Some(s) => {
                let state = live_state(&s.status);
                let flag = if record == Some("working") && matches!(state, "idle" | "done") {
                    Some(FLAG_RECORD_WORKING)
                } else if state == "working" && record.is_none() && !coordinates(doc, m) {
                    Some(FLAG_NOT_IN_RECORD)
                } else {
                    None
                };
                (state, flag)
            }
            None => (if record.is_some() { "working" } else { "idle" }, None),
        };
        let active = matches!(state, "working" | "blocked") || record.is_some();
        let doing = text(&m.doing).to_string();
        let (work, goal, place) = if active {
            let folder = folder_of(m, live.agents.as_ref());
            let branch = nonblank(&m.branch).or_else(|| {
                folder.as_ref().and_then(|f| live.branches.get(f).cloned().flatten())
            });
            let place = match (folder, branch) {
                (Some(f), Some(b)) => Some(format!("{f} · {b}")),
                (Some(f), None) => Some(f),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            (doing, nonblank(&m.goal), place)
        } else {
            let task_id = text(&m.task);
            let task = tasks.iter().find(|t| !task_id.is_empty() && t.id.as_deref() == Some(task_id));
            let work = Some(doing)
                .filter(|d| !d.is_empty())
                .or_else(|| {
                    task.and_then(|t| t.description_text())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| task.and_then(|t| t.title.as_deref()).map(str::trim).filter(|s| !s.is_empty()))
                        .map(str::to_string)
                })
                .unwrap_or_else(|| task_id.to_string());
            (work, None, None)
        };
        let on = if active { on_tasks(doc, m, state == "blocked") } else { Vec::new() };
        // the PR of the tasks the line names, when they all share one
        let prs: Vec<Option<String>> = on
            .iter()
            .map(|id| {
                tasks
                    .iter()
                    .find(|t| t.id.as_deref() == Some(id.as_str()))
                    .filter(|t| t.delivery().merged.is_none())
                    .and_then(Task::pr_label)
            })
            .collect();
        let pr = prs.first().cloned().flatten().filter(|first| prs.iter().all(|p| p.as_ref() == Some(first)));
        out.push(MemberView {
            on,
            role: text(&m.role).to_string(),
            agent: text(&m.agent).to_string(),
            state,
            active,
            work,
            flag,
            goal,
            place,
            pr,
        });
    }
    Some(TeamView { members: out, record_only: live.record_only && has_pane(&team), alerts: None })
}

// ── the live threads ────────────────────────────────────────────────

/// One Herdr read: `None` when Herdr is unset, missing, failing or slow.
pub type HerdrRead = Box<dyn FnMut() -> Option<Agents> + Send>;
/// One git read for a folder: its branch, `detached <sha>`, or `None`.
pub type GitRead = Box<dyn FnMut(&str) -> Option<String> + Send>;

/// Time for the live loops, injectable so tests run on a fake clock.
pub trait Clock {
    /// Time since the clock started.
    fn now(&self) -> Duration;
    /// Wait up to `d`. `false` once the live state is stopped.
    fn wait(&self, d: Duration) -> bool;
}

#[derive(Default)]
struct Stopper {
    stopped: Mutex<bool>,
    cv: Condvar,
}

impl Stopper {
    fn stop(&self) {
        if let Ok(mut s) = self.stopped.lock() {
            *s = true;
        }
        self.cv.notify_all();
    }
}

struct RealClock {
    start: Instant,
    stop: Arc<Stopper>,
}

impl Clock for RealClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn wait(&self, d: Duration) -> bool {
        let Ok(guard) = self.stop.stopped.lock() else { return false };
        match self.stop.cv.wait_timeout_while(guard, d, |stopped| !*stopped) {
            Ok((stopped, _)) => !*stopped,
            Err(_) => false,
        }
    }
}

#[derive(Default)]
struct Inner {
    team: Vec<TeamMember>,
    /// The last good Herdr read, kept through one failed read.
    good: Option<Agents>,
    agents: Option<Agents>,
    folders: Vec<String>,
    record_only: bool,
    /// folder → (when read, branch)
    cache: HashMap<String, (Duration, Option<String>)>,
    state: Live,
}

/// State shared by the view and the two live threads. The lock is never
/// held across a Herdr or git call.
#[derive(Default)]
pub struct Shared {
    inner: Mutex<Inner>,
    generation: AtomicU64,
    /// `Some` while the unix socket link is connected: skip the CLI read
    /// and take each pane's folder (pane id → cwd) from the link instead.
    socket: Mutex<Option<HashMap<String, String>>>,
    /// Read Herdr even without a team pane: `--alert-lead` watches working
    /// attempts' panes too.
    extra: AtomicBool,
}

impl Shared {
    fn with_team(team: Vec<TeamMember>) -> Shared {
        let shared = Shared::default();
        if let Ok(mut inner) = shared.inner.lock() {
            inner.team = team;
        }
        shared
    }

    /// Rebuild the drawn state from the latest Herdr result and the cached
    /// branches; the generation moves only when it changed.
    fn publish(&self, inner: &mut Inner) {
        let branches = inner
            .folders
            .iter()
            .map(|f| (f.clone(), inner.cache.get(f).and_then(|(_, b)| b.clone())))
            .collect();
        let next = Live { agents: inner.agents.clone(), branches, record_only: inner.record_only };
        if next != inner.state {
            inner.state = next;
            self.generation.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Read Herdr once and publish its states with whatever branches are
    /// cached; never waits on git. One failed read keeps the last good
    /// states; a second in a row leaves the team to the record. While the
    /// socket link is connected there is no read: the link's pane folders
    /// still feed the branch lookup.
    pub(crate) fn read_herdr(&self, read: &mut dyn FnMut() -> Option<Agents>) {
        let Some((team, panes)) = self.inner.lock().ok().map(|i| (i.team.clone(), has_pane(&i.team)))
        else {
            return;
        };
        let panes = panes || self.extra.load(Ordering::SeqCst);
        let socket = self.socket.lock().ok().and_then(|s| s.clone());
        let paused = socket.is_some();
        let fresh = if panes && !paused { read() } else { None };
        let Ok(mut inner) = self.inner.lock() else { return };
        let agents = if paused || !panes {
            None
        } else if fresh.is_none() {
            inner.good.take()
        } else {
            inner.good = fresh.clone();
            fresh
        };
        inner.folders = match &socket {
            Some(cwds) => branch_folders(&team, Some(&folders_only(cwds))),
            None => branch_folders(&team, agents.as_ref()),
        };
        inner.record_only = agents.is_none() && panes && !paused;
        inner.agents = agents;
        self.publish(&mut inner);
    }

    /// Re-read each folder's branch once its cache entry is
    /// [`BRANCH_TTL`] old. Git runs with the lock released.
    pub(crate) fn read_branches(&self, git: &mut dyn FnMut(&str) -> Option<String>, now: Duration) {
        let stale: Vec<String> = match self.inner.lock() {
            Ok(inner) => inner
                .folders
                .iter()
                .filter(|f| {
                    inner.cache.get(*f).map_or(true, |(at, _)| now.saturating_sub(*at) >= BRANCH_TTL)
                })
                .cloned()
                .collect(),
            Err(_) => return,
        };
        if stale.is_empty() {
            return;
        }
        let read: Vec<(String, Option<String>)> = stale.into_iter().map(|f| {
            let b = git(&f);
            (f, b)
        }).collect();
        let Ok(mut inner) = self.inner.lock() else { return };
        for (folder, branch) in read {
            inner.cache.insert(folder, (now, branch));
        }
        self.publish(&mut inner);
    }

    fn state(&self) -> Live {
        self.inner.lock().map(|i| i.state.clone()).unwrap_or_default()
    }
}

/// The Herdr loop: read, then wait out the rest of [`LIVE_PERIOD`] counted
/// from the start of the read.
pub(crate) fn herdr_loop(shared: &Shared, read: &mut dyn FnMut() -> Option<Agents>, clock: &dyn Clock) {
    loop {
        let started = clock.now();
        shared.read_herdr(read);
        let spent = clock.now().saturating_sub(started);
        if !clock.wait(LIVE_PERIOD.saturating_sub(spent)) {
            return;
        }
    }
}

/// The git loop: git can take up to [`GIT_TIMEOUT`] per call, so it runs
/// on its own thread and the Herdr reads never wait on it.
pub(crate) fn branch_loop(shared: &Shared, git: &mut dyn FnMut(&str) -> Option<String>, clock: &dyn Clock) {
    loop {
        shared.read_branches(git, clock.now());
        if !clock.wait(LIVE_PERIOD) {
            return;
        }
    }
}

/// The team's live state, read on two background threads. Dropping it
/// stops both; each exits within one call timeout.
pub struct TeamLive {
    shared: Arc<Shared>,
    stop: Arc<Stopper>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl TeamLive {
    /// Start reading Herdr (`herdr agent list`) and git for `team`.
    pub fn start(team: Vec<TeamMember>, session: Option<String>) -> TeamLive {
        let scope = herdr_scope(session.as_deref(), |k| std::env::var(k).ok());
        let bin = crate::herdr::select_prompt_cli_bin(std::env::var_os("HERDR_BIN_PATH"));
        let read: HerdrRead = Box::new(move || herdr_agents(&bin, scope.as_deref()?));
        TeamLive::start_with(team, read, Box::new(git_branch))
    }

    pub(crate) fn start_with(team: Vec<TeamMember>, mut read: HerdrRead, mut git: GitRead) -> TeamLive {
        let shared = Arc::new(Shared::with_team(team));
        let stop = Arc::new(Stopper::default());
        let start = Instant::now();
        let herdr = {
            let (shared, clock) = (Arc::clone(&shared), RealClock { start, stop: Arc::clone(&stop) });
            std::thread::spawn(move || herdr_loop(&shared, &mut *read, &clock))
        };
        let branches = {
            let (shared, clock) = (Arc::clone(&shared), RealClock { start, stop: Arc::clone(&stop) });
            std::thread::spawn(move || branch_loop(&shared, &mut *git, &clock))
        };
        TeamLive { shared, stop, threads: vec![herdr, branches] }
    }

    /// Follow a reloaded record; the next reads use the new team.
    pub fn set_team(&self, team: Vec<TeamMember>) {
        if let Ok(mut inner) = self.shared.inner.lock() {
            inner.team = team;
        }
    }

    /// `Some(pane folders)` while the unix socket link already has the
    /// states: skip the CLI read and look up branches for those folders.
    pub fn set_socket(&self, cwds: Option<HashMap<String, String>>) {
        if let Ok(mut socket) = self.shared.socket.lock() {
            *socket = cwds;
        }
    }

    /// Keep reading Herdr for panes outside the team (alerts on working
    /// attempts' panes).
    pub fn set_extra(&self, extra: bool) {
        self.shared.extra.store(extra, Ordering::SeqCst);
    }

    pub fn state(&self) -> Live {
        self.shared.state()
    }

    /// Moves whenever the published state changes, so the view can redraw
    /// fresh live data without waiting for its next tick.
    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::SeqCst)
    }

    /// Stop both threads and wait for them (tests).
    #[cfg(test)]
    fn stop_and_join(mut self) -> bool {
        self.stop.stop();
        let mut clean = true;
        for t in self.threads.drain(..) {
            clean &= t.join().is_ok();
        }
        clean
    }
}

impl Drop for TeamLive {
    fn drop(&mut self) {
        // Signal and detach: a thread inside a call exits once the call
        // returns or times out, so quitting never waits on Herdr or git.
        self.stop.stop();
        self.threads.clear();
    }
}

// ── subprocesses ────────────────────────────────────────────────────

/// A child started for one bounded call, together with every process it
/// starts in turn. `git` on Windows is often Git for Windows' launcher,
/// which runs the real git as its own child; killing only the launcher
/// would leave that git running. [`Tree::kill`] ends them all.
///
/// On Windows the child starts suspended, joins a job object, and only
/// then runs, so everything it starts is in the job too. If the job cannot
/// be set up, the child runs without one and a kill reaches it alone.
pub(crate) struct Tree {
    pub(crate) child: Child,
    #[cfg(windows)]
    job: Option<job::Job>,
}

/// Tests only: a forked child shares the parent's open files, flock'd
/// lease files too, until it execs. On the tests' fake clock that window
/// looks like seconds and costs a lease holder its renewals, so lease steps
/// hold a read guard while their file is open and spawns a write guard.
#[cfg(test)]
static SPAWN_FENCE: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[cfg(test)]
pub(crate) fn fence_read() -> std::sync::RwLockReadGuard<'static, ()> {
    SPAWN_FENCE.read().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) fn fence_write() -> std::sync::RwLockWriteGuard<'static, ()> {
    SPAWN_FENCE.write().unwrap_or_else(|e| e.into_inner())
}

impl Tree {
    #[cfg(not(windows))]
    pub(crate) fn spawn(cmd: &mut Command) -> std::io::Result<Tree> {
        // `spawn` returns once the child has exec'd, closing what it inherited.
        #[cfg(test)]
        let _fence = fence_write();
        Ok(Tree { child: cmd.spawn()? })
    }

    #[cfg(windows)]
    pub(crate) fn spawn(cmd: &mut Command) -> std::io::Result<Tree> {
        #[cfg(test)]
        let _fence = fence_write();
        let (child, job) = job::spawn(cmd)?;
        Ok(Tree { child, job })
    }

    /// Kill the child and everything it started, then reap the child.
    pub(crate) fn kill(&mut self) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(windows)]
mod job {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    // Resume every thread of one process. ntdll exports it without
    // documenting it, so windows-sys has no binding. std keeps the new
    // process's thread handle to itself before Rust 1.100, and finding the
    // thread by id means walking every thread on the machine: about 50 ms of
    // processor time for each call.
    #[link(name = "ntdll")]
    extern "system" {
        fn NtResumeProcess(process: HANDLE) -> i32;
    }

    /// A job object whose processes all die when its last handle closes
    /// (so also if dagr itself dies mid-call).
    pub(super) struct Job(HANDLE);

    // The handle is owned by this value alone; the kernel object may be
    // used from any thread.
    unsafe impl Send for Job {}

    impl Job {
        fn new() -> Option<Job> {
            let h = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if h.is_null() {
                return None;
            }
            let job = Job(h);
            job.limit(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE).then_some(job)
        }

        fn limit(&self, flags: JOB_OBJECT_LIMIT) -> bool {
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = flags;
            let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
            let info = &info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const core::ffi::c_void;
            unsafe { SetInformationJobObject(self.0, JobObjectExtendedLimitInformation, info, size) != 0 }
        }

        #[cfg(test)]
        pub(super) fn holds(&self, child: &Child) -> bool {
            self.holds_handle(child.as_raw_handle() as HANDLE)
        }

        #[cfg(test)]
        pub(super) fn holds_handle(&self, process: HANDLE) -> bool {
            let mut inside = 0;
            let asked = unsafe { windows_sys::Win32::System::JobObjects::IsProcessInJob(process, self.0, &mut inside) };
            asked != 0 && inside != 0
        }

        pub(super) fn terminate(&self) {
            unsafe { TerminateJobObject(self.0, 1) };
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // Only a timed-out call kills: a call that ended on its own
            // leaves whatever it started on purpose alone.
            self.limit(0);
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Start `cmd` suspended, put it in a fresh job, then let it run. Any
    /// step of the job failing leaves the child running without one.
    pub(super) fn spawn(cmd: &mut Command) -> std::io::Result<(Child, Option<Job>)> {
        let Some(job) = Job::new() else { return Ok((cmd.spawn()?, None)) };
        // This replaces any creation flags: std cannot read them back, and
        // no bounded call sets one.
        cmd.creation_flags(CREATE_SUSPENDED);
        let mut child = cmd.spawn()?;
        let process = child.as_raw_handle() as HANDLE;
        let joined = unsafe { AssignProcessToJobObject(job.0, process) } != 0;
        // a negative status: it is still suspended and cannot be let run
        if unsafe { NtResumeProcess(process) } < 0 {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::other("cannot resume the child process"));
        }
        Ok((child, joined.then_some(job)))
    }
}

/// Run `cmd` with no stdin and no stderr, and return its stdout if it exits
/// successfully within `timeout`; otherwise kill it (and every process it
/// started) and return `None`.
pub fn run_bounded(mut cmd: Command, timeout: Duration) -> Option<Vec<u8>> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    collect_bounded(Tree::spawn(&mut cmd).ok()?, timeout)
}

/// The rest of [`run_bounded`] once `tree` is running. Stdout is drained
/// on a helper thread so a large listing cannot fill the pipe and stall
/// the child; that thread is never joined, so a grandchild holding the
/// pipe open cannot wedge the caller.
pub(crate) fn collect_bounded(mut tree: Tree, timeout: Duration) -> Option<Vec<u8>> {
    let start = Instant::now();
    let Some(mut pipe) = tree.child.stdout.take() else {
        tree.kill();
        return None;
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read_capped(&mut pipe, STDOUT_CAP).ok());
    });
    loop {
        match tree.child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                // The child has exited: its output is already in the pipe.
                let left = timeout.saturating_sub(start.elapsed()).max(Duration::from_millis(10));
                return rx.recv_timeout(left).ok().flatten();
            }
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                tree.kill();
                return None;
            }
        }
    }
}

/// Read `reader` to its end, keeping at most `cap` bytes. The rest is read
/// and discarded, so a writer on the other end of a pipe never blocks.
pub fn read_capped(reader: &mut impl std::io::Read, cap: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut buf = Vec::new();
    reader.by_ref().take(cap).read_to_end(&mut buf)?;
    std::io::copy(reader, &mut std::io::sink())?;
    Ok(buf)
}

/// The arguments that point `herdr` at a session: `--session NAME` when
/// one was named; none inside a Herdr pane (the CLI reaches the pane's own
/// session); `None` outside Herdr, where there is nothing to read.
pub fn herdr_scope(session: Option<&str>, env: impl Fn(&str) -> Option<String>) -> Option<Vec<String>> {
    if let Some(name) = session.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(vec!["--session".into(), name.into()]);
    }
    let inside = env("HERDR_SOCKET_PATH").is_some_and(|v| !v.is_empty())
        || env("HERDR_ENV").as_deref() == Some("1");
    inside.then(Vec::new)
}

/// The full argv after the binary for one listing.
pub fn herdr_list_args(scope: &[String]) -> Vec<String> {
    let mut args = scope.to_vec();
    args.extend(["agent".to_string(), "list".to_string()]);
    args
}

/// Run `herdr [scope] agent list` once, bounded by [`HERDR_TIMEOUT`].
pub fn herdr_agents(bin: &OsString, scope: &[String]) -> Option<Agents> {
    let mut cmd = Command::new(bin);
    cmd.args(herdr_list_args(scope));
    parse_agent_list(&run_bounded(cmd, HERDR_TIMEOUT)?)
}

/// Turn `git rev-parse --abbrev-ref HEAD` output (and, for a detached
/// HEAD, the short sha) into what the team line shows.
pub fn branch_label(abbrev: &str, short: impl FnOnce() -> Option<String>) -> Option<String> {
    match abbrev.trim() {
        "" => None,
        "HEAD" => Some(format!("detached {}", short()?.trim())),
        name => Some(name.to_string()),
    }
}

/// The folder's branch, `detached <sha>`, or `None` when it is not a git
/// checkout (or git is missing or slow).
pub fn git_branch(folder: &str) -> Option<String> {
    let git = |args: &[&str]| -> Option<String> {
        let mut cmd = Command::new("git");
        cmd.args(["--no-optional-locks", "-C", folder]).args(args);
        let out = run_bounded(cmd, GIT_TIMEOUT)?;
        Some(String::from_utf8_lossy(&out).into_owned())
    };
    let abbrev = git(&["rev-parse", "--abbrev-ref", "HEAD"])?;
    branch_label(&abbrev, || git(&["rev-parse", "--short", "HEAD"]))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn doc(v: serde_json::Value) -> Doc {
        serde_json::from_value(v).expect("test doc parses")
    }

    /// The reference renderer's team sample: a lead coordinating, a writer
    /// with a working attempt, and a verifier with only a task.
    pub(crate) fn team_doc() -> serde_json::Value {
        serde_json::json!({
            "dagr": 3,
            "run": {"id": "sample", "title": "Acceptance overview"},
            "tasks": [
                {"id": "setup", "title": "Prepare the environment", "state": "done", "deps": []},
                {"id": "build", "title": "Implement the change", "state": "working", "deps": ["setup"],
                 "attempts": [{"id": "build-1", "actor": "Writer", "state": "working"}]},
                {"id": "review", "title": "Review the diff", "state": "queued", "deps": ["build"]},
                {"id": "verify", "title": "Verify the result", "state": "queued", "deps": ["review"],
                 "description": "Check the change end to end."}
            ],
            "team": [
                {"role": "Lead", "agent": "pl-lead", "pane": "w1:p1", "goal": "Ship the change.",
                 "doing": "Coordinating"},
                {"role": "Writer", "agent": "pl-writer", "pane": "w1:p2", "doing": "Implementing the change",
                 "goal": "Build the change.", "worktree": "F:/work/writer", "branch": "claude/writer"},
                {"role": "Verifier", "task": "verify"}
            ]
        })
    }

    pub(crate) fn agents(states: &[(&str, &str)]) -> Agents {
        states
            .iter()
            .map(|(pane, st)| {
                ((*pane).to_string(), Seen { status: (*st).to_string(), cwd: Some(format!("F:/cwd/{pane}")) })
            })
            .collect()
    }

    fn live(states: &[(&str, &str)]) -> Live {
        Live { agents: Some(agents(states)), ..Live::default() }
    }

    fn member<'a>(v: &'a TeamView, role: &str) -> &'a MemberView {
        v.members.iter().find(|m| m.role == role).expect("member")
    }

    #[test]
    fn agent_list_parses_good_output_and_rejects_errors_and_garbage() {
        // Shape captured from `herdr --session … agent list` (Herdr 0.9.5).
        let good = br#"{"id":"cli:agent:list","result":{"agents":[
            {"agent":"codex","agent_status":"idle","cwd":"F:\\work\\a","name":"pl-lead","pane_id":"w2:p2"},
            {"agent_status":"working","pane_id":"w2:p4"},
            {"agent_status":"working","name":"no pane"},
            "noise"],"type":"agent_list"}}"#;
        let a = parse_agent_list(good).expect("good listing parses");
        assert_eq!(a.len(), 2, "entries without a pane id are skipped");
        assert_eq!(a["w2:p2"], Seen { status: "idle".into(), cwd: Some("F:\\work\\a".into()) });
        assert_eq!(a["w2:p4"], Seen { status: "working".into(), cwd: None });
        assert_eq!(parse_agent_list(br#"{"result":{"agents":[]}}"#), Some(HashMap::new()));
        for bad in [
            &br#"{"error":{"code":"server_not_running","message":"no server"}}"#[..],
            br#"{"error":{"code":"x"},"result":{"agents":[]}}"#,
            b"{",
            b"",
            b"not json at all",
            br#"{"result":{"agents":{}}}"#,
            br#"[1,2]"#,
        ] {
            assert_eq!(parse_agent_list(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn herdr_scope_comes_from_the_option_or_the_pane() {
        let none = |_: &str| None;
        assert_eq!(herdr_scope(None, none), None, "outside Herdr there is nothing to read");
        assert_eq!(herdr_scope(Some(" "), none), None);
        assert_eq!(
            herdr_scope(Some("projectloop-278-live"), none),
            Some(vec!["--session".to_string(), "projectloop-278-live".to_string()])
        );
        let socket = |k: &str| (k == "HERDR_SOCKET_PATH").then(|| "s".to_string());
        assert_eq!(herdr_scope(None, socket), Some(Vec::new()));
        let flag = |k: &str| (k == "HERDR_ENV").then(|| "1".to_string());
        assert_eq!(herdr_scope(None, flag), Some(Vec::new()));
        let empty = |k: &str| (k == "HERDR_SOCKET_PATH").then(String::new);
        assert_eq!(herdr_scope(None, empty), None);
        assert_eq!(
            herdr_list_args(&["--session".into(), "named".into()]),
            ["--session", "named", "agent", "list"]
        );
        assert_eq!(herdr_list_args(&[]), ["agent", "list"]);
    }

    #[test]
    fn branch_label_names_the_branch_or_the_detached_sha() {
        assert_eq!(branch_label("claude/a\n", || panic!("not asked")), Some("claude/a".into()));
        assert_eq!(branch_label("HEAD\n", || Some("9c3fe3a\n".into())), Some("detached 9c3fe3a".into()));
        assert_eq!(branch_label("HEAD", || None), None);
        assert_eq!(branch_label("  ", || None), None);
        assert_eq!(git_branch("Z:/definitely/not/a/checkout/dagr-test"), None);
    }

    #[test]
    fn full_view_for_active_members_and_one_line_for_idle() {
        let d = doc(team_doc());
        let mut l = live(&[("w1:p1", "working"), ("w1:p2", "working")]);
        l.branches.insert("F:/cwd/w1:p1".into(), Some("main".into()));
        let v = view(&d, &l).unwrap();
        assert_eq!(
            member(&v, "Lead"),
            &MemberView {
                role: "Lead".into(),
                agent: "pl-lead".into(),
                state: "working",
                active: true,
                work: "Coordinating".into(),
                on: Vec::new(),
                flag: None,
                goal: Some("Ship the change.".into()),
                place: Some("F:/cwd/w1:p1 · main".into()),
                pr: None,
            }
        );
        let w = member(&v, "Writer");
        assert_eq!((w.state, w.active, w.on.as_slice()), ("working", true, &["build".to_string()][..]));
        assert_eq!(w.place.as_deref(), Some("F:/work/writer · claude/writer"), "the record wins over Herdr");
        let verifier = member(&v, "Verifier");
        assert_eq!((verifier.state, verifier.active, verifier.on.len()), ("idle", false, 0));
        assert_eq!(verifier.work, "Check the change end to end.", "the task's description");
        assert!(!v.record_only);

        // Without Herdr the record alone decides.
        let v = view(&d, &Live::default()).unwrap();
        assert_eq!((member(&v, "Lead").state, member(&v, "Lead").active), ("idle", false));
        assert_eq!(member(&v, "Lead").work, "Coordinating");
        assert_eq!((member(&v, "Writer").state, member(&v, "Writer").active), ("working", true));
        assert!(v.members.iter().all(|m| m.flag.is_none()));

        let mut raw = team_doc();
        raw["team"][2]["doing"] = serde_json::json!("Waiting for review");
        assert_eq!(member(&view(&doc(raw.clone()), &Live::default()).unwrap(), "Verifier").work, "Waiting for review");
        raw["team"][2]["doing"] = serde_json::Value::Null;
        raw["tasks"][3]["description"] = serde_json::Value::Null;
        assert_eq!(member(&view(&doc(raw.clone()), &Live::default()).unwrap(), "Verifier").work, "Verify the result");
        raw["team"][2]["task"] = serde_json::json!("nope");
        assert_eq!(member(&view(&doc(raw), &Live::default()).unwrap(), "Verifier").work, "nope");

        let blocked = view(&d, &live(&[("w1:p1", "blocked")])).unwrap();
        assert_eq!((member(&blocked, "Lead").state, member(&blocked, "Lead").active), ("blocked", true));
        let odd = view(&d, &live(&[("w1:p1", "dancing")])).unwrap();
        assert_eq!((member(&odd, "Lead").state, member(&odd, "Lead").active), ("unknown", false));
    }

    #[test]
    fn records_without_a_team_have_no_view_and_start_nothing() {
        let mut raw = team_doc();
        for bad in [
            serde_json::Value::Null,
            serde_json::json!("team"),
            serde_json::json!([null, {"agent": "no role"}, {"role": "  "}]),
            serde_json::json!([]),
            serde_json::json!({}),
        ] {
            raw["team"] = bad.clone();
            let d = doc(raw.clone());
            assert_eq!(view(&d, &live(&[("w1:p1", "working")])), None, "{bad}");
            assert!(!needs_live(&members(&d)), "{bad}");
        }
        raw.as_object_mut().unwrap().remove("team");
        assert_eq!(view(&doc(raw), &Live::default()), None);
        // Live threads only for panes or a folder without a branch.
        let roles_only = doc(serde_json::json!({"team": [{"role": "Lead"}, {"role": "Writer", "branch": "b"}]}));
        assert!(!needs_live(&members(&roles_only)));
        let folder = doc(serde_json::json!({"team": [{"role": "Writer", "worktree": "/w"}]}));
        assert!(needs_live(&members(&folder)));
        assert!(needs_live(&members(&doc(team_doc()))));
    }

    #[test]
    fn mismatch_flags_both_ways() {
        let d = doc(team_doc());
        let v = view(&d, &live(&[("w1:p1", "idle"), ("w1:p2", "idle")])).unwrap();
        assert_eq!(member(&v, "Writer").flag, Some(FLAG_RECORD_WORKING));
        assert_eq!((member(&v, "Writer").state, member(&v, "Writer").active), ("idle", true));
        assert_eq!(member(&v, "Lead").flag, None);
        let v = view(&d, &live(&[("w1:p2", "done")])).unwrap();
        assert_eq!((member(&v, "Writer").state, member(&v, "Writer").flag), ("done", Some(FLAG_RECORD_WORKING)));
        // A member whose pane is not in the listing has no live basis: no flag.
        assert_eq!(member(&v, "Lead").flag, None);

        // Herdr says working, the record has nothing for the member.
        let mut raw = team_doc();
        raw["team"][2]["pane"] = serde_json::json!("w1:p3");
        let v = view(&doc(raw), &live(&[("w1:p3", "working")])).unwrap();
        assert_eq!(member(&v, "Verifier").flag, Some(FLAG_NOT_IN_RECORD));
        assert!(member(&v, "Verifier").active);

        // A busy task with no busy attempt belongs to its owner; matching
        // uses the agent name too, in any case.
        let mut raw = team_doc();
        raw["tasks"][1]["attempts"] = serde_json::json!([]);
        raw["tasks"][1]["owner"] = serde_json::json!("PL-LEAD");
        let v = view(&doc(raw), &live(&[("w1:p1", "working"), ("w1:p2", "done")])).unwrap();
        assert_eq!(member(&v, "Lead").flag, None);
        assert_eq!(member(&v, "Writer").flag, None);
        assert_eq!(member(&v, "Writer").state, "done");

        // Review counts as busy but only "working" can be contradicted.
        let mut raw = team_doc();
        raw["tasks"][1]["state"] = serde_json::json!("review");
        raw["tasks"][1]["attempts"] = serde_json::json!([]);
        raw["tasks"][1]["owner"] = serde_json::json!("Writer");
        let d = doc(raw);
        assert_eq!(recorded(&d, &members(&d)[1]), Some("review"));
        let v = view(&d, &live(&[("w1:p2", "idle")])).unwrap();
        assert_eq!((member(&v, "Writer").flag, member(&v, "Writer").active), (None, true));
        assert_eq!(member(&view(&d, &Live::default()).unwrap(), "Writer").state, "working");
    }

    #[test]
    fn orchestrator_is_never_flagged_as_missing_from_the_record() {
        let all = live(&[("w1:p1", "working"), ("w1:p2", "working"), ("w1:p3", "working")]);
        let flagged = |raw: &serde_json::Value| -> Vec<(String, bool)> {
            view(&doc(raw.clone()), &all)
                .unwrap()
                .members
                .iter()
                .map(|m| (m.role.clone(), m.flag == Some(FLAG_NOT_IN_RECORD)))
                .collect()
        };
        let expect = |pairs: &[(&str, bool)]| -> Vec<(String, bool)> {
            pairs.iter().map(|(r, f)| ((*r).to_string(), *f)).collect()
        };
        // Without run.orchestrator the Lead is found by its role, as a
        // whole word in any case.
        let mut raw = team_doc();
        raw["team"][2]["pane"] = serde_json::json!("w1:p3");
        assert_eq!(flagged(&raw), expect(&[("Lead", false), ("Writer", false), ("Verifier", true)]));
        raw["team"][0]["role"] = serde_json::json!("team LEAD");
        assert_eq!(flagged(&raw), expect(&[("team LEAD", false), ("Writer", false), ("Verifier", true)]));
        for not_a_word in ["Leader", "lead_dev", "mislead"] {
            raw["team"][0]["role"] = serde_json::json!(not_a_word);
            assert_eq!(flagged(&raw)[0], (not_a_word.to_string(), true), "{not_a_word}");
        }
        raw["team"][0]["role"] = serde_json::json!("Tech-Lead");
        assert_eq!(flagged(&raw)[0], ("Tech-Lead".to_string(), false));
        // run.orchestrator's pane wins over the role: here the Writer
        // coordinates and the Lead is flagged.
        let mut raw = team_doc();
        raw["tasks"][1]["attempts"] = serde_json::json!([]);
        raw["team"][2]["pane"] = serde_json::json!("w1:p3");
        raw["run"]["orchestrator"] = serde_json::json!({"pane": " w1:p2 "});
        assert_eq!(flagged(&raw), expect(&[("Lead", true), ("Writer", false), ("Verifier", true)]));
        // A locator without a usable pane falls back to the role.
        for locator in [serde_json::json!({"agent": "pl-lead"}), serde_json::json!({"pane": " "}), serde_json::Value::Null] {
            raw["run"]["orchestrator"] = locator.clone();
            assert_eq!(
                flagged(&raw),
                expect(&[("Lead", false), ("Writer", true), ("Verifier", true)]),
                "{locator}"
            );
        }
    }

    #[test]
    fn the_lead_still_gets_record_says_working() {
        for orchestrator in [serde_json::Value::Null, serde_json::json!({"pane": "w1:p1"})] {
            let mut raw = team_doc();
            raw["tasks"][2]["attempts"] = serde_json::json!([{"id": "review-1", "actor": "Lead", "state": "working"}]);
            raw["run"]["orchestrator"] = orchestrator;
            let v = view(&doc(raw), &live(&[("w1:p1", "idle"), ("w1:p2", "working")])).unwrap();
            assert_eq!(member(&v, "Lead").flag, Some(FLAG_RECORD_WORKING));
        }
    }

    #[test]
    fn record_only_needs_a_member_with_a_pane() {
        let failed = Live { record_only: true, ..Live::default() };
        assert!(view(&doc(team_doc()), &failed).unwrap().record_only);
        let no_panes = doc(serde_json::json!({"team": [{"role": "Lead"}]}));
        assert!(!view(&no_panes, &failed).unwrap().record_only);
    }

    // ── the poller on a fake clock ──────────────────────────────────

    /// A clock whose time moves only when the code under test waits or a
    /// fake call takes time. It stops the loop after `limit` waits.
    struct FakeClock {
        now: Arc<Mutex<Duration>>,
        waits: Mutex<Vec<Duration>>,
        limit: usize,
    }

    impl Clock for FakeClock {
        fn now(&self) -> Duration {
            *self.now.lock().unwrap()
        }
        fn wait(&self, d: Duration) -> bool {
            *self.now.lock().unwrap() += d;
            let mut waits = self.waits.lock().unwrap();
            waits.push(d);
            waits.len() < self.limit
        }
    }

    fn team_of(raw: serde_json::Value) -> Vec<TeamMember> {
        members(&doc(raw))
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn herdr_is_read_every_period_from_the_start_of_each_read() {
        // Worst case from a Herdr change to the screen: the wait for the
        // next read, the read itself, and the view's wake slice.
        assert!(LIVE_PERIOD + HERDR_TIMEOUT + WAKE_SLICE < Duration::from_secs(1));
        for (call, expected) in [(ms(35), ms(365)), (ms(100), ms(300)), (HERDR_TIMEOUT, ms(50))] {
            let now = Arc::new(Mutex::new(Duration::ZERO));
            let clock = FakeClock { now: Arc::clone(&now), waits: Mutex::new(Vec::new()), limit: 3 };
            let shared = Shared::with_team(team_of(team_doc()));
            let reads = Mutex::new(Vec::new());
            let mut read = || {
                reads.lock().unwrap().push(*now.lock().unwrap());
                *now.lock().unwrap() += call;
                Some(agents(&[("w1:p1", "working")]))
            };
            herdr_loop(&shared, &mut read, &clock);
            assert_eq!(*clock.waits.lock().unwrap(), vec![expected; 3], "call {call:?}");
            let gap = LIVE_PERIOD.max(call);
            assert_eq!(*reads.lock().unwrap(), vec![Duration::ZERO, gap, gap * 2], "call {call:?}");
        }
    }

    #[test]
    fn one_failed_read_keeps_the_last_good_states_and_two_fall_back() {
        let good = agents(&[("w1:p1", "working")]);
        let later = agents(&[("w1:p1", "blocked")]);
        let mut reads = vec![Some(good.clone()), None, None, Some(later.clone()), None].into_iter();
        let shared = Shared::with_team(team_of(team_doc()));
        let mut seen = Vec::new();
        let mut generations = Vec::new();
        for _ in 0..5 {
            shared.read_herdr(&mut || reads.next().unwrap());
            let s = shared.state();
            seen.push((s.agents, s.record_only));
            generations.push(shared.generation.load(Ordering::SeqCst));
        }
        assert_eq!(
            seen,
            vec![
                (Some(good.clone()), false),
                (Some(good), false),
                (None, true),
                (Some(later.clone()), false),
                (Some(later), false),
            ]
        );
        // The generation moves only when the drawn state changes.
        assert_eq!(generations, vec![1, 1, 2, 3, 3]);

        // No member with a pane: Herdr is never asked and nothing is
        // "record only".
        let shared = Shared::with_team(team_of(serde_json::json!({"team": [{"role": "Lead", "worktree": "/w"}]})));
        shared.read_herdr(&mut || panic!("no pane, no read"));
        assert!(!shared.state().record_only);
        assert_eq!(shared.state().branches.keys().collect::<Vec<_>>(), vec!["/w"]);

        // Paused (the unix socket link has the states): no CLI read, no
        // fallback note, and the last good read survives the pause.
        let shared = Shared::with_team(team_of(team_doc()));
        shared.read_herdr(&mut || Some(agents(&[("w1:p1", "idle")])));
        *shared.socket.lock().unwrap() = Some(HashMap::new());
        shared.read_herdr(&mut || panic!("paused, no read"));
        assert_eq!((shared.state().agents, shared.state().record_only), (None, false));
        *shared.socket.lock().unwrap() = None;
        shared.read_herdr(&mut || None);
        assert_eq!(shared.state().agents, Some(agents(&[("w1:p1", "idle")])));
    }

    #[test]
    fn branch_falls_back_to_git_and_is_cached() {
        let shared = Shared::with_team(team_of(team_doc()));
        let mut calls = Vec::new();
        let mut answers = vec![Some("claude/a".to_string()), Some("claude/b".to_string())].into_iter();
        let mut git = |folder: &str| {
            calls.push(folder.to_string());
            answers.next().unwrap()
        };
        shared.read_herdr(&mut || Some(agents(&[("w1:p1", "working")])));
        for (now, expected) in [(0, "claude/a"), (5, "claude/a"), (11, "claude/b")] {
            shared.read_branches(&mut git, Duration::from_secs(now));
            let branches = shared.state().branches;
            assert_eq!(branches.len(), 1, "only the Lead lacks a branch: {branches:?}");
            assert_eq!(branches["F:/cwd/w1:p1"].as_deref(), Some(expected), "at {now}s");
        }
        assert_eq!(calls, vec!["F:/cwd/w1:p1", "F:/cwd/w1:p1"]);
    }

    /// While the unix socket link is connected there is no CLI read, yet
    /// the folder the link reports for a pane still gets its branch.
    #[test]
    fn socket_folders_reach_the_branch_lookup() {
        let d = doc(team_doc());
        let team = members(&d);
        let shared = Shared::with_team(team.clone());
        let cwds: HashMap<String, String> = [("w1:p1".to_string(), "/work/lead".to_string())].into();
        *shared.socket.lock().unwrap() = Some(cwds.clone());
        shared.read_herdr(&mut || panic!("the socket link has the states"));
        let mut asked = Vec::new();
        shared.read_branches(
            &mut |f| {
                asked.push(f.to_string());
                Some("main".into())
            },
            Duration::ZERO,
        );
        assert_eq!(asked, vec!["/work/lead"], "only the Lead lacks a branch");
        let hints = crate::herdr::Hints {
            connected: true,
            pane_status: [("w1:p1".to_string(), "working".to_string())].into(),
            pane_cwd: cwds,
        };
        let live = from_socket(&team, &hints, shared.state());
        assert_eq!(member(&view(&d, &live).unwrap(), "Lead").place.as_deref(), Some("/work/lead · main"));
        // A pane the link reports no folder for has no place, as before.
        let bare = crate::herdr::Hints { pane_cwd: HashMap::new(), ..hints };
        let live = from_socket(&team, &bare, Live::default());
        assert_eq!(member(&view(&d, &live).unwrap(), "Lead").place, None);
    }

    /// The whole unix path without a socket: a snapshot's pane folder goes
    /// through the link's hints to git and back to the team line.
    #[cfg(unix)]
    #[test]
    fn on_unix_the_socket_snapshot_folder_gets_a_branch() {
        let (status, cwd) = crate::herdr::parse_snapshot(
            r#"{"id":"dagr-snap","result":{"snapshot":{"panes":[
                {"pane_id":"w1:p1","agent_status":"working","cwd":"/home/u/lead"},
                {"pane_id":"w1:p2","agent_status":"idle","cwd":null}]}}}"#,
        )
        .expect("snapshot parses");
        let hints = crate::herdr::Hints { connected: true, pane_status: status, pane_cwd: cwd };
        let d = doc(team_doc());
        let team = members(&d);
        let shared = Shared::with_team(team.clone());
        *shared.socket.lock().unwrap() = Some(hints.pane_cwd.clone());
        shared.read_herdr(&mut || panic!("the socket link has the states"));
        shared.read_branches(&mut |f| (f == "/home/u/lead").then(|| "claude/lead".to_string()), Duration::ZERO);
        let v = view(&d, &from_socket(&team, &hints, shared.state())).unwrap();
        assert_eq!(member(&v, "Lead").place.as_deref(), Some("/home/u/lead · claude/lead"));
        assert_eq!(member(&v, "Lead").state, "working");
    }

    #[test]
    fn herdr_states_are_published_before_a_slow_branch_read() {
        let shared = Shared::with_team(team_of(team_doc()));
        shared.read_herdr(&mut || Some(agents(&[("w1:p1", "working")])));
        let before = shared.state();
        assert_eq!(before.agents.as_ref().unwrap()["w1:p1"].status, "working");
        assert_eq!(before.branches.get("F:/cwd/w1:p1"), Some(&None));
        let mut seen = None;
        shared.read_branches(
            &mut |_| {
                seen = Some(shared.state());
                Some("main".into())
            },
            Duration::ZERO,
        );
        assert_eq!(seen, Some(before), "git ran without the lock held");
        assert_eq!(shared.state().branches["F:/cwd/w1:p1"].as_deref(), Some("main"));
    }

    // ── real threads: a blocked git never delays Herdr ──────────────

    #[test]
    fn blocked_git_never_delays_herdr_reads_or_their_publication() {
        let start = Instant::now();
        let change_at = ms(1000);
        let reads = Arc::new(Mutex::new(Vec::<Duration>::new()));
        let (release_git, gate) = std::sync::mpsc::channel::<()>();
        let git_started = Arc::new(Mutex::new(None::<Duration>));
        let read: HerdrRead = {
            let reads = Arc::clone(&reads);
            Box::new(move || {
                let t = start.elapsed();
                reads.lock().unwrap().push(t);
                Some(agents(&[("w1:p1", if t >= change_at { "blocked" } else { "idle" })]))
            })
        };
        let git: GitRead = {
            let git_started = Arc::clone(&git_started);
            Box::new(move |_| {
                git_started.lock().unwrap().get_or_insert(start.elapsed());
                // A git call that blocks until the test releases it.
                let _ = gate.recv_timeout(Duration::from_secs(10));
                Some("main".into())
            })
        };
        let live = TeamLive::start_with(team_of(team_doc()), read, git);
        let bound = LIVE_PERIOD + HERDR_TIMEOUT + WAKE_SLICE;
        let mut shown_at = None;
        while start.elapsed() < ms(4000) {
            let state = live.state();
            if state.agents.as_ref().and_then(|a| a.get("w1:p1")).is_some_and(|s| s.status == "blocked") {
                shown_at = Some(start.elapsed());
                break;
            }
            std::thread::sleep(ms(10));
        }
        let git_blocked_since = git_started.lock().unwrap().expect("git was asked for the Lead's folder");
        let shown_at = shown_at.expect("the Herdr change was published while git was blocked");
        assert!(
            shown_at.saturating_sub(change_at) <= bound + ms(250),
            "published {shown_at:?} for a change at {change_at:?}"
        );
        // Herdr kept its cadence through the blocked git call.
        let during: Vec<Duration> =
            reads.lock().unwrap().iter().copied().filter(|t| *t >= git_blocked_since).collect();
        assert!(during.len() >= 2, "reads while git was blocked: {during:?}");
        for pair in during.windows(2) {
            let gap = pair[1] - pair[0];
            // 0.4 s apart; the upper margin absorbs a loaded CI runner.
            assert!(gap >= ms(350) && gap <= ms(1000), "gap {gap:?} in {during:?}");
        }
        let _ = release_git.send(());
        assert!(live.stop_and_join(), "both threads stop cleanly");
    }

    #[test]
    fn child_stdout_is_capped_and_the_rest_drained() {
        let big = vec![b'x'; (2 * STDOUT_CAP) as usize + 7];
        let mut reader = std::io::Cursor::new(big);
        let kept = read_capped(&mut reader, STDOUT_CAP).unwrap();
        assert_eq!(kept.len() as u64, STDOUT_CAP, "only the cap is kept");
        assert_eq!(reader.position(), 2 * STDOUT_CAP + 7, "the rest was read, not left in the pipe");
        let mut small = std::io::Cursor::new(b"{\"result\":{}}".to_vec());
        assert_eq!(read_capped(&mut small, STDOUT_CAP).unwrap(), b"{\"result\":{}}");
        // A capped (cut) listing is not valid JSON: it reads as a failed read.
        let mut listing = br#"{"result":{"agents":[{"pane_id":"w1:p1","agent_status":"idle"}]}}"#.to_vec();
        listing.truncate(20);
        assert_eq!(parse_agent_list(&listing), None);
    }

    #[test]
    fn a_slow_command_is_killed_at_the_timeout() {
        let cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", "ping -n 4 127.0.0.1 >NUL"]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", "sleep 3"]);
            c
        };
        let start = Instant::now();
        assert_eq!(run_bounded(cmd, HERDR_TIMEOUT), None);
        assert!(start.elapsed() < ms(1500), "returned after {:?}", start.elapsed());
        assert_eq!(run_bounded(Command::new("dagr-test-no-such-binary"), HERDR_TIMEOUT), None);
    }

    /// A launcher like Git for Windows' `cmd\git.exe`: `cmd` starts `ping`
    /// as its own child and waits for it. A timed-out call must end both.
    #[cfg(windows)]
    #[test]
    fn a_timed_out_launcher_leaves_no_process_behind() {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "ping -n 30 127.0.0.1 >NUL"]);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        let tree = Tree::spawn(&mut cmd).expect("cmd starts");
        let kids = tree_watch::children_of(&tree.child, "ping.exe", ms(3000));
        assert!(kids.has("ping.exe"), "the launcher started ping: {:?}", kids.pids());
        let start = Instant::now();
        assert_eq!(collect_bounded(tree, ms(300)), None, "the call timed out");
        assert!(start.elapsed() < ms(2000), "returned after {:?}", start.elapsed());
        assert_eq!(kids.survivors(ms(2000)), Vec::<u32>::new(), "no child of the launcher survives");
    }

    /// The child runs only once it is in the job, so what it starts is in
    /// the job too, and it does run.
    #[cfg(windows)]
    #[test]
    fn a_child_and_what_it_starts_run_inside_the_job() {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "ping -n 30 127.0.0.1 >NUL"]);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut tree = Tree::spawn(&mut cmd).expect("cmd starts");
        let kids = tree_watch::children_of(&tree.child, "ping.exe", ms(3000));
        assert!(kids.has("ping.exe"), "the launcher ran and started ping: {:?}", kids.pids());
        let job = tree.job.as_ref().expect("a job");
        assert!(job.holds(&tree.child), "the launcher is in the job");
        assert_eq!(kids.outside(job), Vec::<u32>::new(), "so is everything it started");
        tree.kill();
        assert_eq!(kids.survivors(ms(2000)), Vec::<u32>::new());
    }

    /// Watch processes a test started, through handles it holds so their
    /// ids cannot be reused under it; any still alive on drop are ended.
    #[cfg(windows)]
    pub(crate) mod tree_watch {
        use std::os::windows::io::AsRawHandle;
        use std::time::{Duration, Instant};
        use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
        };
        use windows_sys::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        };

        /// (pid, exe name, handle) per watched process.
        pub(crate) struct Watched(Vec<(u32, String, HANDLE)>);

        fn created(h: HANDLE) -> Option<u64> {
            let (mut c, mut e, mut k, mut u) =
                (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
            let ok = unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) } != 0;
            ok.then(|| (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime))
        }

        /// The children of `parent` (a live process this test started),
        /// opened by handle. Only processes created after `parent` count,
        /// so a stale parent id from an older process never matches.
        fn children_now(parent: &std::process::Child) -> Watched {
            let mut out = Watched(Vec::new());
            let Some(born) = created(parent.as_raw_handle() as HANDLE) else { return out };
            let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
            if snap == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = unsafe { Process32FirstW(snap, &mut e) } != 0;
            while more {
                if e.th32ParentProcessID == parent.id() {
                    let access = PROCESS_SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
                    let h = unsafe { OpenProcess(access, 0, e.th32ProcessID) };
                    if !h.is_null() {
                        if created(h).is_some_and(|t| t >= born) {
                            let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
                            let exe = String::from_utf16_lossy(&e.szExeFile[..len]);
                            out.0.push((e.th32ProcessID, exe, h));
                        } else {
                            unsafe { CloseHandle(h) };
                        }
                    }
                }
                more = unsafe { Process32NextW(snap, &mut e) } != 0;
            }
            unsafe { CloseHandle(snap) };
            out
        }

        /// The children of `parent`, waiting up to `limit` for one named
        /// `exe` (not just any child, such as a console host).
        pub(crate) fn children_of(parent: &std::process::Child, exe: &str, limit: Duration) -> Watched {
            let start = Instant::now();
            loop {
                let kids = children_now(parent);
                if kids.has(exe) || start.elapsed() >= limit {
                    return kids;
                }
                kids.release();
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        impl Watched {
            /// Stop watching without ending anything (an early poll).
            fn release(mut self) {
                for (_, _, h) in self.0.drain(..) {
                    unsafe { CloseHandle(h) };
                }
            }

            pub(crate) fn has(&self, exe: &str) -> bool {
                self.0.iter().any(|(_, name, _)| name.eq_ignore_ascii_case(exe))
            }

            pub(crate) fn pids(&self) -> Vec<u32> {
                self.0.iter().map(|(pid, _, _)| *pid).collect()
            }

            /// The watched processes that are not in `job`.
            pub(super) fn outside(&self, job: &super::super::job::Job) -> Vec<u32> {
                self.0.iter().filter(|(_, _, h)| !job.holds_handle(*h)).map(|(pid, _, _)| *pid).collect()
            }

            /// The watched processes still running after up to `limit`.
            pub(crate) fn survivors(&self, limit: Duration) -> Vec<u32> {
                let start = Instant::now();
                self.0
                    .iter()
                    .filter(|(_, _, h)| {
                        let left = limit.saturating_sub(start.elapsed()).as_millis() as u32;
                        (unsafe { WaitForSingleObject(*h, left) }) != WAIT_OBJECT_0
                    })
                    .map(|(pid, _, _)| *pid)
                    .collect()
            }
        }

        impl Drop for Watched {
            fn drop(&mut self) {
                for (_, _, h) in self.0.drain(..) {
                    unsafe {
                        if WaitForSingleObject(h, 0) != WAIT_OBJECT_0 {
                            TerminateProcess(h, 1);
                        }
                        CloseHandle(h);
                    }
                }
            }
        }
    }
}
