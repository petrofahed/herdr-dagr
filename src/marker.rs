//! A flashing marker on the Herdr panes whose agent is working.
//!
//! While a team pane's agent works, its label alternates between
//! `🔵 <task> · <label>` and `⚫ <task> · <label>` about once a second, and
//! the exact label comes back when it stops or the view quits. Only the view
//! holding the run's alert lease asks for markers; every Herdr call runs on
//! the [`Flasher`] thread, so drawing and input never wait for one.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::contract::Doc;
use crate::team;

/// The two forms of the marker. Both are two columns wide, so nothing on the
/// pane border shifts as it flashes.
pub const MARKS: [&str; 2] = ["🔵", "⚫"];
pub const FLASH: Duration = Duration::from_secs(1);
/// One rename takes about 20 ms; a call slower than this is ended.
const CALL_TIMEOUT: Duration = Duration::from_secs(1);
/// The longest quitting spends putting labels back.
const QUIT_BUDGET: Duration = Duration::from_secs(3);
/// How often a refused restore is tried before it is given up.
const RESTORE_TRIES: u8 = 5;

/// pane id → its label, `None` when it has none.
pub type Labels = HashMap<String, Option<String>>;

/// The two Herdr calls the markers need.
pub trait Panes {
    /// Every pane of the session. `None` when Herdr fails or is slow.
    fn labels(&mut self) -> Option<Labels>;
    /// Set (or with `None`, clear) one pane's label.
    fn rename(&mut self, pane: &str, label: Option<&str>) -> bool;
}

/// What the view wants marked right now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wanted {
    /// Every pane of the run's team, each checked once for a stale marker.
    pub team: BTreeSet<String>,
    /// Working pane → the team entry's task.
    pub working: BTreeMap<String, Option<String>>,
    /// The task ids a marker may carry.
    pub tasks: BTreeSet<String>,
}

fn clean(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// The panes to mark: those of members the team block shows as working.
pub fn wanted(doc: &Doc, live: &team::Live) -> Wanted {
    let mut out = Wanted::default();
    out.tasks = doc.tasks.as_deref().unwrap_or(&[]).iter().filter_map(|t| t.id.clone()).collect();
    let Some(view) = team::view(doc, live) else { return out };
    for (member, drawn) in team::members(doc).iter().zip(&view.members) {
        let task = clean(&member.task).map(str::to_string);
        out.tasks.extend(task.clone());
        let Some(pane) = clean(&member.pane) else { continue };
        out.team.insert(pane.to_string());
        if drawn.state == "working" {
            let slot = out.working.entry(pane.to_string()).or_default();
            *slot = slot.take().or(task);
        }
    }
    out
}

/// `label` with the marker in front.
fn marked(mark: &str, task: Option<&str>, label: Option<&str>) -> String {
    match (task, label) {
        (Some(task), Some(label)) => format!("{mark} {task} · {label}"),
        (Some(task), None) => format!("{mark} {task}"),
        (None, Some(label)) => format!("{mark} {label}"),
        (None, None) => mark.to_string(),
    }
}

/// `label` without any marker [`marked`] put in front of it. A `x · ` part
/// is taken off only when `x` is a task id of the run.
fn unmarked(label: Option<&str>, tasks: &BTreeSet<String>) -> Option<String> {
    let label = label?;
    let Some(rest) = MARKS.iter().find_map(|m| label.strip_prefix(m)) else {
        return Some(label.to_string());
    };
    let rest = rest.strip_prefix(' ').unwrap_or(rest);
    if let Some((_, tail)) = rest.split_once(" · ").filter(|(head, _)| tasks.contains(*head)) {
        return unmarked(Some(tail), tasks);
    }
    if rest.is_empty() || tasks.contains(rest) {
        return None;
    }
    unmarked(Some(rest), tasks)
}

/// Herdr may trim a label it stores.
fn same(a: &Option<String>, b: &Option<String>) -> bool {
    a.as_deref().map(str::trim_end) == b.as_deref().map(str::trim_end)
}

struct Mark {
    /// What to put back.
    original: Option<String>,
    /// What the pane showed after this view's last successful rename.
    shown: Option<String>,
    refused: u8,
}

/// Which panes carry a marker, and what each had before.
pub struct Marker<P> {
    panes: P,
    marks: BTreeMap<String, Mark>,
    checked: BTreeSet<String>,
    tasks: BTreeSet<String>,
    dark: bool,
}

impl<P: Panes> Marker<P> {
    pub fn new(panes: P) -> Self {
        Marker { panes, marks: BTreeMap::new(), checked: BTreeSet::new(), tasks: BTreeSet::new(), dark: false }
    }

    /// One step. Panes that stopped working get their label back at once,
    /// and team panes seen for the first time lose a stale marker. With
    /// `flash`, every working pane gets one rename. `None`: this view may
    /// not mark, so it only takes its own markers off. A step with nothing
    /// to do makes no call.
    pub fn step(&mut self, wanted: Option<&Wanted>, flash: bool) {
        let none = Wanted::default();
        if wanted.is_none() {
            self.checked.clear();
        }
        let wanted = wanted.unwrap_or(&none);
        self.tasks.extend(wanted.tasks.iter().cloned());
        let unchecked: Vec<String> = wanted.team.difference(&self.checked).cloned().collect();
        let stopped = self.marks.keys().any(|pane| !wanted.working.contains_key(pane));
        let flash = flash && !wanted.working.is_empty();
        if !(flash || stopped || !unchecked.is_empty()) {
            return;
        }
        let labels = self.panes.labels();
        if let Some(labels) = &labels {
            for pane in unchecked {
                self.checked.insert(pane.clone());
                let Some(current) = labels.get(&pane) else { continue };
                let original = unmarked(current.as_deref(), &self.tasks);
                if original != *current && !wanted.working.contains_key(&pane) {
                    let mark = Mark { original, shown: current.clone(), refused: 0 };
                    self.marks.entry(pane).or_insert(mark);
                }
            }
        }
        let done: Vec<String> =
            self.marks.keys().filter(|pane| !wanted.working.contains_key(*pane)).cloned().collect();
        for pane in done {
            self.restore(&pane, labels.as_ref());
        }
        let Some(labels) = labels.filter(|_| flash) else { return };
        if self.marks.is_empty() {
            self.dark = false;
        }
        let mark = MARKS[usize::from(self.dark)];
        self.dark = !self.dark;
        for (pane, task) in &wanted.working {
            let Some(current) = labels.get(pane) else {
                self.marks.remove(pane);
                continue;
            };
            let held = self.marks.entry(pane.clone()).or_insert_with(|| Mark {
                original: unmarked(current.as_deref(), &self.tasks),
                shown: current.clone(),
                refused: 0,
            });
            if !same(current, &held.shown) {
                // someone else renamed the pane: that is its label now
                held.original = unmarked(current.as_deref(), &self.tasks);
                held.shown = current.clone();
            }
            let next = marked(mark, task.as_deref(), held.original.as_deref());
            if self.panes.rename(pane, Some(&next)) {
                held.shown = Some(next);
            }
        }
    }

    /// Put one pane's label back. Without a listing it renames blind.
    fn restore(&mut self, pane: &str, labels: Option<&Labels>) {
        let Some(held) = self.marks.get_mut(pane) else { return };
        let target = match labels.map(|l| l.get(pane)) {
            // the pane is gone
            Some(None) => None,
            Some(Some(current)) if !same(current, &held.shown) => {
                // renamed by someone else: only a marker comes off
                let plain = unmarked(current.as_deref(), &self.tasks);
                (plain != *current).then_some(plain)
            }
            Some(Some(current)) => (*current != held.original).then(|| held.original.clone()),
            None => Some(held.original.clone()),
        };
        if let Some(label) = target {
            if !self.panes.rename(pane, label.as_deref()) {
                held.refused += 1;
                if held.refused < RESTORE_TRIES {
                    return;
                }
            }
        }
        self.marks.remove(pane);
    }

    /// Put every label back before `deadline`.
    pub fn restore_all(&mut self, deadline: Instant) {
        if self.marks.is_empty() {
            return;
        }
        let labels = self.panes.labels();
        for pane in self.marks.keys().cloned().collect::<Vec<_>>() {
            if Instant::now() >= deadline {
                return;
            }
            self.restore(&pane, labels.as_ref());
        }
    }
}

#[derive(Default)]
struct Slot {
    wanted: Option<Wanted>,
    changed: bool,
    stop: bool,
}

type Shared = Arc<(Mutex<Slot>, Condvar)>;

fn lock(slot: &Mutex<Slot>) -> MutexGuard<'_, Slot> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The thread that makes the Herdr calls. The view hands it the latest
/// [`Wanted`]; nothing queues, and a tick that falls due while a call is
/// still running is skipped. Dropping it puts every label back.
pub struct Flasher {
    shared: Shared,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Flasher {
    pub fn start(panes: Box<dyn Panes + Send>, period: Duration) -> Flasher {
        let shared = Shared::default();
        let theirs = Arc::clone(&shared);
        let thread = std::thread::spawn(move || run(Marker::new(panes), &theirs, period));
        Flasher { shared, thread: Some(thread) }
    }

    /// Never waits for Herdr.
    pub fn want(&self, wanted: Option<Wanted>) {
        let mut slot = lock(&self.shared.0);
        if slot.wanted != wanted {
            slot.wanted = wanted;
            slot.changed = true;
            self.shared.1.notify_all();
        }
    }
}

impl Drop for Flasher {
    fn drop(&mut self) {
        lock(&self.shared.0).stop = true;
        self.shared.1.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Panes for Box<dyn Panes + Send> {
    fn labels(&mut self) -> Option<Labels> {
        (**self).labels()
    }
    fn rename(&mut self, pane: &str, label: Option<&str>) -> bool {
        (**self).rename(pane, label)
    }
}

fn run<P: Panes>(mut marker: Marker<P>, shared: &Shared, period: Duration) {
    let mut due = Instant::now();
    loop {
        let wanted = {
            let mut slot = lock(&shared.0);
            while !slot.stop && !slot.changed {
                let left = due.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                slot = shared.1.wait_timeout(slot, left).unwrap_or_else(PoisonError::into_inner).0;
            }
            if slot.stop {
                break;
            }
            slot.changed = false;
            slot.wanted.clone()
        };
        let tick = Instant::now() >= due;
        marker.step(wanted.as_ref(), tick);
        while tick && due <= Instant::now() {
            due += period;
        }
    }
    marker.restore_all(Instant::now() + QUIT_BUDGET);
}

// ── the Herdr CLI ───────────────────────────────────────────────────

/// `herdr [scope] pane …`, in the session the team poller reads.
pub struct Cli {
    bin: OsString,
    scope: Vec<String>,
}

impl Cli {
    fn args(&self, rest: &[&str]) -> Vec<String> {
        self.scope.iter().cloned().chain(rest.iter().map(|s| s.to_string())).collect()
    }

    fn rename_args(&self, pane: &str, label: Option<&str>) -> Vec<String> {
        self.args(&["pane", "rename", pane, label.unwrap_or("--clear")])
    }

    fn call(&self, args: Vec<String>) -> Option<Vec<u8>> {
        let mut cmd = Command::new(&self.bin);
        cmd.args(args);
        team::run_bounded(cmd, CALL_TIMEOUT)
    }
}

/// The real Herdr for this view, or `None` outside Herdr with no
/// `--herdr-session`.
pub fn cli(session: Option<&str>) -> Option<Box<dyn Panes + Send>> {
    let scope = team::herdr_scope(session, |k| std::env::var(k).ok())?;
    let bin = crate::herdr::select_prompt_cli_bin(std::env::var_os("HERDR_BIN_PATH"));
    Some(Box::new(Cli { bin, scope }))
}

/// `{"result": {"panes": [{"pane_id", "label"?, …}]}}`
fn parse_pane_list(raw: &[u8]) -> Option<Labels> {
    let v: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let list = v.pointer("/result/panes")?.as_array()?;
    Some(
        list.iter()
            .filter_map(|p| {
                let id = p.get("pane_id")?.as_str()?;
                Some((id.to_string(), p.get("label").and_then(|l| l.as_str()).map(str::to_string)))
            })
            .collect(),
    )
}

impl Panes for Cli {
    fn labels(&mut self) -> Option<Labels> {
        parse_pane_list(&self.call(self.args(&["pane", "list"]))?)
    }

    fn rename(&mut self, pane: &str, label: Option<&str>) -> bool {
        self.call(self.rename_args(pane, label)).is_some()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[derive(Default)]
    pub(crate) struct State {
        pub(crate) labels: Labels,
        pub(crate) renames: Vec<(String, Option<String>)>,
        pub(crate) lists: usize,
        pub(crate) refuse: bool,
        pub(crate) delay: Duration,
    }

    /// A Herdr that keeps its pane labels in memory.
    #[derive(Clone, Default)]
    pub(crate) struct Fake(pub(crate) Arc<Mutex<State>>);

    impl Fake {
        pub(crate) fn with(labels: &[(&str, Option<&str>)]) -> Fake {
            let fake = Fake::default();
            fake.state().labels = labels.iter().map(|(p, l)| (p.to_string(), l.map(str::to_string))).collect();
            fake
        }
        pub(crate) fn state(&self) -> MutexGuard<'_, State> {
            self.0.lock().unwrap_or_else(PoisonError::into_inner)
        }
        pub(crate) fn label(&self, pane: &str) -> Option<String> {
            self.state().labels.get(pane).cloned().flatten()
        }
        /// Calls so far, and forget them.
        fn take(&self) -> (usize, Vec<(String, Option<String>)>) {
            let mut state = self.state();
            (std::mem::take(&mut state.lists), std::mem::take(&mut state.renames))
        }
    }

    impl Panes for Fake {
        fn labels(&mut self) -> Option<Labels> {
            let mut state = self.state();
            state.lists += 1;
            Some(state.labels.clone())
        }
        fn rename(&mut self, pane: &str, label: Option<&str>) -> bool {
            let delay = self.state().delay;
            std::thread::sleep(delay);
            let mut state = self.state();
            state.renames.push((pane.to_string(), label.map(str::to_string)));
            if state.refuse || !state.labels.contains_key(pane) {
                return false;
            }
            state.labels.insert(pane.to_string(), label.map(str::to_string));
            true
        }
    }

    fn wanted_of(team: &[&str], working: &[(&str, Option<&str>)]) -> Wanted {
        Wanted {
            team: team.iter().map(|p| p.to_string()).collect(),
            working: working.iter().map(|(p, t)| (p.to_string(), t.map(str::to_string))).collect(),
            tasks: ["T7", "build"].iter().map(|t| t.to_string()).collect(),
        }
    }

    fn name(pane: &str, label: &str) -> (String, Option<String>) {
        (pane.to_string(), Some(label.to_string()))
    }

    /// A label with the separator the marker uses, non-ASCII text and a
    /// trailing space.
    const LABEL: &str = "[draft] · [ab12] · Prüfung ünd more ";

    #[test]
    fn a_working_pane_flashes_one_rename_a_tick_and_gets_its_label_back() {
        let fake = Fake::with(&[("p2", Some(LABEL)), ("p3", Some("idle one"))]);
        let mut marker = Marker::new(fake.clone());
        let busy = wanted_of(&["p2", "p3"], &[("p2", Some("T7"))]);
        let blue = format!("🔵 T7 · {LABEL}");
        let dark = format!("⚫ T7 · {LABEL}");
        for expected in [&blue, &dark, &blue, &dark] {
            marker.step(Some(&busy), true);
            assert_eq!(fake.take(), (1, vec![name("p2", expected)]), "one rename, none for the idle pane");
        }
        // between ticks nothing moves
        marker.step(Some(&busy), false);
        assert_eq!(fake.take(), (0, vec![]));
        // it stops: the label is back at once, byte for byte
        marker.step(Some(&wanted_of(&["p2", "p3"], &[])), false);
        assert_eq!(fake.take(), (1, vec![name("p2", LABEL)]));
        assert_eq!(fake.label("p2").as_deref(), Some(LABEL));
    }

    #[test]
    fn nothing_working_means_no_calls_after_the_first_look() {
        let fake = Fake::with(&[("p2", Some("plain"))]);
        let mut marker = Marker::new(fake.clone());
        let quiet = wanted_of(&["p2"], &[]);
        marker.step(Some(&quiet), true);
        assert_eq!(fake.take(), (1, vec![]), "one look for stale markers");
        for _ in 0..5 {
            marker.step(Some(&quiet), true);
        }
        marker.restore_all(Instant::now() + QUIT_BUDGET);
        assert_eq!(fake.take(), (0, vec![]));
    }

    #[test]
    fn a_view_without_the_lease_calls_nothing_and_one_that_loses_it_restores() {
        let fake = Fake::with(&[("p2", Some("🔵 T7 · left by the holder"))]);
        let mut marker = Marker::new(fake.clone());
        for _ in 0..5 {
            marker.step(None, true);
        }
        marker.restore_all(Instant::now() + QUIT_BUDGET);
        assert_eq!(fake.take(), (0, vec![]), "not even the stale one");
        let busy = wanted_of(&["p2"], &[("p2", None)]);
        marker.step(Some(&busy), true);
        assert_eq!(fake.take().1, vec![name("p2", "🔵 left by the holder")], "never two markers");
        marker.step(None, false);
        assert_eq!(fake.label("p2").as_deref(), Some("left by the holder"));
    }

    #[test]
    fn stale_markers_of_either_form_come_off_on_start() {
        let fake = Fake::with(&[
            ("p1", Some("⚫ T7 · writer")),
            ("p2", Some("🔵 reviewer")),
            ("p3", Some("🔵 dagr · main")),
            ("p4", Some("⚫ build")),
            ("p5", Some("🔵")),
            ("p6", Some("untouched · T7")),
        ]);
        let mut marker = Marker::new(fake.clone());
        marker.step(Some(&wanted_of(&["p1", "p2", "p3", "p4", "p5", "p6", "gone"], &[])), false);
        assert_eq!(fake.label("p1").as_deref(), Some("writer"));
        assert_eq!(fake.label("p2").as_deref(), Some("reviewer"));
        assert_eq!(fake.label("p3").as_deref(), Some("dagr · main"), "dagr is no task id");
        assert_eq!(fake.label("p4"), None);
        assert_eq!(fake.label("p5"), None);
        assert_eq!(fake.take().1.len(), 5, "the plain label is left alone");
    }

    #[test]
    fn a_pane_without_a_label_is_cleared_again() {
        let fake = Fake::with(&[("p2", None), ("p3", None)]);
        let mut marker = Marker::new(fake.clone());
        marker.step(Some(&wanted_of(&["p2", "p3"], &[("p2", Some("T7")), ("p3", None)])), true);
        assert_eq!(fake.take().1, vec![name("p2", "🔵 T7"), name("p3", "🔵")]);
        marker.restore_all(Instant::now() + QUIT_BUDGET);
        assert_eq!(fake.take().1, vec![("p2".to_string(), None), ("p3".to_string(), None)]);
    }

    #[test]
    fn a_rename_by_someone_else_is_kept() {
        let fake = Fake::with(&[("p2", Some("old title"))]);
        let mut marker = Marker::new(fake.clone());
        let busy = wanted_of(&["p2"], &[("p2", Some("T7"))]);
        marker.step(Some(&busy), true);
        fake.state().labels.insert("p2".into(), Some("new title".into()));
        marker.step(Some(&busy), true);
        assert_eq!(fake.label("p2").as_deref(), Some("⚫ T7 · new title"));
        fake.state().labels.insert("p2".into(), Some("newest title".into()));
        marker.restore_all(Instant::now() + QUIT_BUDGET);
        assert_eq!(fake.label("p2").as_deref(), Some("newest title"));
    }

    #[test]
    fn refused_and_vanished_panes_are_given_up() {
        let fake = Fake::with(&[("p2", Some("writer"))]);
        let mut marker = Marker::new(fake.clone());
        let busy = wanted_of(&["p2"], &[("p2", None), ("gone", None)]);
        marker.step(Some(&busy), true);
        assert_eq!(fake.take().1.len(), 1, "no rename for a pane Herdr does not list");
        fake.state().refuse = true;
        for _ in 0..20 {
            marker.step(Some(&wanted_of(&["p2"], &[])), true);
        }
        assert_eq!(fake.take().1.len(), usize::from(RESTORE_TRIES));
    }

    #[test]
    fn a_slow_herdr_skips_ticks_never_blocks_the_view_and_restores_on_quit() {
        let fake = Fake::with(&[("p2", Some(LABEL))]);
        fake.state().delay = Duration::from_millis(120);
        let flasher = Flasher::start(Box::new(fake.clone()), Duration::from_millis(20));
        let started = Instant::now();
        flasher.want(Some(wanted_of(&["p2"], &[("p2", None)])));
        assert!(started.elapsed() < Duration::from_millis(60), "want waits for no call");
        std::thread::sleep(Duration::from_millis(600));
        let renames = fake.state().renames.len();
        assert!((2..=6).contains(&renames), "600 ms of 120 ms calls, none queued: {renames}");
        drop(flasher);
        assert_eq!(fake.label("p2").as_deref(), Some(LABEL), "quitting puts it back");
    }

    #[test]
    fn working_panes_are_the_ones_the_team_block_shows_as_working() {
        let doc: Doc = serde_json::from_value(team::tests::team_doc()).unwrap();
        let live = team::Live {
            agents: Some(team::tests::agents(&[("w1:p1", "idle"), ("w1:p2", "working")])),
            ..team::Live::default()
        };
        let out = wanted(&doc, &live);
        assert_eq!(out.team, ["w1:p1", "w1:p2"].iter().map(|s| s.to_string()).collect());
        assert_eq!(out.working, [("w1:p2".to_string(), None)].into_iter().collect());
        assert!(out.tasks.contains("build"));
    }

    #[test]
    fn herdr_is_called_with_the_session_and_its_listing_is_read() {
        let cli = Cli { bin: "herdr".into(), scope: vec!["--session".into(), "run".into()] };
        assert_eq!(cli.rename_args("w1:p2", Some("🔵 a b")), ["--session", "run", "pane", "rename", "w1:p2", "🔵 a b"]);
        assert_eq!(cli.rename_args("w1:p2", None), ["--session", "run", "pane", "rename", "w1:p2", "--clear"]);
        // Shape captured from Herdr 0.9.5.
        let raw = br#"{"id":"cli:pane:list","result":{"panes":[
            {"agent_status":"unknown","focused":true,"label":"Run DAG","pane_id":"w1:p4","revision":1},
            {"agent_status":"idle","pane_id":"w1:p1"}],"type":"pane_list"}}"#;
        let labels = parse_pane_list(raw).unwrap();
        assert_eq!(labels.get("w1:p4"), Some(&Some("Run DAG".to_string())));
        assert_eq!(labels.get("w1:p1"), Some(&None));
        assert_eq!(parse_pane_list(br#"{"error":{"code":"x"}}"#), None);
    }
}
