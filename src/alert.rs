//! `dagr view --alert-lead`: a read-only PM for the Lead. When a team
//! session stops without a result, goes silent, waits for input, or stays
//! out of step with the record, the view tells the orchestrator
//! (`run.orchestrator`) once per state change through the existing message
//! channel (`messages.jsonl`, then Herdr). It never messages anyone else
//! and never writes the run record.
//!
//! One view per run sends: the one holding the run's alert lease
//! ([`message::AlertLease`]). Another view waits and does nothing until the
//! lease is released or goes stale, then starts over from the journal.
//!
//! The engine here does no I/O of its own apart from journaling a batch
//! through [`message::prepare_alert`] and the lease step; the wall clock comes in as `now` and
//! delivery results come back through [`Alerts::on_result`], so tests run
//! on a fake clock with a fake Herdr and a fake transport.

use crate::contract::Doc;
use crate::message::{self, AlertItem, AlertLease, Lease, Submission, ALERT_PREFIX};
use crate::team::{self, Agents};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEFAULT_GRACE: Duration = Duration::from_secs(60);
pub const DEFAULT_SILENT: Duration = Duration::from_secs(600);
/// The first wait after a failed delivery; the second is twice that.
pub const RETRY_BACKOFF: Duration = Duration::from_secs(30);
/// From the third failed delivery on, an undelivered alert retries this often.
pub const RETRY_CAP: Duration = Duration::from_secs(300);
pub const NO_ORCHESTRATOR: &str = "alerts: no orchestrator";
/// The heading while this view does not know it holds the alert lease.
pub const LEASE_WAITING: &str = "alerts: waiting for the lease";
/// How far one view's Herdr read can trail another's: the live poll period
/// (0.4 s), a read's time limit (0.35 s) and one view tick (0.3 s), about
/// 1.05 s, doubled. A clear seen no later than this after an entry's onset
/// may be a stale read of the state before it, so it does not make that
/// entry stale.
pub const READ_LAG: Duration = Duration::from_secs(2);

/// Whether a clear seen at `cleared` ends the episode that began at `onset`.
fn clear_ends(cleared: Option<&SystemTime>, onset: SystemTime) -> bool {
    cleared.is_some_and(|c| *c > onset + READ_LAG)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// How long stopped, waiting and out-of-step must last before an alert.
    pub grace: Duration,
    /// How long a working session may show no activity before "silent".
    pub silent: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { grace: DEFAULT_GRACE, silent: DEFAULT_SILENT }
    }
}

/// The alert settings from the command line: on with `--alert-lead` or
/// `DAGR_ALERT_LEAD=1`, else `None` (nothing changes). The thresholds
/// alone are a usage error.
pub fn settings_from(
    flag: bool,
    grace: Option<u64>,
    silent: Option<u64>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Option<Settings>, String> {
    let on = flag || env("DAGR_ALERT_LEAD").is_some_and(|v| v.trim() == "1");
    if !on {
        if grace.is_some() || silent.is_some() {
            return Err("--alert-grace and --alert-silent need --alert-lead".into());
        }
        return Ok(None);
    }
    Ok(Some(Settings {
        grace: grace.map_or(DEFAULT_GRACE, Duration::from_secs),
        silent: silent.map_or(DEFAULT_SILENT, Duration::from_secs),
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Condition {
    Stopped,
    Silent,
    Waiting,
    OutOfStep,
}

impl Condition {
    /// The word in the journal key.
    pub fn word(self) -> &'static str {
        match self {
            Condition::Stopped => "stopped",
            Condition::Silent => "silent",
            Condition::Waiting => "waiting",
            Condition::OutOfStep => "out_of_step",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Condition::OutOfStep => "out of step",
            other => other.word(),
        }
    }
}

/// One watched session: a team member with a pane that is not the
/// orchestrator, or a working attempt on such a pane.
#[derive(Clone, Debug, PartialEq)]
pub struct Subject {
    pub pane: String,
    /// `Reviewer f7274e`: role and agent, or the attempt's actor.
    pub who: String,
    /// The short name the status line uses.
    pub short: String,
    pub task: Option<String>,
    pub attempt: Option<String>,
    /// The record says this session is working with no result yet.
    pub record_working: bool,
    /// The latest record activity (seconds since epoch): the attempt's
    /// `last_output_at`, its start, and its events.
    pub record_activity: Option<i64>,
    /// The Phase 3 mismatch flag on the member, if any.
    pub flag: Option<&'static str>,
}

impl Subject {
    /// `task/attempt`, `task`, or `-`.
    fn work(&self) -> String {
        match (&self.task, &self.attempt) {
            (Some(t), Some(a)) => format!("{t}/{a}"),
            (Some(t), None) => t.clone(),
            (None, Some(a)) => format!("-/{a}"),
            (None, None) => "-".into(),
        }
    }
}

/// Safe for one line of a message: no controls, no terminal escapes.
fn clean(s: &str) -> String {
    s.trim().chars().filter(|c| !c.is_control() && !crate::style::terminal_active(*c)).collect()
}

fn nonblank(v: &Option<String>) -> Option<String> {
    v.as_deref().map(clean).filter(|s| !s.is_empty())
}

fn orchestrator_pane(doc: &Doc) -> Option<String> {
    doc.run.as_ref()?.orchestrator.as_ref().and_then(|o| nonblank(&o.pane))
}

/// Panes that belong to the orchestrator: `run.orchestrator.pane`, the
/// pane of a member whose agent is `run.orchestrator.agent`, and the pane
/// of every member the Phase 3 rule says coordinates (the member on that
/// pane, else a role with the word "lead"). Never a subject, never a
/// target.
pub fn orchestrator_panes(doc: &Doc) -> Vec<String> {
    let mut panes: Vec<String> = orchestrator_pane(doc).into_iter().collect();
    let agent = doc.run.as_ref().and_then(|r| r.orchestrator.as_ref()).and_then(|o| nonblank(&o.agent));
    for m in team::members(doc) {
        let named = agent.is_some() && nonblank(&m.agent) == agent;
        if let Some(pane) = nonblank(&m.pane).filter(|_| named || team::coordinates(doc, &m)) {
            if !panes.contains(&pane) {
                panes.push(pane);
            }
        }
    }
    panes
}

/// The latest record activity for an attempt, in seconds since epoch.
fn attempt_activity(doc: &Doc, attempt_id: &str) -> Option<i64> {
    let tasks = doc.tasks.as_deref().unwrap_or(&[]);
    let mut best: Option<i64> = None;
    let mut see = |ts: Option<&str>| {
        if let Some(s) = ts.and_then(crate::model::parse_secs) {
            best = Some(best.map_or(s, |b| b.max(s)));
        }
    };
    for a in tasks.iter().flat_map(|t| t.attempts.iter()).filter(|a| a.id.as_deref() == Some(attempt_id)) {
        see(a.liveness.as_ref().and_then(|l| l.last_output_at.as_deref()));
        see(a.started_at.as_deref());
        see(a.ended_at.as_deref());
    }
    for e in doc.events.iter().filter(|e| e.attempt.as_deref() == Some(attempt_id)) {
        see(e.at.as_deref());
    }
    best
}

/// The sessions alerts watch, keyed by pane. Members come first; a working
/// attempt on a member's pane joins that member instead of adding a second
/// subject. The orchestrator's pane is never a subject.
pub fn subjects(doc: &Doc, agents: &Agents) -> Vec<Subject> {
    let orch = orchestrator_panes(doc);
    let is_orch = |pane: &str| orch.iter().any(|p| p == pane);
    let mut out: Vec<Subject> = Vec::new();
    let members = team::members(doc);
    let live = team::Live { agents: Some(agents.clone()), ..team::Live::default() };
    let flags: Vec<Option<&'static str>> = team::view(doc, &live)
        .map(|v| v.members.iter().map(|m| m.flag).collect())
        .unwrap_or_default();
    for (i, m) in members.iter().enumerate() {
        let Some(pane) = nonblank(&m.pane) else { continue };
        if is_orch(&pane) || team::coordinates(doc, m) || out.iter().any(|s| s.pane == pane) {
            continue;
        }
        let role = nonblank(&m.role).unwrap_or_default();
        let agent = nonblank(&m.agent);
        let who = match &agent {
            Some(a) => format!("{role} {a}"),
            None => role.clone(),
        };
        let assignment = team::working_assignment(doc, m);
        let (task, attempt) = match assignment {
            Some((t, a)) => (Some(clean(&t)).filter(|t| !t.is_empty()), a.map(|a| clean(&a))),
            None => (None, None),
        };
        out.push(Subject {
            pane,
            short: agent.unwrap_or_else(|| role.clone()),
            who,
            record_activity: attempt.as_deref().and_then(|a| attempt_activity(doc, a)),
            record_working: team::recorded(doc, m) == Some("working"),
            task,
            attempt,
            flag: flags.get(i).copied().flatten(),
        });
    }
    for task in doc.tasks.as_deref().unwrap_or(&[]) {
        for a in task.attempts.iter().filter(|a| a.state.as_deref() == Some("working")) {
            let Some(pane) = a.locator.as_ref().and_then(|l| nonblank(&l.pane)) else { continue };
            if is_orch(&pane) {
                continue;
            }
            let task_id = nonblank(&task.id);
            let attempt_id = nonblank(&a.id);
            if let Some(s) = out.iter_mut().find(|s| s.pane == pane) {
                // the member on this pane: the record has work for it
                s.record_working = true;
                if s.attempt.is_none() && s.task.is_none() {
                    s.task = task_id;
                    s.record_activity = attempt_id.as_deref().and_then(|id| attempt_activity(doc, id));
                    s.attempt = attempt_id;
                }
                continue;
            }
            let who = nonblank(&a.actor)
                .or_else(|| attempt_id.as_ref().map(|id| format!("attempt {id}")))
                .unwrap_or_else(|| "a session".into());
            out.push(Subject {
                pane,
                short: who.clone(),
                who,
                record_activity: attempt_id.as_deref().and_then(|id| attempt_activity(doc, id)),
                record_working: true,
                task: task_id,
                attempt: attempt_id,
                flag: None,
            });
        }
    }
    out
}

/// Whether the record has a working attempt on a pane outside the team, so
/// Herdr must be read even when no team member has a pane.
pub fn needs_attempt_panes(doc: &Doc) -> bool {
    let orch = orchestrator_panes(doc);
    doc.tasks.as_deref().unwrap_or(&[]).iter().flat_map(|t| t.attempts.iter()).any(|a| {
        a.state.as_deref() == Some("working")
            && a.locator.as_ref().and_then(|l| nonblank(&l.pane)).is_some_and(|p| !orch.contains(&p))
    })
}

fn epoch_secs(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn epoch_ms(t: SystemTime) -> u128 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// `22:10` (UTC) for a time in seconds since epoch.
fn hhmm(secs: i64) -> String {
    let day = secs.rem_euclid(86_400);
    format!("{:02}:{:02}", day / 3600, (day % 3600) / 60)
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

/// One condition on one subject, held while it lasts unbroken.
struct Track {
    pane: String,
    condition: Condition,
    /// When this view first saw the condition (or the journaled onset when
    /// it was inherited across a restart or adopted from another view).
    since: SystemTime,
    /// A message holding this alert was delivered: it is never sent again.
    delivered: bool,
    /// It has been journaled (`alert_queued`) at least once.
    queued: bool,
    /// Failed deliveries so far, and when the next try may go.
    tries: u32,
    next_try: Option<SystemTime>,
    short: String,
    line: String,
}

/// What this view has seen of one pane's Herdr state.
struct Seen {
    status: &'static str,
    /// The last time the view saw the state change (not the first sight).
    changed: Option<SystemTime>,
    first: SystemTime,
}

/// The one message being delivered: which alerts (key without onset, and
/// onset) it holds.
struct InFlight {
    items: Vec<(String, SystemTime)>,
}

/// An alert the journal holds as open: its onset, and whether a message
/// holding it was delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Open {
    since: SystemTime,
    delivered: bool,
}

/// The alerts the journal holds as open for `run_id`, by key without the
/// onset. Each `alert_queued` opens its key (under a message id); a
/// `message_delivered` for that id marks it delivered; an `alert_cleared`
/// for the same key and onset closes it. Entries by other views count too.
fn open_alerts(path: &Path, run_id: Option<&str>) -> HashMap<String, Open> {
    let mut open: HashMap<String, (u64, Open)> = HashMap::new();
    let mut by_id: HashMap<String, Vec<(String, u64)>> = HashMap::new();
    let split = |key: &str| -> Option<(String, u64)> {
        let (base, onset) = key.rsplit_once('|')?;
        Some((base.to_string(), onset.parse().ok()?))
    };
    for entry in message::read_alert_entries(path, run_id) {
        match entry {
            message::AlertEntry::Queued { id, key } => {
                let Some((base, ms)) = split(&key) else { continue };
                let delivered = open.get(&base).is_some_and(|(o, e)| *o == ms && e.delivered);
                let since = UNIX_EPOCH + Duration::from_millis(ms);
                open.insert(base.clone(), (ms, Open { since, delivered }));
                by_id.entry(id).or_default().push((base, ms));
            }
            message::AlertEntry::Delivered { id } => {
                for (base, ms) in by_id.get(&id).into_iter().flatten() {
                    if let Some((o, e)) = open.get_mut(base) {
                        if o == ms {
                            e.delivered = true;
                        }
                    }
                }
            }
            message::AlertEntry::Cleared { key } => {
                let Some((base, ms)) = split(&key) else { continue };
                if open.get(&base).is_some_and(|(o, _)| *o == ms) {
                    open.remove(&base);
                }
            }
        }
    }
    open.into_iter().map(|(base, (_, e))| (base, e)).collect()
}

/// The wait after the `tries`-th failed delivery: 30 s, 60 s, then 5 min.
pub fn backoff(tries: u32) -> Duration {
    match tries {
        0 | 1 => RETRY_BACKOFF,
        2 => RETRY_BACKOFF * 2,
        _ => RETRY_CAP,
    }
}

/// The longest alert line, in bytes; a longer one is cut with `…`.
pub const LINE_LIMIT: usize = 1024;

fn fit_line(mut line: String) -> String {
    if line.len() <= LINE_LIMIT {
        return line;
    }
    let mut cut = LINE_LIMIT - '…'.len_utf8();
    while !line.is_char_boundary(cut) {
        cut -= 1;
    }
    line.truncate(cut);
    line.push('…');
    line
}

pub struct Alerts {
    settings: Settings,
    path: PathBuf,
    tracks: HashMap<String, Track>,
    /// Alerts the journal held as open when this view started. Each is kept
    /// until this view sees it active (then it takes it over: delivered
    /// ones are not resent, undelivered ones are) or sees it clear.
    inherited: HashMap<String, Open>,
    /// key without onset → the last time this view saw that condition
    /// clear. An open journal entry older than that is stale: not adopted.
    cleared_at: HashMap<String, SystemTime>,
    seen: HashMap<String, Seen>,
    inflight: Option<InFlight>,
    /// After a journal write failed: wait before trying again.
    hold_until: Option<SystemTime>,
    sent: usize,
    last: Option<String>,
    note: Option<String>,
    last_error: Option<String>,
    orchestrator: bool,
    live: bool,
    run_id: Option<String>,
    /// Only the view holding this lease observes and sends.
    lease: AlertLease,
}

impl Alerts {
    /// Start for the run at `path`. Once this view holds the run's alert
    /// lease it reads the alerts the journal holds as open: delivered ones
    /// are not resent while they last, undelivered ones are sent again.
    pub fn new(settings: Settings, path: &Path, run_id: Option<&str>) -> Alerts {
        Alerts {
            settings,
            path: path.to_path_buf(),
            tracks: HashMap::new(),
            inherited: HashMap::new(),
            cleared_at: HashMap::new(),
            seen: HashMap::new(),
            inflight: None,
            hold_until: None,
            sent: 0,
            last: None,
            note: None,
            last_error: None,
            orchestrator: true,
            live: false,
            run_id: run_id.map(str::to_string),
            lease: AlertLease::new(path, run_id),
        }
    }

    /// One lease step. A view on standby observes like the holder (its
    /// conditions, onsets and clears) but journals and sends nothing. On
    /// taking the lease over it reads the journal as it is now, like a
    /// restart, except that an open entry older than a clear it saw (by
    /// more than [`READ_LAG`]) is stale: it is journaled as cleared, and its
    /// return is a new alert. A delivery in flight stays tracked.
    fn lease_step(&mut self, now: SystemTime) -> bool {
        let was = *self.lease.state() == Lease::Held;
        let held = *self.lease.poll(now) == Lease::Held;
        if held != was {
            self.hold_until = None;
            self.last_error = None;
            self.inherited = HashMap::new();
            if held {
                let (stale, open): (Vec<(String, Open)>, Vec<(String, Open)>) =
                    open_alerts(&self.path, self.run_id.as_deref())
                        .into_iter()
                        .partition(|(base, o)| clear_ends(self.cleared_at.get(base), o.since));
                for (base, o) in &stale {
                    self.journal_clear(base, o.since);
                }
                // A condition watched on standby takes the journal's episode.
                for (base, o) in open {
                    match self.tracks.get_mut(&base) {
                        Some(t) => {
                            t.since = o.since;
                            t.queued = true;
                            t.delivered = o.delivered;
                        }
                        None => {
                            self.inherited.insert(base, o);
                        }
                    }
                }
            }
        }
        held
    }

    /// Whether this view holds the alert lease (as of its last step).
    pub fn holds_lease(&self) -> bool {
        *self.lease.state() == Lease::Held
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The run id the journal was read for.
    pub fn run_id(&self) -> Option<&str> {
        self.run_id.as_deref()
    }

    /// Journal that a journaled condition was seen clear, so a later view
    /// sends its return (and does not resend it if undelivered). Best
    /// effort: a failed write only risks one missed return alert later.
    fn journal_clear(&self, base: &str, since: SystemTime) {
        let key = format!("{base}|{}", epoch_ms(since));
        let _ = message::journal_alert_cleared(&self.path, self.run_id.as_deref(), &key);
    }

    /// Look at the record and the live Herdr states once. `agents: None`
    /// means no live basis (record only, Herdr failing, no reader): nothing
    /// is evaluated and every held condition keeps its state.
    pub fn observe(&mut self, doc: &Doc, agents: Option<&Agents>, now: SystemTime) {
        self.orchestrator = message::orchestrator_target(doc).is_some();
        // Without the lease this view journals nothing (and never sends).
        let holder = self.lease_step(now);
        let Some(agents) = agents else {
            self.live = false;
            return;
        };
        self.live = true;
        let subjects = subjects(doc, agents);
        let mut active: HashSet<String> = HashSet::new();
        let mut unread: HashSet<String> = HashSet::new();
        for s in &subjects {
            let Some(status) = agents.get(&s.pane).map(|seen| live_state(&seen.status)) else {
                // not in the listing: no claim either way
                unread.insert(s.pane.clone());
                continue;
            };
            let seen = self.seen.entry(s.pane.clone()).or_insert(Seen { status, changed: None, first: now });
            if seen.status != status {
                seen.status = status;
                seen.changed = Some(now);
            }
            let real_activity = [s.record_activity, seen.changed.map(epoch_secs)].into_iter().flatten().max();
            let last_activity = real_activity.unwrap_or_else(|| epoch_secs(seen.first));
            let quiet = epoch_secs(now).saturating_sub(last_activity).max(0) as u64;
            let base_of = |c: Condition| format!("{}|{}|{}", s.pane, s.work(), c.word());
            // A silence already held (by this view, or journaled as open
            // by an earlier one) lasts until real activity after its onset,
            // even when this view has not watched long enough to measure it.
            let silent_base = base_of(Condition::Silent);
            let held = self
                .tracks
                .get(&silent_base)
                .map(|t| t.since)
                .or_else(|| self.inherited.get(&silent_base).map(|o| o.since))
                .is_some_and(|since| real_activity.map_or(true, |a| a < epoch_secs(since)));
            // Silent reads as off while this view has not yet watched the
            // threshold and has seen no real activity. That is no clear: it
            // must not make another view's open entry look stale.
            let silence_unmeasured =
                s.record_working && matches!(status, "working" | "unknown") && real_activity.is_none();
            let stopped = s.record_working && matches!(status, "idle" | "done");
            let conditions = [
                (Condition::Stopped, stopped),
                (
                    Condition::Silent,
                    s.record_working
                        && matches!(status, "working" | "unknown")
                        && (quiet >= self.settings.silent.as_secs() || held),
                ),
                (Condition::Waiting, status == "blocked"),
                // "record says working" is the stopped alert; never both.
                // "not in record" does not hold when a working attempt
                // sits on the pane (matched by locator, not by actor).
                (
                    Condition::OutOfStep,
                    match s.flag {
                        Some(team::FLAG_NOT_IN_RECORD) => !s.record_working,
                        Some(_) => !stopped,
                        None => false,
                    },
                ),
            ];
            for (condition, on) in conditions {
                let base = base_of(condition);
                if !on {
                    if !(condition == Condition::Silent && silence_unmeasured) {
                        self.cleared_at.insert(base, now);
                    }
                    continue;
                }
                active.insert(base.clone());
                let inherited = self.inherited.remove(&base);
                let track = self.tracks.entry(base).or_insert_with(|| Track {
                    pane: s.pane.clone(),
                    condition,
                    since: inherited.map_or(now, |o| o.since),
                    delivered: inherited.is_some_and(|o| o.delivered),
                    queued: inherited.is_some(),
                    tries: 0,
                    next_try: None,
                    short: String::new(),
                    line: String::new(),
                });
                track.short = s.short.clone();
                track.line = fit_line(line(s, condition, status, track.since, last_activity, quiet));
            }
        }
        // A condition seen clear ends, and a journaled one is journaled as
        // cleared: its return is a new state change, for this view and the
        // next, and an undelivered one is not sent any more. Panes missing
        // from the listing keep what they had.
        let ended: Vec<String> = self
            .tracks
            .iter()
            .filter(|(base, t)| !active.contains(*base) && !unread.contains(&t.pane))
            .map(|(base, _)| base.clone())
            .collect();
        for base in ended {
            if let Some(t) = self.tracks.remove(&base) {
                if t.queued && holder {
                    self.journal_clear(&base, t.since);
                }
            }
        }
        let stale: Vec<(String, SystemTime)> = self
            .inherited
            .iter()
            .filter(|(base, _)| !base.split('|').next().is_some_and(|p| unread.contains(p)))
            .map(|(b, o)| (b.clone(), o.since))
            .collect();
        for (base, since) in stale {
            self.inherited.remove(&base);
            if holder {
                self.journal_clear(&base, since);
            }
        }
    }

    /// Undelivered conditions that have lasted their threshold, are not in
    /// the message being delivered, and are not backing off.
    fn due(&self, now: SystemTime) -> Vec<String> {
        let sending: HashSet<&String> =
            self.inflight.iter().flat_map(|f| f.items.iter().map(|(b, _)| b)).collect();
        let mut due: Vec<(SystemTime, String)> = self
            .tracks
            .iter()
            .filter(|(base, t)| !t.delivered && !sending.contains(base))
            .filter(|(_, t)| t.next_try.map_or(true, |at| now >= at))
            .filter(|(_, t)| {
                let need = match t.condition {
                    Condition::Silent => Duration::ZERO,
                    _ => self.settings.grace,
                };
                now.duration_since(t.since).unwrap_or_default() >= need
            })
            .map(|(base, t)| (t.since, base.clone()))
            .collect();
        due.sort();
        due.into_iter().map(|(_, b)| b).collect()
    }

    /// Alerts not yet delivered, sent or not.
    fn undelivered(&self) -> usize {
        self.tracks.values().filter(|t| t.queued && !t.delivered).count()
    }

    /// One step: observe, then return the message to send now, if any:
    /// the due alerts batched into one message (as many as fit; the rest
    /// go next). Alerts backing off after a failure never hold up others.
    /// The caller delivers it (one at a time) and reports through
    /// [`Alerts::on_result`].
    pub fn tick(&mut self, doc: &Doc, agents: Option<&Agents>, now: SystemTime) -> Option<Submission> {
        self.observe(doc, agents, now);
        if !self.holds_lease()
            || self.inflight.is_some()
            || !self.orchestrator
            || self.hold_until.is_some_and(|t| now < t)
        {
            return None;
        }
        let mut due = self.due(now);
        if due.is_empty() {
            return None;
        }
        // Another view may have delivered some of these already: adopt
        // them, unless this view saw the condition clear after that onset.
        let open = open_alerts(&self.path, self.run_id.as_deref());
        due.retain(|base| {
            let fresh = |o: &Open| !clear_ends(self.cleared_at.get(base), o.since);
            match (open.get(base).filter(|o| o.delivered && fresh(o)), self.tracks.get_mut(base)) {
                (Some(o), Some(t)) => {
                    t.delivered = true;
                    t.queued = true;
                    t.since = o.since;
                    false
                }
                _ => true,
            }
        });
        let mut items: Vec<AlertItem> = Vec::new();
        let mut size = 0;
        for base in &due {
            let Some(t) = self.tracks.get(base) else { continue };
            let add = t.line.len() + usize::from(!items.is_empty());
            if size + add > message::MESSAGE_LIMIT {
                break;
            }
            size += add;
            items.push(AlertItem {
                key: format!("{base}|{}", epoch_ms(t.since)),
                pane: t.pane.clone(),
                condition: t.condition.word(),
                line: t.line.clone(),
            });
        }
        if items.is_empty() {
            return None;
        }
        match message::prepare_alert(&self.path, doc, &items) {
            Ok(submission) => {
                let mut sending = Vec::new();
                for base in due.iter().take(items.len()) {
                    if let Some(t) = self.tracks.get_mut(base) {
                        t.queued = true;
                        sending.push((base.clone(), t.since));
                    }
                }
                self.hold_until = None;
                self.inflight = Some(InFlight { items: sending });
                Some(submission)
            }
            Err(e) => {
                self.note = Some(format!("alerts: {e}"));
                self.hold_until = Some(now + RETRY_BACKOFF);
                None
            }
        }
    }

    /// The outcome of the delivery [`Alerts::tick`] handed out. Delivered
    /// alerts are never sent again. Failed ones stay undelivered and retry
    /// on their own backoff (30 s, 60 s, then every 5 min) while their
    /// condition lasts, and a restarted view sends them too.
    pub fn on_result(&mut self, result: Result<(), String>, now: SystemTime) {
        let Some(f) = self.inflight.take() else { return };
        let mut last = None;
        for (base, since) in &f.items {
            // An alert that cleared meanwhile is gone (or a new episode).
            let Some(t) = self.tracks.get_mut(base).filter(|t| t.since == *since) else { continue };
            match &result {
                Ok(()) => {
                    t.delivered = true;
                    t.next_try = None;
                    self.sent += 1;
                    last = Some(format!("last {} {} {}", hhmm(epoch_secs(t.since)), t.condition.label(), t.short));
                }
                Err(_) => {
                    t.tries += 1;
                    t.next_try = Some(now + backoff(t.tries));
                }
            }
        }
        match result {
            Ok(()) => {
                if last.is_some() {
                    self.last = last;
                }
                if self.undelivered() == 0 {
                    self.last_error = None;
                }
                self.note = None;
            }
            Err(e) => self.last_error = Some(clean(&e)),
        }
    }

    /// The status line for the team heading.
    pub fn status(&self) -> String {
        if !self.orchestrator {
            return NO_ORCHESTRATOR.into();
        }
        match self.lease.state() {
            Lease::Other(pid) => {
                let pid = pid.map(|p| format!(" (pid {p})")).unwrap_or_default();
                return format!("alerts held by another view{pid}");
            }
            Lease::Failed(e) => return format!("alerts: lease failed ({})", clean(e)),
            Lease::Unknown => return LEASE_WAITING.into(),
            Lease::Held => {}
        }
        let mut parts = vec!["alerts on".to_string(), format!("{} sent", self.sent)];
        if !self.live {
            parts.push("paused: no live Herdr state".into());
        }
        let undelivered = self.undelivered();
        if undelivered > 0 {
            let err = self.last_error.as_deref().unwrap_or("delivery pending");
            parts.push(format!("alerts: {undelivered} undelivered ({err})"));
        } else if let Some(note) = &self.note {
            parts.push(note.clone());
        } else if let Some(last) = &self.last {
            parts.push(last.clone());
        }
        parts.join(" · ")
    }
}

/// A clean exit gives the lease up, so another view takes over at once.
/// Not while a delivery is in flight: its receipt is still to come, and a
/// view taking over now could send it again. The lease then goes stale.
impl Drop for Alerts {
    fn drop(&mut self) {
        if self.inflight.is_none() {
            self.lease.release();
        }
    }
}

/// One plain line per alert, always starting with `dagr alert`.
fn line(s: &Subject, c: Condition, status: &str, since: SystemTime, activity: i64, quiet: u64) -> String {
    let at = hhmm(epoch_secs(since));
    let on = s.task.as_deref().map(|t| format!(" on {t}")).unwrap_or_default();
    let head = format!("{ALERT_PREFIX}: {} ({})", s.who, s.pane);
    match c {
        Condition::Stopped => format!(
            "{head} stopped without a result{on} — record working, Herdr {status} since {at}Z."
        ),
        Condition::Silent => format!(
            "{head} silent{on} — record working, no activity for {} (since {}Z).",
            if quiet < 60 { format!("{quiet}s") } else { format!("{}m", quiet / 60) },
            hhmm(activity)
        ),
        Condition::Waiting => format!("{head} waiting for input{on} — Herdr blocked since {at}Z."),
        Condition::OutOfStep => {
            let why = match s.flag {
                Some(team::FLAG_NOT_IN_RECORD) => "Herdr working, nothing in the record".to_string(),
                _ => format!("record and Herdr ({status}) disagree"),
            };
            format!("{head} out of step with the record — {why} since {at}Z.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::team::tests::agents;

    fn doc(v: serde_json::Value) -> Doc {
        serde_json::from_value(v).expect("test doc parses")
    }

    /// A Lead on w1:p1 (the orchestrator), a Writer on w1:p2 with a
    /// working attempt, a Reviewer on w1:p3 with nothing in the record, and
    /// a working attempt outside the team on w1:p9.
    fn run_doc() -> serde_json::Value {
        serde_json::json!({
            "dagr": 3,
            "run": {"id": "r", "orchestrator": {"pane": "w1:p1"}},
            "tasks": [
                {"id": "BUILD", "state": "working", "attempts": [
                    {"id": "b1", "actor": "Writer", "state": "working",
                     "started_at": "2026-12-05T22:00:00Z",
                     "liveness": {"last_output_at": "2026-12-05T22:05:00Z"}}]},
                {"id": "SIDE", "state": "working", "attempts": [
                    {"id": "s1", "actor": "helper", "state": "working",
                     "locator": {"pane": "w1:p9"}, "started_at": "2026-12-05T22:00:00Z"}]},
                {"id": "LEAD", "state": "working", "attempts": [
                    {"id": "l1", "actor": "Lead", "state": "working", "locator": {"pane": "w1:p1"}}]}
            ],
            "team": [
                {"role": "Lead", "agent": "pl-lead", "pane": "w1:p1"},
                {"role": "Writer", "agent": "f7274e", "pane": "w1:p2"},
                {"role": "Reviewer", "agent": "r2", "pane": "w1:p3"}
            ]
        })
    }

    /// 2026-12-05T22:10:00Z, the fake clock's zero.
    fn t0() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(crate::model::parse_secs("2026-12-05T22:10:00Z").unwrap() as u64)
    }

    fn at(secs: u64) -> SystemTime {
        t0() + Duration::from_secs(secs)
    }

    fn temp_run(name: &str, raw: &serde_json::Value) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dagr-alert-{name}-{}-{}",
            std::process::id(),
            epoch_ms(SystemTime::now())
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("run.json");
        std::fs::write(&path, serde_json::to_vec_pretty(raw).unwrap()).unwrap();
        path
    }

    fn engine(path: &Path, settings: Settings) -> Alerts {
        Alerts::new(settings, path, Some("r"))
    }

    fn quick() -> Settings {
        Settings { grace: Duration::from_secs(60), silent: Duration::from_secs(600) }
    }

    /// Drive the engine over `steps` of (seconds, Herdr states), delivering
    /// every message at once through a fake transport. Returns each sent
    /// message's text with the second it went out.
    fn drive(a: &mut Alerts, d: &Doc, steps: &[(u64, Option<&[(&str, &str)]>)]) -> Vec<(u64, String)> {
        let mut out = Vec::new();
        for (secs, states) in steps {
            let live = states.map(agents);
            if let Some(sub) = a.tick(d, live.as_ref(), at(*secs)) {
                let expected = message::orchestrator_target(d).unwrap();
                let mut text = String::new();
                let r = message::deliver_alert_with(&sub, &expected, |target, t| {
                    assert_eq!(target, "w1:p1", "alerts only reach the orchestrator");
                    text = t.to_string();
                    Ok(())
                });
                a.on_result(r, at(*secs));
                out.push((*secs, text));
            }
        }
        out
    }

    fn journal(path: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(message::journal_path(path))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    // The Reviewer (w1:p3) and the outside attempt (w1:p9) are not in
    // these listings: no claim is made about them.
    const WORKERS_WORKING: &[(&str, &str)] = &[("w1:p1", "working"), ("w1:p2", "working")];
    const WRITER_DONE: &[(&str, &str)] = &[("w1:p1", "working"), ("w1:p2", "done")];

    #[test]
    fn subjects_are_workers_and_outside_attempts_never_the_orchestrator() {
        let d = doc(run_doc());
        let s = subjects(&d, &agents(WORKERS_WORKING));
        let panes: Vec<&str> = s.iter().map(|s| s.pane.as_str()).collect();
        assert_eq!(panes, ["w1:p2", "w1:p3", "w1:p9"]);
        assert_eq!(s[0].who, "Writer f7274e");
        assert_eq!((s[0].task.as_deref(), s[0].attempt.as_deref()), (Some("BUILD"), Some("b1")));
        assert!(s[0].record_working);
        assert_eq!(s[0].record_activity, crate::model::parse_secs("2026-12-05T22:05:00Z"));
        assert!(!s[1].record_working, "the Reviewer has nothing in the record");
        assert_eq!((s[2].who.as_str(), s[2].task.as_deref()), ("helper", Some("SIDE")));
        // A working attempt on a member's pane joins that member.
        let mut raw = run_doc();
        raw["tasks"][1]["attempts"][0]["locator"]["pane"] = serde_json::json!("w1:p3");
        let s = subjects(&doc(raw), &agents(&[("w1:p2", "working"), ("w1:p3", "working")]));
        assert_eq!(s.iter().map(|s| s.pane.as_str()).collect::<Vec<_>>(), ["w1:p2", "w1:p3"]);
        assert_eq!((s[1].task.as_deref(), s[1].attempt.as_deref(), s[1].record_working), (Some("SIDE"), Some("s1"), true));
        assert_eq!(s[1].flag, Some(team::FLAG_NOT_IN_RECORD), "Phase 3 matches by actor only");
    }

    #[test]
    fn a_working_attempt_on_the_pane_is_not_out_of_step() {
        let mut raw = run_doc();
        raw["tasks"][1]["attempts"][0]["locator"]["pane"] = serde_json::json!("w1:p3");
        // recent output, so the session is not silent either
        raw["tasks"][1]["attempts"][0]["liveness"] = serde_json::json!({"last_output_at": "2026-12-05T22:09:30Z"});
        let path = temp_run("merged", &raw);
        let d = doc(raw);
        let mut a = engine(&path, quick());
        let states: &[(&str, &str)] = &[("w1:p3", "working")];
        let steps: Vec<(u64, Option<&[(&str, &str)]>)> = (0..=300).step_by(30).map(|s| (s, Some(states))).collect();
        assert!(drive(&mut a, &d, &steps).is_empty(), "the record has work on w1:p3");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn an_orchestrator_named_by_agent_never_hears_about_itself() {
        let mut raw = run_doc();
        raw["run"]["orchestrator"] = serde_json::json!({"agent": "pl-lead"});
        // no "lead" in the role: only the agent name ties it to the run
        raw["team"][0]["role"] = serde_json::json!("PM");
        raw["tasks"][2]["attempts"][0]["actor"] = serde_json::json!("PM");
        let path = temp_run("agent-orch", &raw);
        let d = doc(raw.clone());
        let s = subjects(&d, &agents(&[("w1:p1", "done")]));
        assert!(s.iter().all(|s| s.pane != "w1:p1"), "the Lead's own attempt is not a subject: {s:?}");
        assert!(!needs_attempt_panes(&doc(serde_json::json!({
            "run": {"id": "r", "orchestrator": {"agent": "pl-lead"}},
            "tasks": [{"id": "LEAD", "attempts": [{"id": "l1", "state": "working", "locator": {"pane": "w1:p1"}}]}],
            "team": [{"role": "PM", "agent": "pl-lead", "pane": "w1:p1"}]
        }))));
        let mut a = engine(&path, quick());
        for secs in (0..=600).step_by(30) {
            if let Some(sub) = a.tick(&d, Some(&agents(&[("w1:p1", "done")])), at(secs)) {
                panic!("an alert about the Lead itself: {sub:?}");
            }
        }
        // A forged alert about the Lead's pane is refused before journaling.
        let forged = AlertItem { key: "k|1".into(), pane: "w1:p1".into(), condition: "stopped", line: "dagr alert: x".into() };
        assert!(message::prepare_alert(&path, &d, &[forged]).unwrap_err().contains("refused"));
        assert!(!message::journal_path(&path).exists());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn stopped_fires_once_after_the_grace_and_not_before() {
        let path = temp_run("stopped", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let sent = drive(
            &mut a,
            &d,
            &[(0, Some(WORKERS_WORKING)), (1, Some(WRITER_DONE)), (30, Some(WRITER_DONE)), (60, Some(WRITER_DONE))],
        );
        assert!(sent.is_empty(), "59 s of stopped is inside the grace: {sent:?}");
        let sent = drive(&mut a, &d, &[(61, Some(WRITER_DONE)), (62, Some(WRITER_DONE)), (900, Some(WRITER_DONE))]);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, 61);
        assert_eq!(
            sent[0].1,
            "dagr alert: Writer f7274e (w1:p2) stopped without a result on BUILD — record working, Herdr done since 22:10Z."
        );
        assert_eq!(a.status(), "alerts on · 1 sent · last 22:10 stopped f7274e");
        let j = journal(&path);
        assert_eq!(j[0]["type"], "alert_queued");
        assert_eq!(j[0]["key"], format!("w1:p2|BUILD/b1|stopped|{}", epoch_ms(at(1))));
        assert_eq!(j[0]["destination"]["target"], "w1:p1");
        assert_eq!(j[1]["type"], "message_delivered");
        assert_eq!(j[1]["id"], j[0]["id"]);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn silent_fires_once_after_n_without_activity() {
        let path = temp_run("silent", &run_doc());
        let d = doc(run_doc());
        let settings = Settings { grace: Duration::from_secs(60), silent: Duration::from_secs(600) };
        let mut a = engine(&path, settings);
        // Writer's last output was 22:05: silent at 22:15 = t0 + 300 s.
        // The outside attempt only started at 22:00: silent at t0 + 0.
        let writer_only = |secs| (secs, Some(&[("w1:p1", "working"), ("w1:p2", "working")][..]));
        let sent = drive(&mut a, &d, &[writer_only(0), writer_only(299)]);
        assert!(sent.is_empty(), "{sent:?}");
        let sent = drive(&mut a, &d, &[writer_only(300), writer_only(301), writer_only(2000)]);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(
            sent[0].1,
            "dagr alert: Writer f7274e (w1:p2) silent on BUILD — record working, no activity for 10m (since 22:05Z)."
        );
        // A Herdr state change counts as activity: the silence starts over.
        let other = temp_run("silent-b", &run_doc());
        let mut b = engine(&other, settings);
        let changing = [(0, Some(&[("w1:p2", "working")][..])), (200, Some(&[("w1:p2", "unknown")][..]))];
        assert!(drive(&mut b, &d, &changing).is_empty());
        assert!(drive(&mut b, &d, &[(799, Some(&[("w1:p2", "unknown")][..]))]).is_empty());
        assert_eq!(drive(&mut b, &d, &[(800, Some(&[("w1:p2", "unknown")][..]))]).len(), 1);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let _ = std::fs::remove_dir_all(other.parent().unwrap());
    }

    #[test]
    fn waiting_and_out_of_step_fire_after_the_grace() {
        let path = temp_run("waiting", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let states: &[(&str, &str)] = &[("w1:p2", "blocked"), ("w1:p3", "working")];
        let sent = drive(&mut a, &d, &[(0, Some(states)), (59, Some(states))]);
        assert!(sent.is_empty());
        let sent = drive(&mut a, &d, &[(60, Some(states)), (61, Some(states))]);
        assert_eq!(sent.len(), 1, "due together, sent together: {sent:?}");
        let lines: Vec<&str> = sent[0].1.lines().collect();
        assert_eq!(
            lines,
            [
                "dagr alert: Writer f7274e (w1:p2) waiting for input on BUILD — Herdr blocked since 22:10Z.",
                "dagr alert: Reviewer r2 (w1:p3) out of step with the record — Herdr working, nothing in the record since 22:10Z.",
            ]
        );
        assert!(sent[0].1.starts_with(ALERT_PREFIX));
        assert_eq!(a.status(), "alerts on · 2 sent · last 22:10 out of step r2");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn an_unbroken_condition_never_repeats_and_a_return_alerts_again() {
        let path = temp_run("repeat", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let mut steps: Vec<(u64, Option<&[(&str, &str)]>)> = (0..=600).step_by(30).map(|s| (s, Some(WRITER_DONE))).collect();
        assert_eq!(drive(&mut a, &d, &steps).len(), 1, "one alert for ten unbroken minutes");
        // The fallback freezes rather than clears.
        assert!(drive(&mut a, &d, &[(630, None), (660, Some(WRITER_DONE))]).is_empty());
        // Clear, then the same condition again: a new state change.
        steps = vec![(700, Some(WORKERS_WORKING)), (701, Some(WRITER_DONE)), (760, Some(WRITER_DONE)), (761, Some(WRITER_DONE))];
        let sent = drive(&mut a, &d, &steps);
        assert_eq!(sent.iter().map(|s| s.0).collect::<Vec<_>>(), [761]);
        let keys: Vec<String> = journal(&path)
            .iter()
            .filter(|r| r["type"] == "alert_queued")
            .map(|r| r["key"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1], "each episode has its own onset");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_restart_does_not_resend_an_alert_that_is_still_active() {
        let path = temp_run("restart", &run_doc());
        let d = doc(run_doc());
        let mut first = engine(&path, quick());
        assert_eq!(drive(&mut first, &d, &[(0, Some(WRITER_DONE)), (60, Some(WRITER_DONE))]).len(), 1);
        drop(first);
        // A new view, later, with the same condition still on.
        let mut second = engine(&path, quick());
        let steps: Vec<(u64, Option<&[(&str, &str)]>)> = (300..=1200).step_by(60).map(|s| (s, Some(WRITER_DONE))).collect();
        assert!(drive(&mut second, &d, &steps).is_empty(), "already alerted before the restart");
        // Once it clears, a return alerts again.
        let sent = drive(&mut second, &d, &[(1300, Some(WORKERS_WORKING)), (1301, Some(WRITER_DONE)), (1361, Some(WRITER_DONE))]);
        assert_eq!(sent.len(), 1);
        drop(second);
        // A journaled alert whose condition is clear at the restart is
        // forgotten: the next episode is new.
        let mut third = engine(&path, quick());
        // (blocked, not working: a first sight of "working" this late would
        // be silent from the record's 22:05 output)
        assert!(drive(&mut third, &d, &[(2000, Some(&[("w1:p2", "blocked")][..]))]).is_empty());
        assert_eq!(drive(&mut third, &d, &[(2001, Some(WRITER_DONE)), (2061, Some(WRITER_DONE))]).len(), 1);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn alerts_due_together_go_in_one_message_and_one_at_a_time() {
        let path = temp_run("batch", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let both: &[(&str, &str)] = &[("w1:p2", "done"), ("w1:p9", "idle")];
        assert!(a.tick(&d, Some(&agents(both)), at(0)).is_none());
        let sub = a.tick(&d, Some(&agents(both)), at(60)).expect("both due");
        assert_eq!(sub_text(&sub).lines().count(), 2);
        // While that message is in flight nothing else is sent.
        let more: &[(&str, &str)] = &[("w1:p2", "done"), ("w1:p9", "idle"), ("w1:p3", "blocked")];
        assert!(a.tick(&d, Some(&agents(more)), at(61)).is_none());
        assert!(a.tick(&d, Some(&agents(more)), at(200)).is_none(), "still in flight");
        a.on_result(Ok(()), at(200));
        let next = a.tick(&d, Some(&agents(more)), at(201)).expect("the waiting alert");
        assert_eq!(sub_text(&next).lines().collect::<Vec<_>>(), ["dagr alert: Reviewer r2 (w1:p3) waiting for input — Herdr blocked since 22:11Z."]);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    fn sub_text(sub: &Submission) -> String {
        let mut text = String::new();
        let _ = message::deliver_alert_with(sub, "w1:p1", |_, t| {
            text = t.to_string();
            Ok(())
        });
        text
    }

    #[test]
    fn no_alert_can_target_a_worker() {
        let path = temp_run("target", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        a.tick(&d, Some(&agents(WRITER_DONE)), at(0));
        let sub = a.tick(&d, Some(&agents(WRITER_DONE)), at(60)).unwrap();
        // The record's orchestrator moved to a worker's pane after the
        // alert was prepared: the delivery fails closed.
        let r = message::deliver_alert_with(&sub, "w1:p2", |_, _| panic!("a worker was prompted"));
        assert!(r.unwrap_err().contains("not the orchestrator"));
        let r = message::deliver_alert_with(&sub, "", |_, _| panic!("prompted without an orchestrator"));
        assert!(r.is_err());
        // A record naming a worker's pane as the orchestrator: that pane is
        // no longer a subject, and a forged item for it is refused before
        // the journal is touched.
        let before = journal(&path).len();
        let forged = AlertItem {
            key: "w1:p2|BUILD/b1|stopped|1".into(),
            pane: "w1:p2".into(),
            condition: "stopped",
            line: "dagr alert: x".into(),
        };
        let mut raw = run_doc();
        raw["run"]["orchestrator"]["pane"] = serde_json::json!("w1:p2");
        let e = message::prepare_alert(&path, &doc(raw.clone()), &[forged]).unwrap_err();
        assert!(e.contains("refused"), "{e}");
        assert_eq!(journal(&path).len(), before);
        assert!(subjects(&doc(raw), &agents(WRITER_DONE)).iter().all(|s| s.pane != "w1:p2"));
        // Every alert line must carry the prefix.
        let plain = AlertItem { key: "k".into(), pane: "w1:p3".into(), condition: "stopped", line: "hello".into() };
        assert!(message::prepare_alert(&path, &d, &[plain]).is_err());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn no_orchestrator_sends_nothing_and_says_so() {
        let mut raw = run_doc();
        raw["run"].as_object_mut().unwrap().remove("orchestrator");
        let path = temp_run("no-orch", &raw);
        let d = doc(raw);
        let mut a = engine(&path, quick());
        for secs in [0, 60, 61, 600] {
            assert!(a.tick(&d, Some(&agents(WRITER_DONE)), at(secs)).is_none());
        }
        assert_eq!(a.status(), NO_ORCHESTRATOR);
        assert!(!message::journal_path(&path).exists(), "nothing journaled");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn record_only_fallback_never_alerts() {
        let path = temp_run("record-only", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        for secs in (0..=3600).step_by(30) {
            assert!(a.tick(&d, None, at(secs)).is_none());
        }
        assert!(a.status().contains("paused"));
        assert!(!message::journal_path(&path).exists());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn the_run_record_is_never_written() {
        let raw = run_doc();
        let path = temp_run("record", &raw);
        let before = std::fs::read(&path).unwrap();
        let d = doc(raw);
        let mut a = engine(&path, quick());
        let steps: Vec<(u64, Option<&[(&str, &str)]>)> =
            (0..=900).step_by(30).map(|s| (s, Some(&[("w1:p2", "done"), ("w1:p3", "blocked"), ("w1:p9", "working")][..]))).collect();
        assert!(!drive(&mut a, &d, &steps).is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), before, "run record bytes unchanged");
        let names: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        let mut names = names;
        names.sort();
        let lease = message::lease_path(&path, Some("r")).file_name().unwrap().to_string_lossy().into_owned();
        let mut want = vec![lease, "messages.jsonl".to_string(), "run.json".to_string()];
        want.sort();
        assert_eq!(names, want, "only the `m` journal and the alert lease beside it");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Tick every second over `range` with `states(secs)`, delivering
    /// each message through a fake transport that succeeds when
    /// `ok(secs, text)`. Returns (second, text, delivered) per message.
    fn run_with(
        a: &mut Alerts,
        d: &Doc,
        range: std::ops::RangeInclusive<u64>,
        states: impl Fn(u64) -> Vec<(&'static str, &'static str)>,
        ok: impl Fn(u64, &str) -> bool,
    ) -> Vec<(u64, String, bool)> {
        let mut out = Vec::new();
        for secs in range {
            let live = agents(&states(secs));
            if let Some(sub) = a.tick(d, Some(&live), at(secs)) {
                let mut text = String::new();
                let r = message::deliver_alert_with(&sub, "w1:p1", |_, t| {
                    text = t.to_string();
                    if ok(secs, t) { Ok(()) } else { Err("herdr down".into()) }
                });
                out.push((secs, text, r.is_ok()));
                a.on_result(r, at(secs));
            }
        }
        out
    }

    #[test]
    fn a_failed_delivery_retries_on_a_capped_backoff_until_it_is_delivered() {
        let path = temp_run("retry", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let done = |_| vec![("w1:p1", "working"), ("w1:p2", "done")];
        let sent = run_with(&mut a, &d, 0..=600, done, |_, _| false);
        let tries: Vec<u64> = sent.iter().map(|s| s.0).collect();
        assert_eq!(tries, [60, 90, 150, 450], "first try, then 30 s, 60 s, then every 5 min");
        assert_eq!(a.status(), "alerts on · 0 sent · alerts: 1 undelivered (herdr down)");
        // Never given up: the next try, at 750, gets through.
        let sent = run_with(&mut a, &d, 601..=2000, done, |_, _| true);
        assert_eq!(sent.iter().map(|s| (s.0, s.2)).collect::<Vec<_>>(), [(750, true)]);
        assert_eq!(a.status(), "alerts on · 1 sent · last 22:10 stopped f7274e");
        let failed = journal(&path).iter().filter(|r| r["type"] == "message_delivery_failed").count();
        assert_eq!(failed, 4);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn an_alert_backing_off_never_delays_a_new_one() {
        let path = temp_run("no-hold", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        // The writer stops at 0; the reviewer blocks at 40, due at 100.
        let states = |secs: u64| {
            let mut s = vec![("w1:p1", "working"), ("w1:p2", "done")];
            if secs >= 40 {
                s.push(("w1:p3", "blocked"));
            }
            s
        };
        let sent = run_with(&mut a, &d, 0..=200, states, |_, _| false);
        let first_p3 = sent.iter().find(|s| s.1.contains("(w1:p3)")).map(|s| s.0);
        assert_eq!(first_p3, Some(100), "queued on time while the writer's alert backs off: {sent:?}");
        assert!(sent.iter().all(|s| s.0 != 100 || !s.1.contains("(w1:p2)")), "not batched into the retry");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_restart_resends_undelivered_alerts_but_not_delivered_ones() {
        let path = temp_run("undelivered", &run_doc());
        let d = doc(run_doc());
        let states = |secs: u64| {
            let mut s = vec![("w1:p1", "working"), ("w1:p2", "done")];
            if secs >= 100 {
                s.push(("w1:p3", "blocked"));
            }
            s
        };
        let mut a = engine(&path, quick());
        // The writer's alert gets through; the reviewer's fails.
        let sent = run_with(&mut a, &d, 0..=170, states, |_, t| t.contains("(w1:p2)"));
        assert_eq!(sent.iter().map(|s| (s.0, s.2)).collect::<Vec<_>>(), [(60, true), (160, false)]);
        drop(a);
        let mut b = engine(&path, quick());
        let sent = run_with(&mut b, &d, 200..=900, states, |_, _| true);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, 200, "re-sent at once");
        assert!(sent[0].1.contains("(w1:p3)") && !sent[0].1.contains("(w1:p2)"), "{sent:?}");
        // and a third view sends neither
        drop(b);
        let mut c = engine(&path, quick());
        assert!(run_with(&mut c, &d, 1000..=1300, states, |_, _| true).is_empty());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_late_receipt_older_than_a_clear_is_not_adopted() {
        let path = temp_run("stale-adopt", &run_doc());
        let d = doc(run_doc());
        let mut b = engine(&path, quick());
        // B holds the lease. It sees the writer stopped, then working (a
        // clear) before the grace is up.
        assert!(drive(&mut b, &d, &[(0, Some(WRITER_DONE)), (30, Some(WORKERS_WORKING))]).is_empty());
        // A former holder's late receipt: a delivered entry with an older onset.
        let late = AlertItem {
            key: format!("w1:p2|BUILD/b1|stopped|{}", epoch_ms(at(0))),
            pane: "w1:p2".into(),
            condition: "stopped",
            line: "dagr alert: late".into(),
        };
        let sub = message::prepare_alert(&path, &d, &[late]).unwrap();
        message::deliver_alert_with(&sub, "w1:p1", |_, _| Ok(())).unwrap();
        // The writer stops again: B sends the return, not adopting that entry.
        let steps: Vec<(u64, Option<&[(&str, &str)]>)> = (31..=400).step_by(30).map(|s| (s, Some(WRITER_DONE))).collect();
        let sent = drive(&mut b, &d, &steps);
        assert_eq!(sent.iter().map(|s| s.0).collect::<Vec<_>>(), [91], "{sent:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_short_silence_reads_in_seconds() {
        let path = temp_run("short-silent", &owner_doc());
        let d = doc(owner_doc());
        let mut a = engine(&path, Settings { grace: Duration::from_secs(10), silent: Duration::from_secs(30) });
        let working = |_| vec![("w1:p4", "working")];
        let sent = run_with(&mut a, &d, 0..=40, working, |_, _| true);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, 30);
        assert!(sent[0].1.contains("no activity for 30s (since 22:10Z)"), "{sent:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// A member who owns a working task with no attempt: no record activity.
    fn owner_doc() -> serde_json::Value {
        serde_json::json!({
            "dagr": 3,
            "run": {"id": "r", "orchestrator": {"pane": "w1:p1"}},
            "tasks": [{"id": "OWN", "state": "working", "owner": "Owner"}],
            "team": [{"role": "Lead", "pane": "w1:p1"}, {"role": "Owner", "pane": "w1:p4"}]
        })
    }

    #[test]
    fn a_clear_seen_by_one_view_lets_the_next_view_send_the_return() {
        let path = temp_run("clear-handoff", &run_doc());
        let d = doc(run_doc());
        let blocked: &[(&str, &str)] = &[("w1:p3", "blocked")];
        let free: &[(&str, &str)] = &[("w1:p3", "working")];
        let mut a = engine(&path, quick());
        assert_eq!(drive(&mut a, &d, &[(0, Some(blocked)), (60, Some(blocked))]).len(), 1);
        // A sees the pane unblock, then closes.
        assert!(drive(&mut a, &d, &[(100, Some(free))]).is_empty());
        drop(a);
        assert!(journal(&path).iter().any(|r| r["type"] == "alert_cleared"), "the clear is journaled");
        // The pane blocks again; a new view sends the return exactly once.
        let mut b = engine(&path, quick());
        let steps: Vec<(u64, Option<&[(&str, &str)]>)> = (200..=900).step_by(30).map(|s| (s, Some(blocked))).collect();
        let sent = drive(&mut b, &d, &steps);
        assert_eq!(sent.iter().map(|s| s.0).collect::<Vec<_>>(), [260], "{sent:?}");
        // The same through a rebuilt engine (the picker away and back).
        drop(b);
        let mut c = engine(&path, quick());
        assert!(drive(&mut c, &d, &[(1000, Some(blocked)), (1100, Some(blocked))]).is_empty(), "still the same episode");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn an_unbroken_silence_without_record_activity_is_not_resent_after_a_restart() {
        let path = temp_run("silent-restart", &owner_doc());
        let d = doc(owner_doc());
        let working: &[(&str, &str)] = &[("w1:p4", "working")];
        let mut a = engine(&path, quick());
        let sent = drive(&mut a, &d, &[(0, Some(working)), (599, Some(working)), (600, Some(working))]);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].1.contains("Owner (w1:p4) silent on OWN"), "{sent:?}");
        drop(a);
        // A new view first sees the pane at 700: it cannot measure the
        // silence itself, but the journal says it is open and unbroken.
        let mut b = engine(&path, quick());
        let steps: Vec<(u64, Option<&[(&str, &str)]>)> = (700..=2400).step_by(60).map(|s| (s, Some(working))).collect();
        assert!(drive(&mut b, &d, &steps).is_empty(), "the same silence is not sent again");
        // Real activity (a Herdr change) breaks it; a new silence is new.
        let unknown: &[(&str, &str)] = &[("w1:p4", "unknown")];
        assert!(drive(&mut b, &d, &[(2500, Some(unknown)), (3099, Some(unknown))]).is_empty());
        assert_eq!(drive(&mut b, &d, &[(3100, Some(unknown)), (3200, Some(unknown))]).len(), 1);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_later_view_that_has_not_measured_a_silence_does_not_resend_it() {
        let path = temp_run("silent-late-view", &owner_doc());
        let d = doc(owner_doc());
        let working: &[(&str, &str)] = &[("w1:p4", "working")];
        let mut a = engine(&path, quick());
        let mut b = engine(&path, quick());
        // No record activity. A watches from 0 and alerts at 600; B starts
        // at 300, so its own count reaches 600 s at 900. Before that, B's
        // short count is no clear, so A's delivered entry is adopted.
        let (mut sent_a, mut sent_b) = (Vec::new(), Vec::new());
        for secs in (0..=1500).step_by(30) {
            sent_a.extend(drive(&mut a, &d, &[(secs, Some(working))]));
            if secs >= 300 {
                sent_b.extend(drive(&mut b, &d, &[(secs, Some(working))]));
            }
        }
        assert_eq!(sent_a.iter().map(|s| s.0).collect::<Vec<_>>(), [600], "{sent_a:?}");
        assert!(sent_b.is_empty(), "B must not send A's silence at 900: {sent_b:?}");
        // Real activity (a Herdr change) is a clear: the next silence is new,
        // and exactly one view sends it.
        let unknown: &[(&str, &str)] = &[("w1:p4", "unknown")];
        let mut total = Vec::new();
        for secs in (1530..=2400).step_by(30) {
            total.extend(drive(&mut a, &d, &[(secs, Some(unknown))]));
            total.extend(drive(&mut b, &d, &[(secs, Some(unknown))]));
        }
        assert_eq!(total.iter().map(|s| s.0).collect::<Vec<_>>(), [2130], "{total:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn two_views_on_one_run_send_each_state_change_once() {
        let path = temp_run("two-views", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let mut b = engine(&path, quick());
        let mut total = Vec::new();
        for secs in (0..=300).step_by(30) {
            total.extend(drive(&mut a, &d, &[(secs, Some(WRITER_DONE))]));
            total.extend(drive(&mut b, &d, &[(secs, Some(WRITER_DONE))]));
        }
        assert_eq!(total.len(), 1, "{total:?}");
        // Both see the clear, then the return: again one message.
        for secs in [400, 401] {
            let s = if secs == 400 { WORKERS_WORKING } else { WRITER_DONE };
            total.extend(drive(&mut b, &d, &[(secs, Some(s))]));
            total.extend(drive(&mut a, &d, &[(secs, Some(s))]));
        }
        for secs in (430..=700).step_by(30) {
            total.extend(drive(&mut b, &d, &[(secs, Some(WRITER_DONE))]));
            total.extend(drive(&mut a, &d, &[(secs, Some(WRITER_DONE))]));
        }
        assert_eq!(total.len(), 2, "{total:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    fn held_by_another() -> String {
        format!("alerts held by another view (pid {})", std::process::id())
    }

    #[test]
    fn two_views_on_one_run_only_the_lease_holder_sends() {
        let path = temp_run("lease-two", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let mut b = engine(&path, quick());
        let states: &[(&str, &str)] = &[("w1:p1", "working"), ("w1:p2", "done"), ("w1:p3", "blocked")];
        let (mut sent_a, mut sent_b) = (Vec::new(), Vec::new());
        for secs in (0..=600).step_by(2) {
            sent_a.extend(drive(&mut a, &d, &[(secs, Some(states))]));
            sent_b.extend(drive(&mut b, &d, &[(secs, Some(states))]));
        }
        assert_eq!(sent_a.iter().map(|s| (s.0, s.1.lines().count())).collect::<Vec<_>>(), [(60, 2)]);
        assert!(sent_b.is_empty(), "{sent_b:?}");
        assert!(a.holds_lease() && !b.holds_lease());
        assert_eq!(a.status(), "alerts on · 2 sent · last 22:10 waiting r2");
        assert_eq!(b.status(), held_by_another());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_holder_that_stops_renewing_is_taken_over_without_a_resend() {
        let path = temp_run("lease-stale", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let mut b = engine(&path, quick());
        assert_eq!(drive(&mut a, &d, &[(0, Some(WRITER_DONE)), (60, Some(WRITER_DONE))]).len(), 1);
        // A hangs (alive, not renewing). B waits out the 10 s timeout.
        let mut took = None;
        for secs in 60..=200 {
            assert!(drive(&mut b, &d, &[(secs, Some(WRITER_DONE))]).is_empty(), "no resend at {secs}");
            if b.holds_lease() && took.is_none() {
                took = Some(secs);
            }
        }
        assert_eq!(took, Some(71), "the last heartbeat was at 60");
        // B now sends what is new.
        let both: &[(&str, &str)] = &[("w1:p2", "done"), ("w1:p3", "blocked")];
        let steps: Vec<(u64, Option<&[(&str, &str)]>)> = (201..=600).step_by(30).map(|s| (s, Some(both))).collect();
        let sent = drive(&mut b, &d, &steps);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].1.contains("(w1:p3) waiting") && !sent[0].1.contains("(w1:p2)"), "{sent:?}");
        // A wakes up: it has lost the lease and sends nothing.
        for secs in (601..=900).step_by(2) {
            assert!(drive(&mut a, &d, &[(secs, Some(both))]).is_empty(), "A sent at {secs}");
            assert!(drive(&mut b, &d, &[(secs, Some(both))]).is_empty(), "B sent at {secs}");
        }
        assert_eq!(a.status(), held_by_another());
        let queued = journal(&path).iter().filter(|r| r["type"] == "alert_queued").count();
        assert_eq!(queued, 2, "one entry per alert, no duplicate");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_takeover_sends_what_the_old_holder_left_undelivered_once() {
        let path = temp_run("lease-undelivered", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let mut b = engine(&path, quick());
        let done = |_| vec![("w1:p1", "working"), ("w1:p2", "done")];
        // A's delivery fails at 60 and backs off; then A hangs.
        assert_eq!(run_with(&mut a, &d, 0..=60, done, |_, _| false).len(), 1);
        let sent = run_with(&mut b, &d, 60..=900, done, |_, _| true);
        assert_eq!(sent.iter().map(|s| (s.0, s.2)).collect::<Vec<_>>(), [(71, true)], "{sent:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_clean_release_lets_the_other_view_take_over_at_once() {
        let path = temp_run("lease-release", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let mut b = engine(&path, quick());
        assert_eq!(drive(&mut a, &d, &[(0, Some(WRITER_DONE)), (60, Some(WRITER_DONE))]).len(), 1);
        assert!(drive(&mut b, &d, &[(60, Some(WRITER_DONE))]).is_empty());
        assert_eq!(b.status(), held_by_another());
        drop(a);
        assert!(drive(&mut b, &d, &[(61, Some(WRITER_DONE))]).is_empty(), "delivered: not sent again");
        assert!(b.holds_lease(), "taken over on the next step, not after the timeout");
        // A view that exits while a delivery is in flight keeps the lease
        // until it goes stale: its receipt is still to come.
        let mut c = engine(&path, quick());
        let mut e = engine(&path, quick());
        drop(b);
        let blocked: &[(&str, &str)] = &[("w1:p3", "blocked")];
        assert!(c.tick(&d, Some(&agents(blocked)), at(100)).is_none());
        let _in_flight = c.tick(&d, Some(&agents(blocked)), at(160)).expect("due");
        drop(c);
        e.observe(&d, Some(&agents(blocked)), at(161));
        assert!(!e.holds_lease());
        e.observe(&d, Some(&agents(blocked)), at(171));
        assert!(e.holds_lease());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn views_starting_at_the_same_instant_get_exactly_one_holder() {
        for round in 0..3 {
            let path = temp_run(&format!("lease-race-{round}"), &run_doc());
            let race = |now: SystemTime| -> usize {
                let n = 8;
                let barrier = std::sync::Barrier::new(n);
                std::thread::scope(|s| {
                    let views: Vec<_> = (0..n)
                        .map(|_| {
                            s.spawn(|| {
                                let mut lease = AlertLease::new(&path, Some("r"));
                                barrier.wait();
                                usize::from(*lease.poll(now) == Lease::Held)
                            })
                        })
                        .collect();
                    views.into_iter().map(|v| v.join().unwrap()).sum()
                })
            };
            assert_eq!(race(at(0)), 1, "a free lease, round {round}");
            // The holder is gone without a release: a stale lease, taken over
            // by many at once, still has one holder.
            assert_eq!(race(at(100)), 1, "a stale lease, round {round}");
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    #[test]
    fn a_return_seen_on_standby_is_sent_after_a_stale_takeover() {
        let path = temp_run("lease-return-stale", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let mut b = engine(&path, quick());
        assert_eq!(drive(&mut a, &d, &[(0, Some(WRITER_DONE)), (60, Some(WRITER_DONE))]).len(), 1);
        // B, on standby, sees the writer working again, then stopped again.
        assert!(drive(&mut b, &d, &[(61, Some(WRITER_DONE)), (62, Some(WORKERS_WORKING)), (64, Some(WRITER_DONE))]).is_empty());
        assert!(!b.holds_lease());
        // A hangs; B takes over at 71 and sends that return once.
        let steps: Vec<(u64, Option<&[(&str, &str)]>)> = (65..=600).map(|s| (s, Some(WRITER_DONE))).collect();
        let sent = drive(&mut b, &d, &steps);
        assert_eq!(sent.iter().map(|s| s.0).collect::<Vec<_>>(), [124], "{sent:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_return_seen_on_standby_is_sent_after_a_clean_release() {
        let path = temp_run("lease-return-release", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let mut b = engine(&path, quick());
        assert_eq!(drive(&mut a, &d, &[(0, Some(WRITER_DONE)), (60, Some(WRITER_DONE))]).len(), 1);
        assert!(drive(&mut b, &d, &[(61, Some(WRITER_DONE)), (62, Some(WORKERS_WORKING)), (64, Some(WRITER_DONE))]).is_empty());
        drop(a);
        let steps: Vec<(u64, Option<&[(&str, &str)]>)> = (65..=600).map(|s| (s, Some(WRITER_DONE))).collect();
        let sent = drive(&mut b, &d, &steps);
        assert!(b.holds_lease());
        assert_eq!(sent.iter().map(|s| s.0).collect::<Vec<_>>(), [124], "{sent:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_standby_view_does_not_adopt_an_entry_older_than_a_clear_it_saw() {
        let path = temp_run("lease-stale-adopt", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let mut b = engine(&path, quick());
        // A sees the writer stopped and delivers; B (standby) reads Herdr a
        // moment later and sees it working (a clear) before A quits.
        assert_eq!(drive(&mut a, &d, &[(0, Some(WRITER_DONE)), (60, Some(WRITER_DONE))]).len(), 1);
        assert!(drive(&mut a, &d, &[(100, Some(WRITER_DONE))]).is_empty());
        assert!(drive(&mut b, &d, &[(100, Some(WORKERS_WORKING))]).is_empty());
        assert!(!b.holds_lease());
        drop(a);
        // The writer stops again: B takes over and sends the return, not
        // adopting A's older entry.
        let steps: Vec<(u64, Option<&[(&str, &str)]>)> = (101..=400).step_by(30).map(|s| (s, Some(WRITER_DONE))).collect();
        let sent = drive(&mut b, &d, &steps);
        assert_eq!(sent.iter().map(|s| s.0).collect::<Vec<_>>(), [161], "{sent:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_holder_that_cannot_renew_stops_counting_as_the_holder() {
        let path = temp_run("lease-failsafe", &run_doc());
        let mut lease = AlertLease::new(&path, Some("r"));
        assert_eq!(*lease.poll(at(0)), Lease::Held);
        // Another view is stuck inside its lease step: the file stays locked.
        let stuck = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(message::lease_path(&path, Some("r")))
            .unwrap();
        stuck.try_lock().unwrap();
        assert_eq!(*lease.poll(at(3)), Lease::Held, "a short wait keeps the role");
        assert_ne!(*lease.poll(at(4)), Lease::Held, "4 s without a renewal: stop sending");
        drop(stuck);
        assert_eq!(*lease.poll(at(5)), Lease::Held, "renewed once the file is free");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    fn every(range: std::ops::RangeInclusive<u64>, step: usize, s: &'static [(&'static str, &'static str)]) -> Vec<(u64, Option<&'static [(&'static str, &'static str)]>)> {
        range.step_by(step).map(|secs| (secs, Some(s))).collect()
    }

    #[test]
    fn a_takeover_journals_the_clear_of_an_entry_it_saw_end() {
        let path = temp_run("lease-b2-release", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let mut b = engine(&path, quick());
        assert_eq!(drive(&mut a, &d, &[(0, Some(WRITER_DONE)), (60, Some(WRITER_DONE))]).len(), 1);
        // Standby B sees the writer working again; A quits, B takes over.
        assert!(drive(&mut b, &d, &[(61, Some(WORKERS_WORKING))]).is_empty());
        drop(a);
        assert!(drive(&mut b, &d, &every(62..=100, 2, WORKERS_WORKING)).is_empty());
        assert!(b.holds_lease());
        drop(b);
        // A later view must not adopt A's old delivered entry.
        let mut c = engine(&path, quick());
        let sent = drive(&mut c, &d, &every(200..=400, 10, WRITER_DONE));
        assert_eq!(sent.iter().map(|s| s.0).collect::<Vec<_>>(), [260], "{sent:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_stale_takeover_journals_the_clear_of_an_entry_it_saw_end() {
        let path = temp_run("lease-b2-stale", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let mut b = engine(&path, quick());
        assert_eq!(drive(&mut a, &d, &[(0, Some(WRITER_DONE)), (60, Some(WRITER_DONE))]).len(), 1);
        // A hangs; B saw the writer working and takes over at 71.
        assert!(drive(&mut b, &d, &every(61..=150, 1, WORKERS_WORKING)).is_empty());
        assert!(b.holds_lease());
        drop(b);
        let mut c = engine(&path, quick());
        let sent = drive(&mut c, &d, &every(300..=500, 10, WRITER_DONE));
        assert_eq!(sent.iter().map(|s| s.0).collect::<Vec<_>>(), [360], "{sent:?}");
        drop(a);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_stale_read_at_the_onset_is_no_clear_after_a_release() {
        let path = temp_run("lease-b3-release", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let mut b = engine(&path, quick());
        assert!(drive(&mut a, &d, &[(0, Some(WRITER_DONE))]).is_empty());
        // B's read trails A's: it still sees the writer working at 1.
        assert!(drive(&mut b, &d, &[(1, Some(WORKERS_WORKING)), (2, Some(WRITER_DONE))]).is_empty());
        assert_eq!(drive(&mut a, &d, &[(60, Some(WRITER_DONE))]).len(), 1);
        assert!(drive(&mut b, &d, &[(61, Some(WRITER_DONE))]).is_empty());
        drop(a);
        let sent = drive(&mut b, &d, &every(70..=300, 2, WRITER_DONE));
        assert!(b.holds_lease());
        assert!(sent.is_empty(), "the same alert again: {sent:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_stale_read_at_the_onset_is_no_clear_after_a_stale_takeover() {
        let path = temp_run("lease-b3-stale", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        let mut b = engine(&path, quick());
        assert_eq!(drive(&mut a, &d, &[(0, Some(WRITER_DONE)), (60, Some(WRITER_DONE))]).len(), 1);
        assert!(drive(&mut b, &d, &[(1, Some(WRITER_DONE)), (61, Some(WRITER_DONE))]).is_empty());
        // Both see the clear; A sees the return first, B a moment later.
        assert!(drive(&mut a, &d, &[(62, Some(WORKERS_WORKING)), (64, Some(WRITER_DONE))]).is_empty());
        assert!(drive(&mut b, &d, &[(62, Some(WORKERS_WORKING)), (64, Some(WORKERS_WORKING)), (65, Some(WRITER_DONE))]).is_empty());
        let mut sent_a = Vec::new();
        for secs in (66..=124).step_by(2) {
            sent_a.extend(drive(&mut a, &d, &[(secs, Some(WRITER_DONE))]));
            assert!(drive(&mut b, &d, &[(secs, Some(WRITER_DONE))]).is_empty());
        }
        assert_eq!(sent_a.iter().map(|s| s.0).collect::<Vec<_>>(), [124]);
        // A hangs; B takes over and must not send the return again.
        let sent = drive(&mut b, &d, &every(125..=400, 1, WRITER_DONE));
        assert!(b.holds_lease());
        assert!(sent.is_empty(), "the same return again: {sent:?}");
        drop(a);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_view_that_regains_the_lease_mid_delivery_keeps_it_on_quit() {
        let path = temp_run("lease-inflight", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        assert!(a.tick(&d, Some(&agents(WRITER_DONE)), at(0)).is_none());
        let _in_flight = a.tick(&d, Some(&agents(WRITER_DONE)), at(60)).expect("due");
        // Another view is stuck inside its lease step: A loses the role.
        let stuck = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(message::lease_path(&path, Some("r")))
            .unwrap();
        stuck.try_lock().unwrap();
        a.observe(&d, Some(&agents(WRITER_DONE)), at(64));
        assert!(!a.holds_lease());
        assert_eq!(a.status(), LEASE_WAITING, "it sends nothing, and says so");
        drop(stuck);
        a.observe(&d, Some(&agents(WRITER_DONE)), at(65));
        assert!(a.holds_lease());
        // A quits while its delivery still runs: the lease is not given up.
        drop(a);
        let mut b = engine(&path, quick());
        b.observe(&d, Some(&agents(WRITER_DONE)), at(66));
        assert!(!b.holds_lease());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn the_read_lag_covers_the_live_reader_timings() {
        let tick = Duration::from_millis(300);
        assert!(READ_LAG >= team::LIVE_PERIOD + team::HERDR_TIMEOUT + tick);
    }

    #[test]
    fn a_large_batch_is_split_into_sendable_messages() {
        let mut raw = serde_json::json!({
            "dagr": 3, "run": {"id": "r", "orchestrator": {"pane": "w0:p0"}}, "tasks": [],
            "team": [{"role": "Lead", "pane": "w0:p0"}]
        });
        let mut states = Vec::new();
        for i in 0..60 {
            // 900-byte roles, and one far over the line limit
            let role = if i == 0 { "Q".repeat(5000) } else { format!("R{i:02}{}", "r".repeat(900)) };
            raw["team"].as_array_mut().unwrap().push(serde_json::json!({"role": role, "pane": format!("w9:p{i}")}));
            states.push((format!("w9:p{i}"), "blocked"));
        }
        let path = temp_run("big", &raw);
        let d = doc(raw);
        let live: Agents = states
            .iter()
            .map(|(p, s)| (p.clone(), team::Seen { status: (*s).into(), cwd: None }))
            .collect();
        let mut a = engine(&path, quick());
        let mut messages = Vec::new();
        for secs in 0..=200 {
            if let Some(sub) = a.tick(&d, Some(&live), at(secs)) {
                let mut text = String::new();
                let r = message::deliver_alert_with(&sub, "w0:p0", |_, t| {
                    text = t.to_string();
                    Ok(())
                });
                a.on_result(r, at(secs));
                messages.push(text);
            }
        }
        assert!(messages.len() >= 2, "60 KiB of alerts need several messages");
        assert!(messages.iter().all(|m| m.len() <= message::MESSAGE_LIMIT));
        let lines: Vec<&str> = messages.iter().flat_map(|m| m.lines()).collect();
        assert_eq!(lines.len(), 60, "every alert sent once");
        assert!(lines.iter().all(|l| l.starts_with(ALERT_PREFIX) && l.len() <= LINE_LIMIT));
        assert!(lines.iter().any(|l| l.ends_with('…')), "the long line is cut");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_retry_is_dropped_once_its_alerts_have_cleared() {
        let path = temp_run("retry-clear", &run_doc());
        let d = doc(run_doc());
        let mut a = engine(&path, quick());
        a.tick(&d, Some(&agents(WRITER_DONE)), at(0));
        let sub = a.tick(&d, Some(&agents(WRITER_DONE)), at(60)).unwrap();
        a.on_result(message::deliver_alert_with(&sub, "w1:p1", |_, _| Err("down".into())), at(60));
        // The writer is working again before the retry is due.
        for secs in [70, 90, 200, 400] {
            assert!(a.tick(&d, Some(&agents(WORKERS_WORKING)), at(secs)).is_none(), "at {secs}");
        }
        assert_eq!(a.status(), "alerts on · 0 sent");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn alerts_are_opt_in() {
        let none = |_: &str| None;
        assert_eq!(settings_from(false, None, None, none), Ok(None));
        assert!(settings_from(false, Some(5), None, none).is_err());
        assert_eq!(settings_from(true, None, None, none), Ok(Some(Settings::default())));
        let env = |k: &str| (k == "DAGR_ALERT_LEAD").then(|| "1".to_string());
        assert_eq!(
            settings_from(false, Some(5), Some(90), env),
            Ok(Some(Settings { grace: Duration::from_secs(5), silent: Duration::from_secs(90) }))
        );
        let off = |k: &str| (k == "DAGR_ALERT_LEAD").then(|| "0".to_string());
        assert_eq!(settings_from(false, None, None, off), Ok(None));
    }

    #[test]
    fn timestamps_read_to_the_second() {
        let base = crate::model::parse_secs("2026-12-05T22:10:00Z").unwrap();
        assert_eq!(crate::model::parse_secs("2026-12-05T22:10:42Z"), Some(base + 42));
        assert_eq!(crate::model::parse_secs("2026-12-05T22:10:42.5+01:00"), Some(base + 42 - 3600));
        assert_eq!(crate::model::parse_secs("2026-12-05T22:10Z"), Some(base));
        assert_eq!(crate::model::parse_secs("2026-12-05T22:10:60Z"), Some(base + 59));
        assert_eq!(crate::model::parse_secs("nope"), None);
        assert_eq!(hhmm(base), "22:10");
    }
}
