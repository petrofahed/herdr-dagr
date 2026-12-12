//! `dagr view` — the pane. Interactive by default (crossterm raw mode,
//! alternate screen, watch-on-mtime); `--snapshot` prints one frame to
//! stdout for demos, CI capture, and eyeballing against the Python
//! reference. The renderer never crashes on bad input: contract errors
//! become a banner, and the last good scene stays up.

use crate::{alert, check, contract::Doc, herdr, marker, message, model, picker, render, resume, select, stats, style, team};
use crossterm::{
    cursor, event, execute, queue,
    terminal::{self, ClearType},
};
use std::io::Write;
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime};

pub struct ViewArgs {
    pub path: String,
    pub snapshot: bool,
    /// Capture the ordinary browse inspector instead of the complete detail
    /// card. This is explicit so existing snapshot consumers keep their
    /// stable, exhaustive output while README figures can match the pane.
    pub compact_snapshot: bool,
    pub width: Option<usize>,
    pub select: Option<String>,
    /// `--herdr-session NAME`: read the team's live state from this Herdr
    /// session instead of the pane's own.
    pub herdr_session: Option<String>,
    /// `--alert-lead`: tell the orchestrator about stopped, silent, waiting
    /// and out-of-step sessions. `None` (the default) changes nothing.
    pub alerts: Option<alert::Settings>,
}

struct Loaded {
    doc: Doc,
    banner: Option<String>,
    generated_min: Option<i64>,
    /// flow chip, computed once per (re)load — never per frame (M4 F17)
    chip: Option<String>,
    message_starters: Vec<message::Starter>,
    message_config_path: std::path::PathBuf,
    message_summaries: Vec<message::Summary>,
    recovery: Option<resume::Recovery>,
}

fn load(path: &str) -> Result<Loaded, String> {
    let raw = crate::scale::read_limited(path)?;
    let doc: Doc =
        serde_json::from_str(&raw).map_err(|e| format!("not a contract document: {e}"))?;
    crate::scale::enforce_document(&doc)?;
    let report = check::check(&doc);
    let mut banner = match report.errors() {
        0 => None,
        n => Some(format!(
            "{n} contract error{} — run `dagr check {path}`; drawing what parses",
            if n == 1 { "" } else { "s" }
        )),
    };
    let generated_min = doc.generated_at.as_deref().and_then(model::parse_min);
    let chip = stats::header_chip(&doc);
    let config = message::load_config(std::path::Path::new(path));
    if let Some(warning) = config.warning {
        banner = Some(match banner {
            Some(existing) => format!("{existing} · actions config: {warning}"),
            None => format!("actions config: {warning}"),
        });
    }
    let run_id = doc.run.as_ref().and_then(|run| run.id.as_deref());
    let message_summaries = match message::read_summaries(std::path::Path::new(path), run_id) {
        Ok(messages) => messages,
        Err(warning) => {
            banner = Some(match banner {
                Some(existing) => format!("{existing} · message journal: {warning}"),
                None => format!("message journal: {warning}"),
            });
            Vec::new()
        }
    };
    let recovery = (resume::opted_in(&doc) || doc.team.is_some())
        .then(|| resume::Recovery::from_doc(&doc));
    Ok(Loaded {
        doc,
        banner,
        generated_min,
        chip,
        message_starters: config.starters,
        message_config_path: config.path,
        message_summaries,
        recovery,
    })
}

/// The permissive contract types make `{}` a valid (empty) document.
fn empty_doc() -> Doc {
    serde_json::from_str("{}").expect("empty doc parses")
}

fn wall_min() -> Option<i64> {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| (d.as_secs() / 60) as i64)
}

fn stale_min(generated: Option<i64>) -> Option<i64> {
    match (wall_min(), generated) {
        (Some(w), Some(g)) if w > g => Some(w - g),
        _ => None,
    }
}

pub fn run(args: ViewArgs) -> ExitCode {
    if args.snapshot {
        return snapshot(&args);
    }
    match interactive(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dagr view: {e}");
            ExitCode::from(2)
        }
    }
}

fn snapshot(args: &ViewArgs) -> ExitCode {
    let loaded = match load(&args.path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("dagr view: {e}");
            return ExitCode::from(1);
        }
    };
    // Below ~20 columns no grammar survives; clamp instead of panicking on
    // underflowed layout math (a resize can momentarily report tiny sizes).
    let w = args.width.unwrap_or(120).max(20);
    let selected = args.select.as_deref();
    let opened: std::collections::HashSet<String> =
        selected.map(|k| model::ancestors(&loaded.doc, k)).unwrap_or_default().into_iter().collect();
    let opts = model::ViewOpts { opened: Some(&opened), ..Default::default() };
    let mut scene = model::build(&loaded.doc, selected, None, loaded.chip.as_deref(), &opts);
    // The team from the record alone: live state is a live concern.
    scene.team = team::view(&loaded.doc, &team::Live::default());
    scene.recovery = loaded.recovery;
    let input = render::FrameInput {
        doc: &loaded.doc,
        scene: &scene,
        selected,
        banner: loaded.banner,
        flash: None,
        stale_min: None, // snapshots are for capture; staleness is a live concern
        watching: false,
        herdr: None, // hints are a live concern too
        herdr_link: None,
        prompt: None,
        messages: &loaded.message_summaries,
    };
    let frame = if args.compact_snapshot {
        render::compose_with_inspector(&input, w, render::InspectorMode::Compact)
    } else {
        render::compose(&input, w)
    };
    let mut out = std::io::stdout().lock();
    for line in frame.lines {
        let _ = writeln!(out, "{line}");
    }
    ExitCode::SUCCESS
}

// ── interactive ─────────────────────────────────────────────────────

/// Modal navigation and the editable contextual message.
enum Mode {
    Normal,
    Resume { scroll: usize },
    /// `f` — the run-file picker (its own frame, like help).
    Picker(picker::State),
    /// `/` — incremental row search; the query lives on the bottom line.
    Search { buf: String },
    /// One editable contextual message. Starters only prefill text;
    /// authority remains a separate field and Herdr owns delivery.
    Message { draft: message::Draft },
}

struct App {
    /// The view's own clock for the working animation, and whether the last
    /// frame drawn had a moving mark on screen.
    started: Instant,
    animating: bool,
    path: String,
    loaded: Loaded,
    resume_disk_error: Option<String>,
    resume_retry: Option<Instant>,
    selected: Option<String>,
    queue_pos: usize,
    flash: Option<(String, u8)>, // message, ticks-to-live
    help: bool,
    scroll: usize,
    herdr: Option<herdr::Link>,
    mode: Mode,
    /// In-flight focus result (focus runs off-thread; even a bounded CLI
    /// wait has no business freezing the render loop).
    bg_rx: Option<std::sync::mpsc::Receiver<String>>,
    /// Clickable regions of the last drawn screen. The renderer emits hits
    /// in logical-frame coordinates; the vertical layout remaps them after
    /// it docks detail and footer regions.
    hits: Vec<render::Hit>,
    /// Rows available to pointer interaction (the terminal's reserved
    /// search row is excluded).
    view_rows: usize,
    /// Height of the scrollable graph region. Page navigation must use the
    /// master pane, not count the fixed detail dock and footer as rows.
    page_rows: usize,
    /// Explicit focus-plus-context drill-down. Ordinary selection never
    /// changes geometry; only `d`/Esc crosses this boundary.
    details_open: bool,
    /// Independent scroll state for the full detail body. The selected task
    /// is frozen while this is active, so graph position remains restorable.
    detail_scroll: usize,
    detail_scroll_max: usize,
    detail_page_rows: usize,
    /// The painted lines of the last draw, kept so a copy returns exactly
    /// what was on screen.
    frame: Vec<String>,
    /// Live mouse text selection, in frame-line coordinates.
    sel: Option<select::Sel>,
    /// Bytes of the last painted screen. An identical frame is skipped
    /// rather than repainted.
    painted: Vec<u8>,
    /// Zoom stack: the last entry is the row key the trace is re-rooted at.
    zoom: Vec<String>,
    /// Row keys folded shut (← on a branch, `z` for settled ones).
    folded: std::collections::HashSet<String>,
    /// Phases that start folded and the viewer opened.
    opened: std::collections::HashSet<String>,
    /// How much the view shows.
    detail: model::Detail,
    /// Last committed `/` query (n/N cycle it) and its match count.
    search: Option<String>,
    search_matches: usize,
    /// The previous plain click: when, on which line, and on what. A second
    /// one on the line in time makes a double-click.
    last_click: Option<(Instant, usize, Option<render::HitTarget>)>,
    /// `p` hides the summary band (run purpose and phases) for this session.
    band_hidden: bool,
    /// Lines scrolled above the first row, to reach the top of a plan that
    /// is taller than the graph rows.
    lift: usize,
    /// `t` hides the team section for this session.
    team_hidden: bool,
    /// The team's live Herdr and git reader; `None` for runs without a team
    /// member that has a pane or a folder without a branch.
    team_live: Option<team::TeamLive>,
    herdr_session: Option<String>,
    /// `--alert-lead`: the alert engine for the run at `path`, and the one
    /// alert delivery in flight. Both stay `None` without the flag.
    alert_settings: Option<alert::Settings>,
    alerts: Option<alert::Alerts>,
    alert_rx: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    /// The pane markers' thread, started by the view holding the alert
    /// lease; `marker_source` gives it Herdr.
    markers: Option<marker::Flasher>,
    marker_source: fn(Option<&str>) -> Option<Box<dyn marker::Panes + Send>>,
}

impl App {
    fn hints(&self) -> Option<herdr::Hints> {
        self.herdr.as_ref().map(|l| l.hints())
    }

    fn view_opts(&self) -> model::ViewOpts<'_> {
        model::ViewOpts {
            zoom: self.zoom.last().map(String::as_str),
            folded: Some(&self.folded),
            opened: Some(&self.opened),
            detail: self.detail,
            quiet: self.band_hidden,
        }
    }

    fn is_folded(&self, key: &str) -> bool {
        self.folded.contains(key)
            || (!self.opened.contains(key) && model::default_folded(&self.loaded.doc).contains(key))
    }

    /// Open a row. A phase that starts folded stays open from now on.
    fn unfold(&mut self, key: &str) {
        self.folded.remove(key);
        if model::default_folded(&self.loaded.doc).contains(key) {
            self.opened.insert(key.to_string());
        }
    }

    fn fold(&mut self, key: String) {
        self.opened.remove(&key);
        self.folded.insert(key);
    }

    /// The keys the toolbar has buttons for. `false`: not one of them.
    fn view_key(&mut self, key: char) -> bool {
        match key {
            'e' => self.open_all(),
            'c' => self.close_all(),
            '-' => self.step_detail(false),
            '+' | '=' => self.step_detail(true),
            _ => return false,
        }
        true
    }

    /// Open every phase, and whatever was folded inside one.
    fn open_all(&mut self) {
        self.folded.clear();
        self.opened.extend(model::default_folded(&self.loaded.doc));
        self.flash = Some(("every phase opened".into(), 6));
    }

    fn close_all(&mut self) {
        for key in model::phase_keys(&self.loaded.doc) {
            self.fold(key);
        }
        self.snap_selection();
        self.flash = Some(("every phase closed".into(), 6));
    }

    fn step_detail(&mut self, more: bool) {
        use model::Detail::{Less, More, Normal};
        self.detail = match (self.detail, more) {
            (Less, true) | (More, false) => Normal,
            (_, true) => More,
            (_, false) => Less,
        };
        // a level can drop the selected row (a task's tries)
        self.snap_selection();
        let word = match self.detail {
            Less => "less",
            Normal => "normal",
            More => "more",
        };
        self.flash = Some((format!("detail: {word}"), 6));
    }

    fn scene(&self) -> model::Scene {
        let h = self.hints();
        model::build(
            &self.loaded.doc,
            self.selected.as_deref(),
            h.as_ref(),
            self.loaded.chip.as_deref(),
            &self.view_opts(),
        )
    }

    /// Tell the link which locator panes matter right now (live attempts).
    fn update_watch(&self) {
        let Some(link) = &self.herdr else { return };
        let mut panes = Vec::new();
        for t in self.loaded.doc.tasks.as_deref().unwrap_or(&[]) {
            for a in &t.attempts {
                // "blocked" is a TASK state, not an attempt state; "lost"
                // is exactly the attempt whose pane deserves a liveness
                // check ("is it still there?").
                if matches!(a.state.as_deref(), Some("working") | Some("queued") | Some("lost")) {
                    if let Some(p) = a.locator.as_ref().and_then(|l| l.pane.clone()) {
                        panes.push(p);
                    }
                }
            }
        }
        // the team's panes, for the team section's live state
        for m in team::members(&self.loaded.doc) {
            if let Some(p) = m.pane.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                panes.push(p.to_string());
            }
        }
        link.set_watch(panes);
    }

    /// Start, update or stop the team's live reader to match the record.
    /// With alerts on it also reads Herdr for working attempts' panes.
    fn follow_team(&mut self) {
        let members = team::members(&self.loaded.doc);
        let extra = self.alert_settings.is_some() && alert::needs_attempt_panes(&self.loaded.doc);
        if !team::needs_live(&members) && !extra {
            self.team_live = None;
            return;
        }
        match &self.team_live {
            Some(live) => live.set_team(members),
            None => self.team_live = Some(team::TeamLive::start(members, self.herdr_session.clone())),
        }
        if let Some(live) = &self.team_live {
            live.set_extra(extra);
        }
    }

    /// The live Herdr states alerts are judged on: every pane the socket
    /// link reports while it is connected, else the CLI poller's whole
    /// listing. `None` when there is no live basis (no reader, or the
    /// record-only fallback after two failed reads).
    fn alert_agents(&self, hints: Option<&herdr::Hints>) -> Option<team::Agents> {
        if let Some(h) = hints.filter(|h| self.socket_live(Some(h))) {
            return Some(
                h.pane_status
                    .iter()
                    .map(|(pane, status)| (pane.clone(), team::Seen { status: status.clone(), cwd: None }))
                    .collect(),
            );
        }
        let polled = self.team_live.as_ref()?.state();
        if polled.record_only {
            return None;
        }
        polled.agents
    }

    /// One alert step and, with it, what the pane markers should show.
    /// Does nothing without `--alert-lead`.
    fn tick_alerts(&mut self) {
        self.step_alerts();
        self.tick_markers();
    }

    /// Tell the marker thread which team panes are working. Only the view
    /// holding the alert lease marks; the thread makes every Herdr call.
    fn tick_markers(&mut self) {
        if self.alert_settings.is_none() {
            return;
        }
        let held = self.alerts.as_ref().is_some_and(alert::Alerts::holds_lease);
        let wanted = held.then(|| marker::wanted(&self.loaded.doc, &self.team_state(self.hints().as_ref())));
        if self.markers.is_none() {
            if wanted.as_ref().map_or(true, |w| w.team.is_empty()) {
                return;
            }
            let Some(panes) = (self.marker_source)(self.herdr_session.as_deref()) else { return };
            self.markers = Some(marker::Flasher::start(panes, marker::FLASH));
        }
        if let Some(markers) = &self.markers {
            markers.want(wanted);
        }
    }

    /// One alert step (each loop tick and each fresh live state): collect a
    /// finished delivery, observe, and start the next delivery if one is
    /// due.
    fn step_alerts(&mut self) {
        let Some(settings) = self.alert_settings else { return };
        let path = std::path::Path::new(&self.path);
        let run_id = self.loaded.doc.run.as_ref().and_then(|r| r.id.as_deref());
        if self.alerts.as_ref().is_some_and(|a| a.path() != path || a.run_id() != run_id) {
            // another run (the picker, or a run file that appeared or was
            // replaced): start over on that run's journal entries
            self.alerts = None;
            self.alert_rx = None;
        }
        if self.alerts.is_none() {
            self.alerts = Some(alert::Alerts::new(settings, path, run_id));
        }
        let now = SystemTime::now();
        if let Some(rx) = &self.alert_rx {
            match rx.try_recv() {
                Ok(result) => {
                    self.alert_rx = None;
                    if let Some(a) = &mut self.alerts {
                        a.on_result(result, now);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.alert_rx = None;
                    if let Some(a) = &mut self.alerts {
                        a.on_result(Err("delivery thread ended".into()), now);
                    }
                }
            }
        }
        if self.alert_rx.is_some() {
            // one message in flight: still observe so onsets stay exact
            let agents = self.alert_agents(self.hints().as_ref());
            if let Some(a) = &mut self.alerts {
                a.observe(&self.loaded.doc, agents.as_ref(), now);
            }
            return;
        }
        let agents = self.alert_agents(self.hints().as_ref());
        let Some(a) = &mut self.alerts else { return };
        let Some(submission) = a.tick(&self.loaded.doc, agents.as_ref(), now) else { return };
        // Re-read the orchestrator from the record as it is now: delivery
        // refuses any other target.
        let expected = message::orchestrator_target(&self.loaded.doc).unwrap_or_default();
        let session = self.herdr_session.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(message::deliver_alert(&submission, &expected, session.as_deref()));
        });
        self.alert_rx = Some(rx);
    }

    /// The alert status line, when alerts are on.
    fn alert_status(&self) -> Option<String> {
        self.alert_settings?;
        Some(self.alerts.as_ref().map_or_else(|| "alerts on · 0 sent".to_string(), alert::Alerts::status))
    }

    /// Whether the unix socket link has the team's live states. A named
    /// `--herdr-session` always goes through the CLI poller.
    fn socket_live(&self, hints: Option<&herdr::Hints>) -> bool {
        self.herdr_session.is_none() && hints.is_some_and(|h| h.connected)
    }

    /// Tell the poller whether the socket link already has the states.
    fn sync_team_source(&self) {
        if let Some(live) = &self.team_live {
            let hints = self.hints().filter(|h| self.socket_live(Some(h)));
            live.set_socket(hints.map(|h| h.pane_cwd));
        }
    }

    fn team_generation(&self) -> u64 {
        self.team_live.as_ref().map_or(0, team::TeamLive::generation)
    }

    /// The live state the team section draws from: the socket link's pane
    /// states while it is connected, else the CLI poller's.
    fn team_state(&self, hints: Option<&herdr::Hints>) -> team::Live {
        let polled = self.team_live.as_ref().map(team::TeamLive::state).unwrap_or_default();
        match hints {
            Some(h) if self.socket_live(Some(h)) => team::from_socket(&team::members(&self.loaded.doc), h, polled),
            _ => polled,
        }
    }

    fn selectable_keys(&self) -> Vec<String> {
        self.scene()
            .rows
            .iter()
            .filter(|r| r.selectable)
            .map(|r| r.key.clone())
            .collect()
    }

    fn move_sel(&mut self, delta: i64) {
        let keys = self.selectable_keys();
        if keys.is_empty() {
            return;
        }
        let cur = self
            .selected
            .as_deref()
            .and_then(|s| keys.iter().position(|k| k == s));
        // At the first row the keys scroll the view before they move the
        // selection; `draw` caps the lift at what there is to scroll.
        if delta < 0 && cur == Some(0) {
            self.lift = self.lift.saturating_add(delta.unsigned_abs() as usize);
            return;
        }
        if delta > 0 && self.lift > 0 {
            self.lift = self.lift.saturating_sub(delta as usize);
            return;
        }
        let next = match cur {
            None => 0,
            Some(i) => (i as i64 + delta).clamp(0, keys.len() as i64 - 1) as usize,
        };
        self.selected = Some(keys[next].clone());
    }

    fn toggle_details(&mut self) {
        if self.details_open {
            self.details_open = false;
            self.detail_scroll = 0;
            self.detail_scroll_max = 0;
            return;
        }
        if self.selected.is_none() {
            self.flash = Some(("select a row first".into(), 8));
            return;
        }
        self.details_open = true;
        self.detail_scroll = 0;
        self.detail_scroll_max = 0;
    }

    /// `p`: hide or show the summary band, with the graph or details open.
    fn toggle_band(&mut self) {
        self.band_hidden = !self.band_hidden;
        let word = if self.band_hidden { "hidden" } else { "shown" };
        self.flash = Some((format!("purpose and phase notes {word}"), 6));
    }

    fn move_detail(&mut self, delta: i64) {
        self.detail_scroll = (self.detail_scroll as i64 + delta)
            .clamp(0, self.detail_scroll_max as i64) as usize;
    }

    fn cycle_queue(&mut self) {
        let scene = self.scene();
        if scene.queue.is_empty() {
            self.flash = Some(("attention queue is empty".into(), 8));
            return;
        }
        self.queue_pos %= scene.queue.len();
        let tid = scene.queue[self.queue_pos].task_id.clone();
        self.jump_to_task(&tid);
        self.queue_pos += 1;
    }

    /// Select a task's latest real row, unfolding (and if needed unzooming)
    /// whatever hides it — a jump means "take me there", never a silent miss.
    fn jump_to_task(&mut self, tid: &str) {
        let key = self
            .loaded
            .doc
            .tasks
            .as_deref()
            .and_then(|ts| ts.iter().find(|t| t.id.as_deref() == Some(tid)))
            .and_then(|t| {
                t.attempts
                    .iter()
                    .max_by_key(|a| a.n.unwrap_or(0))
                    .and_then(|a| a.id.clone())
                    .or_else(|| t.id.clone())
            })
            .unwrap_or_else(|| tid.to_string());
        self.reveal(&key);
        // a later try has no row of its own at the least detail
        let row = if self.selectable_keys().contains(&key) { key } else { tid.to_string() };
        self.selected = Some(row);
    }

    /// Open the way to a row: unfold every folded ancestor, and drop the
    /// zoom entirely if the row lives outside it.
    fn reveal(&mut self, key: &str) {
        let anc = model::ancestors(&self.loaded.doc, key);
        if let Some(root) = self.zoom.last() {
            if root != key && !anc.iter().any(|a| a == root) {
                self.zoom.clear();
            }
        }
        for a in &anc {
            self.unfold(a);
        }
    }

    fn row_state(&self, key: &str) -> Option<(bool, bool, Option<String>)> {
        self.scene()
            .rows
            .iter()
            .find(|r| r.key == key)
            .map(|r| (r.fold.is_some(), r.has_kids, r.parent.clone()))
    }

    /// → on a row: a folded row opens; an open branch zooms; a leaf stays.
    fn open_or_zoom(&mut self, key: String) {
        let Some((folded, has_kids, _)) = self.row_state(&key) else { return };
        if folded {
            self.unfold(&key);
        } else if has_kids {
            if self.zoom.last() != Some(&key) {
                self.zoom.push(key);
                self.flash = Some(("zoomed — esc/← backs out".into(), 10));
            }
        } else {
            self.flash = Some(("leaf row — nothing to zoom into".into(), 8));
        }
    }

    /// ← on a row: the zoom root un-zooms; an open branch folds; a folded
    /// or leaf row jumps to its parent.
    fn fold_or_up(&mut self) {
        let Some(key) = self.selected.clone() else { return };
        if self.zoom.last() == Some(&key) {
            self.zoom.pop();
            self.flash = Some(("zoomed out".into(), 6));
            return;
        }
        let Some((folded, has_kids, parent)) = self.row_state(&key) else { return };
        if !folded && has_kids {
            self.fold(key);
            return;
        }
        if let Some(p) = parent {
            self.selected = Some(p);
        }
    }

    /// `z`: fold every fully-settled branch (or unfold them all again).
    fn toggle_settled(&mut self) {
        let roots = model::settled_roots(&self.loaded.doc);
        if roots.is_empty() {
            self.flash = Some(("no settled branches to fold".into(), 8));
            return;
        }
        if roots.iter().all(|k| self.is_folded(k)) {
            for k in &roots {
                self.unfold(k);
            }
            self.flash = Some(("settled branches unfolded".into(), 8));
        } else {
            let n = roots.len();
            for k in roots {
                self.fold(k);
            }
            self.snap_selection();
            self.flash = Some((
                format!("folded {n} settled branch{}", if n == 1 { "" } else { "es" }),
                10,
            ));
        }
    }

    /// A fold or reload can hide the selected row: land on its nearest
    /// visible ancestor instead of pointing at nothing.
    fn snap_selection(&mut self) {
        let Some(sel) = self.selected.clone() else { return };
        let keys = self.selectable_keys();
        if keys.contains(&sel) {
            return;
        }
        for anc in model::ancestors(&self.loaded.doc, &sel) {
            if keys.contains(&anc) {
                self.selected = Some(anc);
                return;
            }
        }
        self.selected = keys.first().cloned();
    }

    /// Every row there is, nothing folded: what a search looks through.
    fn open_scene(&self) -> model::Scene {
        let opts = model::ViewOpts { folded: None, opened: None, ..self.view_opts() };
        model::build(&self.loaded.doc, self.selected.as_deref(), None, None, &opts)
    }

    /// Recompute matches for the live query; land on the first one unless
    /// the cursor already sits on a match (incremental `/` typing).
    fn search_apply(&mut self) {
        let Some(q) = self.search.clone() else {
            self.search_matches = 0;
            return;
        };
        let scene = self.open_scene();
        let matches: Vec<String> = scene
            .rows
            .iter()
            .filter(|r| r.selectable && model::row_matches(r, &q))
            .map(|r| r.key.clone())
            .collect();
        self.search_matches = matches.len();
        if matches.is_empty()
            || self.selected.as_deref().is_some_and(|s| matches.iter().any(|m| m == s))
        {
            return;
        }
        self.reveal(&matches[0]);
        self.selected = Some(matches[0].clone());
    }

    /// n/N — cycle matches of the last `/` query, wrapping.
    fn search_jump(&mut self, dir: i64) {
        let Some(q) = self.search.clone() else {
            self.flash = Some(("no search — press / first".into(), 8));
            return;
        };
        let scene = self.open_scene();
        let idxs: Vec<usize> = scene
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.selectable && model::row_matches(r, &q))
            .map(|(i, _)| i)
            .collect();
        self.search_matches = idxs.len();
        if idxs.is_empty() {
            self.flash = Some((format!("no match for /{q}"), 8));
            return;
        }
        let cur = self
            .selected
            .as_deref()
            .and_then(|s| scene.rows.iter().position(|r| r.key == s));
        let next = match (dir > 0, cur) {
            (true, Some(c)) => idxs.iter().copied().find(|&i| i > c).unwrap_or(idxs[0]),
            (true, None) => idxs[0],
            (false, Some(c)) => {
                idxs.iter().copied().rev().find(|&i| i < c).unwrap_or(*idxs.last().unwrap())
            }
            (false, None) => *idxs.last().unwrap(),
        };
        let nth = idxs.iter().position(|&i| i == next).unwrap_or(0) + 1;
        let key = scene.rows[next].key.clone();
        self.reveal(&key);
        self.selected = Some(key);
        self.flash = Some((format!("match {nth}/{}", idxs.len()), 8));
    }

    /// `f` — the run-file picker, rooted at the current file's directory.
    fn enter_picker(&mut self) {
        let base = std::path::Path::new(&self.path)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let base = base.canonicalize().unwrap_or(base);
        self.mode = Mode::Picker(picker::State::open(base));
    }

    fn poll_picker(&mut self) {
        if let Mode::Picker(st) = &mut self.mode {
            st.poll();
        }
    }

    /// Point the pane at another run file (the `f` picker chose it).
    fn open_file(&mut self, path: std::path::PathBuf) {
        picker::mru_add(&path);
        self.path = path.to_string_lossy().to_string();
        self.zoom.clear();
        self.folded.clear();
        self.opened.clear();
        self.search = None;
        self.search_matches = 0;
        self.selected = None;
        self.details_open = false;
        self.detail_scroll = 0;
        self.detail_scroll_max = 0;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| self.path.clone());
        self.flash = Some((format!("watching {name}"), 10));
        self.reload(); // a load error overwrites the flash with the reason
        self.auto_select();
    }

    /// Start on the most urgent thing, like a human would.
    fn auto_select(&mut self) {
        if self.selected.is_some() {
            return;
        }
        let scene = self.scene();
        self.selected = scene
            .queue
            .first()
            .map(|q| q.task_id.clone())
            .and_then(|tid| {
                scene
                    .rows
                    .iter()
                    .rev()
                    .find(|r| r.task_id == tid && !r.dotted && !r.retry)
                    .map(|r| r.key.clone())
            })
            .or_else(|| scene.rows.iter().find(|r| r.selectable).map(|r| r.key.clone()));
    }

    /// One key in the `f` picker: typing filters, arrows move.
    fn picker_key(&mut self, mut st: picker::State, k: event::KeyEvent) {
        use event::KeyCode::*;
        let ctrl = k.modifiers.contains(event::KeyModifiers::CONTROL);
        match k.code {
            Esc => {}
            Char('c') if ctrl => {}
            Enter => match st.current().map(|it| it.path.clone()) {
                Some(p) => self.open_file(p),
                None => self.mode = Mode::Picker(st),
            },
            Up => {
                st.step(-1);
                self.mode = Mode::Picker(st);
            }
            Down => {
                st.step(1);
                self.mode = Mode::Picker(st);
            }
            Char('p' | 'k') if ctrl => {
                st.step(-1);
                self.mode = Mode::Picker(st);
            }
            Char('n' | 'j') if ctrl => {
                st.step(1);
                self.mode = Mode::Picker(st);
            }
            Backspace => {
                st.query.pop();
                st.pos = 0;
                self.mode = Mode::Picker(st);
            }
            Char(c) if !ctrl && !k.modifiers.contains(event::KeyModifiers::ALT) => {
                st.query.push(c);
                st.pos = 0;
                self.mode = Mode::Picker(st);
            }
            _ => self.mode = Mode::Picker(st),
        }
    }

    /// One key in `/` search: typing edits the query and jumps live.
    fn search_key(&mut self, mut buf: String, k: event::KeyEvent) {
        use event::KeyCode::*;
        let ctrl = k.modifiers.contains(event::KeyModifiers::CONTROL);
        match k.code {
            Esc => {
                self.search = None;
                self.search_matches = 0;
            }
            Char('c') if ctrl => {
                self.search = None;
                self.search_matches = 0;
            }
            Enter => {
                if buf.is_empty() {
                    self.search = None;
                    self.search_matches = 0;
                } else {
                    let n = self.search_matches;
                    self.flash = Some((
                        format!("{n} match{} · n/N cycles", if n == 1 { "" } else { "es" }),
                        10,
                    ));
                }
            }
            Backspace => {
                buf.pop();
                self.search = (!buf.is_empty()).then(|| buf.clone());
                self.search_apply();
                self.mode = Mode::Search { buf };
            }
            Char(c) if !ctrl && !k.modifiers.contains(event::KeyModifiers::ALT) => {
                buf.push(c);
                self.search = Some(buf.clone());
                self.search_apply();
                self.mode = Mode::Search { buf };
            }
            _ => self.mode = Mode::Search { buf },
        }
    }

    /// A plain left release. A click selects; a double-click opens or closes
    /// what its first click was on: a phase its tasks, a task its details.
    /// The mouse never zooms.
    fn mouse_click(&mut self, col: usize, row: usize, now: Instant) {
        if row >= self.view_rows {
            return;
        }
        let first = self
            .last_click
            .take()
            .filter(|(at, line, _)| *line == row && now.duration_since(*at) < DOUBLE_CLICK);
        // the layout may have moved under the pointer since the first click,
        // so the double-click acts on what that one hit
        match first.map(|(_, _, target)| target) {
            // the message box is a button, not something to close
            Some(Some(render::HitTarget::Message)) => {}
            Some(_) if self.details_open => self.toggle_details(),
            // the arrow answered on the first click
            Some(Some(render::HitTarget::Fold(_))) => {}
            Some(Some(render::HitTarget::Row(key))) if key.starts_with("project:") => self.toggle_fold(key),
            Some(Some(render::HitTarget::Row(_) | render::HitTarget::Task(_) | render::HitTarget::Details)) => {
                self.toggle_details()
            }
            _ => {
                let target = self
                    .hits
                    .iter()
                    .find(|h| h.line == row && col >= h.x0 && col < h.x1)
                    .map(|h| h.target.clone());
                self.click(col, row);
                // a toolbar button answers every click: none is half of a
                // double-click
                use render::HitTarget::{CloseAll, Less, More, OpenAll};
                let button = matches!(target, Some(OpenAll | CloseAll | Less | More));
                self.last_click = (!button).then_some((now, row, target));
            }
        }
    }

    fn toggle_fold(&mut self, key: String) {
        if self.is_folded(&key) {
            self.unfold(&key);
        } else {
            self.fold(key);
            self.snap_selection();
        }
    }

    /// Left-click: replay (column, terminal row) against the hit regions
    /// of the frame that is actually on screen. Anything that isn't a
    /// recorded hit is dead space — a click never invents an action.
    fn click(&mut self, col: usize, row: usize) {
        if row >= self.view_rows {
            return;
        }
        let line = row;
        let target = self
            .hits
            .iter()
            .find(|h| h.line == line && col >= h.x0 && col < h.x1)
            .map(|h| h.target.clone());
        match target {
            Some(render::HitTarget::Row(key)) => self.selected = Some(key),
            // same move as tab: the queue thinks in tasks, the cursor in
            // rows — land on the task's latest real row, unfolding to it
            Some(render::HitTarget::Task(tid)) => self.jump_to_task(&tid),
            // the arrow, or a task's "tries folded" chip
            Some(render::HitTarget::Fold(key)) => self.toggle_fold(key),
            Some(render::HitTarget::Message) => self.start_message(),
            Some(render::HitTarget::OpenAll) => self.open_all(),
            Some(render::HitTarget::CloseAll) => self.close_all(),
            Some(render::HitTarget::Less) => self.step_detail(false),
            Some(render::HitTarget::More) => self.step_detail(true),
            // the dock takes a double-click, like a task row
            Some(render::HitTarget::Details) | None => {}
        }
    }

    /// Plain text of the live selection, line by line, as it looked on
    /// screen. Trailing blanks go: nobody wants the pad columns a block
    /// drag ran through.
    fn selection_text(&self, width: usize) -> String {
        let Some(sel) = self.sel else { return String::new() };
        let ((l0, _), (l1, _)) = sel.span();
        let mut out: Vec<String> = Vec::new();
        for line in l0..=l1 {
            let Some(painted) = self.frame.get(line) else { continue };
            let Some((c0, c1)) = sel.cols_on(line, width) else { continue };
            out.push(select::slice(painted, c0, c1).trim_end().to_string());
        }
        out.join("\n")
    }

    fn focus(&mut self) {
        let locator = self.selected.as_deref().and_then(|k| {
            let (_, attempt) = self.task_target()?;
            if attempt != k {
                return None;
            }
            let tasks = self.loaded.doc.tasks.as_deref()?;
            let mut matches = tasks
                .iter()
                .flat_map(|t| t.attempts.iter())
                .filter(|a| a.id.as_deref() == Some(k));
            let attempt = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            attempt.locator.as_ref().map(|l| (l.pane.clone(), l.agent.clone()))
        });
        let msg = match locator {
            None => "no live locator on this row".into(),
            Some((None, None)) => "locator names neither pane nor agent".into(),
            Some(_) if self.herdr.is_none() => "not inside herdr — cannot focus".into(),
            Some(_) if self.bg_rx.is_some() => "focus already in flight".into(),
            Some((pane, agent)) => {
                let (tx, rx) = std::sync::mpsc::channel();
                let target = pane.clone().unwrap_or_else(|| agent.clone().unwrap_or_default());
                std::thread::spawn(move || {
                    let r = match (pane, agent) {
                        (Some(p), _) => herdr::focus_pane(&p).map(|()| format!("focused {p}")),
                        (None, Some(a)) => {
                            herdr::focus_agent(&a).map(|()| format!("focused agent {a}"))
                        }
                        (None, None) => unreachable!(),
                    };
                    let _ = tx.send(r.unwrap_or_else(|e| format!("focus failed: {e}")));
                });
                self.bg_rx = Some(rx);
                format!("focusing {target}…")
            }
        };
        self.flash = Some((msg, 12));
    }

    /// Poll the in-flight focus (called every tick).
    fn poll_bg(&mut self) {
        let Some(rx) = &self.bg_rx else { return };
        match rx.try_recv() {
            Ok(msg) => {
                self.flash = Some((msg, 12));
                self.bg_rx = None;
                let run_id = self.loaded.doc.run.as_ref().and_then(|run| run.id.as_deref());
                if let Ok(messages) =
                    message::read_summaries(std::path::Path::new(&self.path), run_id)
                {
                    self.loaded.message_summaries = messages;
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.bg_rx = None;
            }
        }
    }

    /// Resolve the selected task and, when present, its current attempt.
    fn task_target(&self) -> Option<(String, String)> {
        let sel = self.selected.as_deref()?;
        if !crate::contract::valid_identity(sel)
            || self.loaded.doc.projects.iter().any(|project| {
                project.id.as_deref().is_some_and(|id| format!("project:{id}") == sel)
            })
        {
            return None;
        }
        let tasks = self.loaded.doc.tasks.as_deref()?;
        let mut found = Vec::new();
        for t in tasks {
            for attempt in &t.attempts {
                if attempt.id.as_deref() == Some(sel) {
                    found.push((t.id.clone().unwrap_or_default(), sel.to_string()));
                }
            }
            if t.id.as_deref() == Some(sel) {
                let latest = if crate::model::needs_current_stub(t) {
                    String::new()
                } else {
                    t.attempts
                        .iter()
                        .max_by_key(|a| a.n.unwrap_or(0))
                        .and_then(|a| a.id.clone())
                        .unwrap_or_default()
                };
                found.push((sel.to_string(), latest));
            }
        }
        if found.len() != 1 || !crate::contract::valid_identity(&found[0].0) {
            return None;
        }
        let attempt = found[0].1.as_str();
        if !attempt.is_empty()
            && (!crate::contract::valid_identity(attempt)
                || tasks
                    .iter()
                    .flat_map(|task| task.attempts.iter())
                    .filter(|candidate| candidate.id.as_deref() == Some(attempt))
                    .count()
                    != 1)
        {
            return None;
        }
        Some(found.remove(0))
    }

    fn start_message(&mut self) {
        let Some((target, _)) = self.task_target() else {
            self.flash = Some(("select a task or gate first".into(), 8));
            return;
        };
        if self.loaded.message_starters.is_empty() {
            self.flash = Some(("no message starters available".into(), 8));
            return;
        }
        self.mode = Mode::Message {
            draft: message::Draft::from_starter(target, &self.loaded.message_starters, 0),
        };
    }

    fn submit_message(&mut self, draft: message::Draft) {
        if self.bg_rx.is_some() {
            self.flash = Some(("another command is still in flight".into(), 10));
            self.mode = Mode::Message { draft };
            return;
        }
        let prepared = message::prepare(
            std::path::Path::new(&self.path),
            &self.loaded.doc,
            &draft.target,
            &draft.starter_id,
            &draft.text,
            draft.authority,
        );
        let submission = match prepared {
            Ok(submission) => submission,
            Err(e) => {
                self.flash = Some((e, 16));
                self.mode = Mode::Message { draft };
                return;
            }
        };
        let id = submission.id.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(message::deliver(submission));
        });
        self.bg_rx = Some(rx);
        self.flash = Some((format!("recorded {id}; queueing…"), 20));
    }

    /// One key in the contextual message composer. Starters replace the
    /// editable draft on Tab; ordinary text (including digits) remains
    /// completely free-form.
    fn message_key(&mut self, mut draft: message::Draft, k: event::KeyEvent) {
        use event::KeyCode::*;
        let ctrl = k.modifiers.contains(event::KeyModifiers::CONTROL);
        let plain = !k
            .modifiers
            .intersects(event::KeyModifiers::CONTROL | event::KeyModifiers::ALT);
        match k.code {
            Esc => {
                self.flash = Some(("message cancelled".into(), 6));
            }
            Char('c') if ctrl => {
                self.flash = Some(("message cancelled".into(), 6));
            }
            Enter => self.submit_message(draft),
            Tab | BackTab => {
                let n = self.loaded.message_starters.len();
                if n > 0 {
                    let next = if matches!(k.code, BackTab) {
                        (draft.starter + n - 1) % n
                    } else {
                        (draft.starter + 1) % n
                    };
                    draft = draft.switch_to(&self.loaded.message_starters, next);
                }
                self.mode = Mode::Message { draft };
            }
            Char('t') if ctrl => {
                draft.authority = draft.authority.toggled();
                self.mode = Mode::Message { draft };
            }
            Char('u') if ctrl => {
                draft.text.clear();
                self.mode = Mode::Message { draft };
            }
            Char('w') if ctrl => {
                while draft.text.chars().last().is_some_and(|c| c.is_whitespace()) {
                    draft.text.pop();
                }
                while draft.text.chars().last().is_some_and(|c| !c.is_whitespace()) {
                    draft.text.pop();
                }
                self.mode = Mode::Message { draft };
            }
            Backspace => {
                draft.text.pop();
                self.mode = Mode::Message { draft };
            }
            Char(c) if plain => {
                if draft.text.len() + c.len_utf8() <= message::MESSAGE_LIMIT {
                    draft.text.push(c);
                } else {
                    self.flash = Some(("message is limited to 32 KiB".into(), 8));
                }
                self.mode = Mode::Message { draft };
            }
            _ => self.mode = Mode::Message { draft },
        }
    }

    /// The modal prompt line, if any (drawn above the footer).
    fn prompt_line(&self) -> Option<String> {
        match &self.mode {
            Mode::Normal | Mode::Resume { .. } => None,
            Mode::Message { draft } => {
                let starter = self
                    .loaded
                    .message_starters
                    .get(draft.starter)
                    .map(|s| s.label.as_str())
                    .unwrap_or("Custom");
                Some(format!(
                    "message → {} · {} ({}/{}) · authority: {}\n{}▏\nenter queue · tab starter · ctrl-t authority · esc cancel · config {}",
                    draft.target,
                    starter,
                    draft.starter + 1,
                    self.loaded.message_starters.len(),
                    draft.authority.label(),
                    draft.text,
                    self.loaded.message_config_path.display(),
                ))
            }
            // the picker draws its own frame; search lives on the bottom line
            Mode::Picker(_) | Mode::Search { .. } => None,
        }
    }

    fn reload(&mut self) {
        // the frame is about to be rebuilt from a new revision; a
        // highlight anchored to the old lines would frame the wrong text
        self.sel = None;
        match load(&self.path) {
            Ok(l) => {
                self.loaded = l;
                self.refresh_resume(resume::opted_in(&self.loaded.doc));
                let stale_message = match &self.mode {
                    Mode::Message { draft } => {
                        !message::unique_task_target(&self.loaded.doc, &draft.target)
                    }
                    _ => false,
                };
                if stale_message {
                    self.mode = Mode::Normal;
                    self.flash = Some((
                        "message cancelled: target is no longer unique in this run".into(),
                        12,
                    ));
                }
                // view state that names rows survives only as long as the
                // rows do
                self.zoom.retain(|k| model::key_exists(&self.loaded.doc, k));
                self.folded.retain(|k| model::key_exists(&self.loaded.doc, k));
                let detail_target = self.selected.clone();
                self.snap_selection();
                if self.details_open && self.selected != detail_target {
                    self.details_open = false;
                    self.detail_scroll = 0;
                    self.detail_scroll_max = 0;
                    self.flash = Some(("details closed: selected row changed on reload".into(), 10));
                }
                self.update_watch();
                self.follow_team();
            }
            Err(e) => {
                self.flash = Some((e, 20));
                if self.loaded.recovery.is_some() {
                    self.loaded.recovery = Some(resume::Recovery::unavailable(resume::INVALID_RUN));
                }
                self.refresh_resume(false);
            }
        }
    }

    fn refresh_resume(&mut self, opted_in_hint: bool) {
        let mode = resume::UpdateMode::Interactive { opted_in_hint };
        self.resume_retry = None;
        match resume::update(&self.path, mode) {
            Ok(updated) => {
                self.resume_disk_error = None;
                if let Some(updated) = updated {
                    if self.loaded.recovery.is_some() || updated.output.is_some() {
                        self.loaded.recovery = Some(updated.recovery);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                self.resume_disk_error = Some("Another recovery writer is updating it.".into());
                if self.loaded.recovery.is_none() {
                    self.loaded.recovery = Some(resume::Recovery::unavailable(resume::INVALID_RUN));
                }
                self.resume_retry = Some(Instant::now() + TICK);
            }
            Err(error) => {
                self.resume_disk_error = Some(error.to_string());
                if self.loaded.recovery.is_none() {
                    self.loaded.recovery = Some(resume::Recovery::unavailable(resume::INVALID_RUN));
                }
            }
        }
    }
}

fn interactive(args: &ViewArgs) -> Result<(), String> {
    // A missing or malformed file is not fatal in the pane: start on an
    // empty scene with a banner and let the mtime watch pick the file up
    // when the producer writes it (graceful degradation).
    let initial_stamp = run_stamp(&args.path);
    let loaded = load(&args.path);
    let initial_ok = loaded.is_ok();
    let loaded = loaded.unwrap_or_else(|e| Loaded {
        doc: empty_doc(),
        banner: Some(format!("waiting for run file — {e}")),
        generated_min: None,
        chip: None,
        message_starters: message::defaults(),
        message_config_path: message::config_path(std::path::Path::new(&args.path)),
        message_summaries: Vec::new(),
        recovery: None,
    });
    if initial_ok {
        // seed the `f` picker's recent list — sibling panes see it too
        picker::mru_add(std::path::Path::new(&args.path));
    }
    let mut app = App {
        started: Instant::now(),
        animating: false,
        path: args.path.clone(),
        loaded,
        resume_disk_error: None,
        resume_retry: None,
        selected: args.select.clone(),
        queue_pos: 0,
        flash: None,
        help: false,
        scroll: 0,
        herdr: herdr::Link::start(),
        mode: Mode::Normal,
        bg_rx: None,
        hits: Vec::new(),
        view_rows: 0,
        page_rows: 0,
        details_open: false,
        detail_scroll: 0,
        detail_scroll_max: 0,
        detail_page_rows: 0,
        frame: Vec::new(),
        sel: None,
        painted: Vec::new(),
        zoom: Vec::new(),
        folded: std::collections::HashSet::new(),
        opened: std::collections::HashSet::new(),
        detail: model::Detail::Normal,
        search: None,
        search_matches: 0,
        last_click: None,
        band_hidden: false,
        lift: 0,
        team_hidden: false,
        team_live: None,
        herdr_session: args.herdr_session.clone(),
        alert_settings: args.alerts,
        alerts: None,
        alert_rx: None,
        markers: None,
        marker_source: marker::cli,
    };
    if initial_ok {
        app.refresh_resume(resume::opted_in(&app.loaded.doc));
    } else {
        app.reload();
    }
    app.update_watch();
    app.tick_alerts();
    app.follow_team();
    app.auto_select();

    let mut stdout = std::io::stdout();
    terminal::enable_raw_mode().map_err(|e| e.to_string())?;
    // bracketed paste makes a multi-line paste ONE event the text prompt
    // can absorb whole, instead of a key stream whose embedded newline
    // finalizes the intent and whose tail answers the confirm gate (F3)
    execute!(
        stdout,
        terminal::EnterAlternateScreen,
        cursor::Hide,
        event::EnableBracketedPaste,
        event::EnableMouseCapture
    )
    .map_err(|e| e.to_string())?;
    let result = event_loop(&mut app, &mut stdout, initial_stamp);
    let _ = execute!(
        stdout,
        event::DisableMouseCapture,
        event::DisableBracketedPaste,
        cursor::Show,
        terminal::LeaveAlternateScreen
    );
    let _ = terminal::disable_raw_mode();
    // quitting: put every pane label back
    app.markers = None;
    result
}

type RunStamp = (SystemTime, Option<SystemTime>, u64);

fn run_stamp(path: &str) -> Option<RunStamp> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.created().ok(), metadata.len()))
}

fn event_loop(
    app: &mut App,
    stdout: &mut std::io::Stdout,
    mut last_stamp: Option<RunStamp>,
) -> Result<(), String> {
    let mut watched_path = app.path.clone();
    let mut config_path = message::config_path(std::path::Path::new(&app.path));
    let mut journal_path = message::journal_path(std::path::Path::new(&app.path));
    let sidecar_mtime = |path: &std::path::Path| {
        std::fs::metadata(path).and_then(|m| m.modified()).ok()
    };
    let mut last_config_mtime = sidecar_mtime(&config_path);
    let mut last_journal_mtime = sidecar_mtime(&journal_path);
    loop {
        // A deletion or an atomic replacement with an older timestamp is
        // also a change. Invalidate recovery even when the graph retains
        // the last parseable document.
        let stamp = run_stamp(&app.path);
        if stamp != last_stamp {
            last_stamp = stamp;
            app.reload();
        } else if app.resume_retry.is_some_and(|at| Instant::now() >= at) {
            app.refresh_resume(resume::opted_in(&app.loaded.doc));
        }
        app.poll_bg();
        app.poll_picker();
        app.sync_team_source();
        app.tick_alerts();
        draw(app, stdout)?;
        if wait_for_input(app, stdout)? {
            match event::read().map_err(|e| e.to_string())? {
                event::Event::Key(k) if k.kind != event::KeyEventKind::Release => {
                    use event::KeyCode::*;
                    // a keystroke moves on: the highlight belongs to the
                    // mouse gesture that made it
                    app.sel = None;
                    // modal keys first: while typing, 'q' is a letter
                    match std::mem::replace(&mut app.mode, Mode::Normal) {
                        Mode::Picker(st) => {
                            app.picker_key(st, k);
                            continue;
                        }
                        Mode::Search { buf } => {
                            app.search_key(buf, k);
                            continue;
                        }
                        Mode::Message { draft } => {
                            app.message_key(draft, k);
                            continue;
                        }
                        Mode::Resume { scroll } => {
                            let next = match k.code {
                                Esc | Char('R') => continue,
                                Char('q') => return Ok(()),
                                Char('c') if k.modifiers.contains(event::KeyModifiers::CONTROL) => return Ok(()),
                                Char('j') | Down => scroll.saturating_add(1),
                                Char('k') | Up => scroll.saturating_sub(1),
                                _ => scroll,
                            };
                            app.mode = Mode::Resume { scroll: next };
                            continue;
                        }
                        Mode::Normal => {}
                    }
                    let ctrl = k.modifiers.contains(event::KeyModifiers::CONTROL);
                    if k.code == Char('c') && ctrl {
                        return Ok(());
                    }
                    if k.code == Char('R') && !app.help && app.loaded.recovery.is_some() {
                        app.mode = Mode::Resume { scroll: 0 };
                        continue;
                    }
                    if app.details_open && !app.help {
                        match k.code {
                            Char('q') => return Ok(()),
                            Char('d') if ctrl => {
                                app.move_detail(app.detail_page_rows.max(1) as i64)
                            }
                            Char('u') if ctrl => {
                                app.move_detail(-((app.detail_page_rows.max(1)) as i64))
                            }
                            PageDown => app.move_detail(app.detail_page_rows.max(1) as i64),
                            PageUp => app.move_detail(-((app.detail_page_rows.max(1)) as i64)),
                            Esc | Char('d') => app.toggle_details(),
                            Char('j') | Down => app.move_detail(1),
                            Char('k') | Up => app.move_detail(-1),
                            Char('g') | Home => app.detail_scroll = 0,
                            Char('G') | End => app.detail_scroll = app.detail_scroll_max,
                            Enter => app.focus(),
                            Char('m') => app.start_message(),
                            Char('p') => app.toggle_band(),
                            Char('y') => {
                                if let Some(key) = app.selected.clone() {
                                    write!(stdout, "{}", select::osc52(&key))
                                        .map_err(|e| e.to_string())?;
                                    stdout.flush().map_err(|e| e.to_string())?;
                                    app.flash = Some((format!("copied {key}"), 8));
                                }
                            }
                            Char('?') => app.help = true,
                            _ => {}
                        }
                        continue;
                    }
                    match k.code {
                        Char('q') => return Ok(()),
                        Esc => {
                            if app.help {
                                app.help = false;
                            } else if app.zoom.pop().is_some() {
                                app.flash = Some(("zoomed out".into(), 6));
                            } else {
                                return Ok(());
                            }
                        }
                        // In normal mode ctrl-u pages; the composer handles
                        // the same chord earlier as clear-line.
                        Char('d') if ctrl => app.move_sel((app.page_rows / 2).max(1) as i64),
                        Char('u') if ctrl => app.move_sel(-((app.page_rows / 2).max(1) as i64)),
                        Char('j') | Down => app.move_sel(1),
                        Char('k') | Up => app.move_sel(-1),
                        Char('g') => {
                            let keys = app.selectable_keys();
                            if let Some(f) = keys.first() {
                                app.selected = Some(f.clone());
                                app.lift = usize::MAX; // the very top
                            }
                        }
                        Char('G') => {
                            let keys = app.selectable_keys();
                            if let Some(l) = keys.last() {
                                app.selected = Some(l.clone());
                            }
                        }
                        Right | Char('l') => {
                            if let Some(key) = app.selected.clone() {
                                app.open_or_zoom(key);
                            }
                        }
                        Left | Char('h') => app.fold_or_up(),
                        Char('z') => app.toggle_settled(),
                        Char('d') => app.toggle_details(),
                        Char('f') => app.enter_picker(),
                        Char('/') => {
                            app.search_matches = 0;
                            app.mode = Mode::Search { buf: String::new() };
                        }
                        Char('n') => app.search_jump(1),
                        Char('N') => app.search_jump(-1),
                        Char('y') => {
                            if let Some(key) = app.selected.clone() {
                                write!(stdout, "{}", select::osc52(&key))
                                    .map_err(|e| e.to_string())?;
                                stdout.flush().map_err(|e| e.to_string())?;
                                app.flash = Some((format!("copied {key}"), 8));
                            }
                        }
                        Tab => app.cycle_queue(),
                        Enter => app.focus(),
                        Char('r') => {
                            app.reload();
                            app.flash = Some(("reloaded".into(), 6));
                        }
                        Char('?') => app.help = !app.help,
                        Char('m') => app.start_message(),
                        Char('p') => app.toggle_band(),
                        Char('t') => {
                            app.team_hidden = !app.team_hidden;
                            let word = if app.team_hidden { "hidden" } else { "shown" };
                            app.flash = Some((format!("team {word}"), 6));
                        }
                        Char(c) if !ctrl => {
                            app.view_key(c);
                        }
                        _ => {}
                    }
                }
                event::Event::Paste(s) => {
                    // a paste is text for the text prompt and NOTHING
                    // else: never a stream of keys a confirm gate could
                    // mistake for a decision. Newlines
                    // become spaces — one paste, one line, no hidden
                    // Enter riding along.
                    let clean = || {
                        s.chars()
                            .map(|c| if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c })
                            .filter(|c| !c.is_control())
                            .collect::<String>()
                    };
                    let clean = clean();
                    if let Mode::Message { draft } = &mut app.mode {
                        let remaining = message::MESSAGE_LIMIT.saturating_sub(draft.text.len());
                        let end = clean
                            .char_indices()
                            .map(|(i, _)| i)
                            .take_while(|&i| i <= remaining)
                            .last()
                            .unwrap_or(0);
                        let end = if clean.len() <= remaining { clean.len() } else { end };
                        draft.text.push_str(&clean[..end]);
                        if end < clean.len() {
                            app.flash = Some(("message paste truncated at 32 KiB".into(), 8));
                        }
                    }
                }
                event::Event::Mouse(m) => {
                    use event::{MouseButton, MouseEventKind};
                    let (col, row) = (m.column as usize, m.row as usize);
                    if matches!(app.mode, Mode::Resume { .. }) {
                        continue;
                    }
                    let normal = matches!(app.mode, Mode::Normal);
                    match m.kind {
                        // press → drag → release IS the selection in every
                        // mode. The mouse cannot submit the composer.
                        MouseEventKind::Down(MouseButton::Left) => {
                            app.sel = (row < app.view_rows)
                                .then(|| select::Sel::new(row, col));
                        }
                        MouseEventKind::Drag(MouseButton::Left) => {
                            if let Some(sel) = app.sel.as_mut() {
                                sel.to(row.min(app.view_rows.saturating_sub(1)), col);
                            }
                        }
                        MouseEventKind::Up(MouseButton::Left) => {
                            let dragged = app.sel.is_some_and(|s| s.dragged);
                            if dragged {
                                // herdr's contract with the user: let go of
                                // a selection and it is on the clipboard
                                let (w, _) = terminal::size().map_err(|e| e.to_string())?;
                                let text = app.selection_text(w as usize);
                                if !text.is_empty() {
                                    write!(stdout, "{}", select::osc52(&text))
                                        .map_err(|e| e.to_string())?;
                                    let n = text.lines().count();
                                    let unit = if n == 1 { "line" } else { "lines" };
                                    app.flash = Some((format!("copied {n} {unit}"), 8));
                                }
                            } else if normal {
                                // a plain click: interactive rows select,
                                // everything else just drops the highlight
                                if app.help {
                                    app.help = false;
                                } else {
                                    app.mouse_click(col, row, Instant::now());
                                }
                                app.sel = None;
                            } else {
                                app.sel = None;
                            }
                        }
                        MouseEventKind::ScrollDown if normal && !app.help => {
                            app.sel = None;
                            if app.details_open {
                                app.move_detail(1);
                            } else {
                                app.move_sel(1);
                            }
                        }
                        MouseEventKind::ScrollUp if normal && !app.help => {
                            app.sel = None;
                            if app.details_open {
                                app.move_detail(-1);
                            } else {
                                app.move_sel(-1);
                            }
                        }
                        _ => {}
                    }
                }
                event::Event::Resize(_, _) => {
                    // a resize is the one moment the screen can hold
                    // garbage we did not put there: repaint unconditionally
                    app.painted.clear();
                }
                _ => {}
            }
        }
        // The file picker can switch runs without restarting the loop; move
        // all three watches (run, prompt config, message journal) together.
        if app.path != watched_path {
            watched_path = app.path.clone();
            config_path = message::config_path(std::path::Path::new(&app.path));
            journal_path = message::journal_path(std::path::Path::new(&app.path));
            last_stamp = run_stamp(&app.path);
            app.reload();
            last_config_mtime = sidecar_mtime(&config_path);
            last_journal_mtime = sidecar_mtime(&journal_path);
        }
        let config_mtime = sidecar_mtime(&config_path);
        let journal_mtime = sidecar_mtime(&journal_path);
        if config_mtime != last_config_mtime || journal_mtime != last_journal_mtime {
            last_config_mtime = config_mtime;
            last_journal_mtime = journal_mtime;
            app.reload();
        }
        if let Some((_, ttl)) = &mut app.flash {
            if *ttl == 0 {
                app.flash = None;
            } else {
                *ttl -= 1;
            }
        }
    }
}

/// One frame of the working mark. A spinner cycle is eight of them (1.2 s),
/// and a group's arrow changes colour every third.
const ANIM_STEP: Duration = Duration::from_millis(150);

/// The animation step after `elapsed`, or none with the `*` glyph override.
fn animation_step(working_glyph: char, elapsed: Duration) -> Option<usize> {
    (working_glyph != '*').then(|| (elapsed.as_millis() / ANIM_STEP.as_millis()) as usize)
}

/// The event loop's tick: input, file watches and flash lifetimes run at
/// this cadence.
const TICK: Duration = Duration::from_millis(300);

/// Wait one tick for input. With neither a live team nor a moving mark this
/// is one plain poll, as before. Otherwise the wait is sliced, and a fresh
/// live result or the next animation step is drawn without ending the tick
/// (flash lifetimes and file watches keep their cadence). Worst case from a
/// Herdr state change to the screen on the CLI poller: the wait for the
/// next read (0.4 s), the read (at most 0.35 s, else it counts as a failed
/// read) and one slice (0.05 s) plus the draw, about 0.8 s.
fn wait_for_input(app: &mut App, stdout: &mut std::io::Stdout) -> Result<bool, String> {
    if app.team_live.is_none() && !app.animating {
        return event::poll(TICK).map_err(|e| e.to_string());
    }
    let deadline = Instant::now() + TICK;
    let step = |app: &App| app.started.elapsed().as_millis() / ANIM_STEP.as_millis();
    let mut seen = app.team_generation();
    let mut drawn_step = step(app);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(false);
        }
        let mut slice = left;
        if app.team_live.is_some() {
            slice = slice.min(team::WAKE_SLICE);
        }
        if app.animating {
            let into = app.started.elapsed().as_millis() % ANIM_STEP.as_millis();
            slice = slice.min(ANIM_STEP - Duration::from_millis(into as u64));
        }
        if event::poll(slice).map_err(|e| e.to_string())? {
            return Ok(true);
        }
        let now = app.team_generation();
        let now_step = step(app);
        if now != seen {
            seen = now;
            app.tick_alerts();
        } else if !app.animating || now_step == drawn_step {
            continue;
        }
        drawn_step = now_step;
        draw(app, stdout)?;
    }
}

/// Viewport start inside one independently scrollable region. The caller
/// passes the graph's length, not the length of the entire composed frame:
/// detail and footer rows are docks, not scrollback.
#[cfg(test)]
fn viewport_start(
    frame_len: usize,
    visible: usize,
    sel_line: Option<usize>,
    scroll: usize,
) -> usize {
    viewport_start_span(frame_len, visible, sel_line.map(|s| (s, s + 1)), scroll)
}

/// [`viewport_start`] for a selection that spans `[first, end)` lines (a
/// wrapped row): its last line is brought on screen, then its first, so a
/// block taller than the viewport shows its start.
fn viewport_start_span(
    frame_len: usize,
    visible: usize,
    sel: Option<(usize, usize)>,
    scroll: usize,
) -> usize {
    let mut s = scroll;
    if let (Some((first, end)), true) = (sel, visible > 0) {
        let last = end.max(first + 1) - 1;
        if last >= s + visible {
            s = last + 1 - visible;
        }
        if first < s {
            s = first;
        }
    }
    if frame_len > visible { s.min(frame_len - visible) } else { 0 }
}

const MIN_GRAPH_ROWS: usize = 3;

enum ScreenLine {
    Frame(usize),
    Generated(String),
}

struct ScreenFrame {
    lines: Vec<String>,
    hits: Vec<render::Hit>,
    /// First frame line of the scrolled graph rows (after the pinned run
    /// header when it is pinned).
    graph_start: usize,
    /// Screen rows of the whole graph region, pinned header included.
    graph_rows: usize,
    /// Screen rows that scroll: `graph_rows` less the pinned header. Page
    /// navigation moves by these.
    body_rows: usize,
    /// The lift that was applied.
    lift: usize,
    detail_scroll: usize,
    detail_scroll_max: usize,
    detail_page_rows: usize,
    /// An animated mark is on screen.
    animated: bool,
}

/// When a producer-controlled detail value is taller than the terminal can
/// physically display, preserve the card heading and tail and make the
/// omission explicit. Ordinary cards are never shortened: this path is only
/// reached after the dock has claimed every row except a small graph context
/// and the fixed footer.
fn detail_omission_line(width: usize, hidden: usize) -> String {
    let cw = width.saturating_sub(1);
    if cw < 8 {
        return style::paint("…", style::Style::dim(style::MUTED));
    }
    let mut line = style::Line::new(cw);
    line.put(0, "│ ", style::Style::fg(style::RULE));
    let unit = if hidden == 1 { "row" } else { "rows" };
    line.put(
        2,
        &format!("… {hidden} more detail {unit} · enlarge pane to reveal"),
        style::Style::dim(style::MUTED),
    );
    line.put(cw.saturating_sub(2), " │", style::Style::fg(style::RULE));
    line.render(None, true)
}

fn fit_detail(
    start: usize,
    end: usize,
    budget: usize,
    width: usize,
) -> Vec<ScreenLine> {
    let all: Vec<usize> = (start..end).collect();
    if all.len() <= budget {
        return all.into_iter().map(ScreenLine::Frame).collect();
    }
    if budget == 0 {
        return Vec::new();
    }

    // compose() prefixes a real selection card with one breathing row. If
    // the dock is constrained, spend the row on information instead.
    let card = if all.len() > 1 { &all[1..] } else { &all[..] };
    match budget {
        1 => vec![ScreenLine::Frame(card[0])],
        2 => vec![ScreenLine::Frame(card[0]), ScreenLine::Frame(*card.last().unwrap())],
        _ => {
            let tail_n = if budget >= 4 { 2 } else { 1 };
            let head_n = budget.saturating_sub(tail_n + 1).max(1);
            let head_n = head_n.min(card.len().saturating_sub(tail_n));
            let tail_start = card.len().saturating_sub(tail_n).max(head_n);
            let mut planned = card[..head_n]
                .iter()
                .copied()
                .map(ScreenLine::Frame)
                .collect::<Vec<_>>();
            let hidden = tail_start.saturating_sub(head_n);
            planned.push(ScreenLine::Generated(detail_omission_line(width, hidden)));
            planned.extend(card[tail_start..].iter().copied().map(ScreenLine::Frame));
            planned.truncate(budget);
            planned
        }
    }
}

fn detail_position_line(width: usize, first: usize, last: usize, total: usize) -> String {
    let cw = width.saturating_sub(1);
    let mut line = style::Line::new(cw);
    let above = first > 1;
    let below = last < total;
    let arrows = match (above, below) {
        (true, true) => "↑↓",
        (true, false) => "↑",
        (false, true) => "↓",
        (false, false) => "",
    };
    line.put(
        2.min(cw),
        &format!("details {first}–{last}/{total} {arrows}"),
        style::Style::dim(style::MUTED),
    );
    line.render(None, true)
}

/// Scroll only the explanatory body. The identity heading and action/closing
/// rows stay fixed so the user never loses either orientation or escape
/// affordances while reading a long receipt.
fn scroll_detail(
    frame: &render::Frame,
    start: usize,
    end: usize,
    budget: usize,
    width: usize,
    requested: usize,
) -> (Vec<ScreenLine>, usize, usize, usize) {
    if budget == 0 {
        return (Vec::new(), 0, 0, 0);
    }
    let len = end.saturating_sub(start);
    if len <= budget {
        let mut lines = (start..end).map(ScreenLine::Frame).collect::<Vec<_>>();
        while lines.len() < budget {
            lines.push(ScreenLine::Generated(String::new()));
        }
        return (lines, 0, 0, len.saturating_sub(3));
    }
    if budget < 5 || len < 3 {
        let mut lines = fit_detail(start, end, budget, width);
        while lines.len() < budget {
            lines.push(ScreenLine::Generated(String::new()));
        }
        return (lines, 0, 0, 0);
    }

    let action = (start + 1..end)
        .rev()
        .find(|line| {
            frame
                .lines
                .get(*line)
                .is_some_and(|text| text.contains("[m] message"))
        });
    let tail_start = action.unwrap_or_else(|| end.saturating_sub(1));
    let tail_len = end.saturating_sub(tail_start);
    let fixed = 2 + tail_len; // heading + position + action/border tail
    if fixed >= budget || tail_start <= start {
        let mut lines = fit_detail(start, end, budget, width);
        while lines.len() < budget {
            lines.push(ScreenLine::Generated(String::new()));
        }
        return (lines, 0, 0, 0);
    }

    let body_start = start + 1;
    let body_len = tail_start.saturating_sub(body_start);
    let body_rows = budget - fixed;
    let max_scroll = body_len.saturating_sub(body_rows);
    let scroll = requested.min(max_scroll);
    let visible_body = body_len.saturating_sub(scroll).min(body_rows);
    let first = if body_len == 0 { 0 } else { scroll + 1 };
    let last = scroll + visible_body;

    let mut lines = Vec::with_capacity(budget);
    lines.push(ScreenLine::Frame(start));
    lines.push(ScreenLine::Generated(detail_position_line(width, first, last, body_len)));
    lines.extend(
        (body_start + scroll..body_start + scroll + visible_body).map(ScreenLine::Frame),
    );
    while lines.len() + tail_len < budget {
        lines.push(ScreenLine::Generated(String::new()));
    }
    lines.extend((tail_start..end).map(ScreenLine::Frame));
    lines.truncate(budget);
    (lines, scroll, max_scroll, body_rows)
}

/// Materialize the terminal screen from the renderer's semantic regions.
/// The graph scrolls; selected-item detail and the command footer remain
/// fixed at the bottom. This is deliberately a second phase after horizontal
/// composition: terminal width determines wrapping, then terminal height
/// determines region allocation.
#[cfg(test)]
fn screen_frame(
    frame: &render::Frame,
    visible: usize,
    width: usize,
    scroll: usize,
) -> ScreenFrame {
    screen_frame_mode(frame, visible, width, scroll, false, 0)
}

/// The footer's Herdr indicator from the socket link (`None` outside
/// Herdr) and the CLI poll's state (`None` without a poller). The poll
/// counts only while it reads Herdr: with states (`agents`), or failing
/// (`record_only`); a poller that reads git alone says nothing.
fn link_indicator(socket: Option<bool>, polled: Option<&team::Live>) -> Option<bool> {
    let poll = polled.and_then(|p| match (&p.agents, p.record_only) {
        (Some(_), _) => Some(true),
        (None, true) => Some(false),
        (None, false) => None,
    });
    match (socket, poll) {
        (None, None) => None,
        (s, p) => Some(s == Some(true) || p == Some(true)),
    }
}

/// Rows the summary band may take on a pane with `visible` rows and still
/// be pinned: at most a third of the pane, and never rows the graph needs. Compact mode keeps
/// the title, spacer, `MIN_GRAPH_ROWS` graph rows, the `inspector` rows
/// (four, more in narrow panes) and the `footer` rows. Focus mode keeps the title, spacer, the six-row
/// causal lens, its five-row minimum detail, the rule and the `footer` rows;
/// when they do not fit, the band goes before the lens loses a row. A taller
/// band is never shortened: in browse mode it scrolls with the graph.
fn band_budget(visible: usize, details_open: bool, inspector: usize, footer: usize) -> usize {
    let reserved = if details_open {
        2 + 6 + 5 + 1 + footer
    } else {
        2 + MIN_GRAPH_ROWS + inspector + footer
    };
    (visible / 3).min(visible.saturating_sub(reserved))
}

/// Rows the cockpit's team section may take on a pane with `visible` rows
/// once the band has `band` rows: at most a third of the pane, and never
/// the title, spacer, `MIN_GRAPH_ROWS` graph rows, the `inspector` rows
/// or the `footer` rows.
fn team_budget(visible: usize, band: usize, inspector: usize, footer: usize) -> usize {
    // one row of the section is the blank line before it
    (visible / 3)
        .min(visible.saturating_sub(2 + band + MIN_GRAPH_ROWS + inspector + footer))
        .saturating_sub(1)
}

/// Compose the frame, and compose it again with the queue's entries capped
/// where the sidecar's right column does not fit the graph rows that this
/// frame leaves it.
fn compose_fitted(
    scene: &mut model::Scene,
    visible: usize,
    width: usize,
    compose: impl Fn(&model::Scene) -> render::Frame,
) -> render::Frame {
    let frame = compose(scene);
    if frame.column_end == 0 {
        return frame;
    }
    // the dock and the footer decide the graph's rows; the queue does not
    let rows = screen_frame_lifted(&frame, visible, width, 0, false, 0, 0).graph_rows;
    if frame.column_end <= rows {
        return frame;
    }
    scene.column_rows = Some(rows);
    compose(scene)
}

/// Two releases on one line within this make a double-click.
const DOUBLE_CLICK: Duration = Duration::from_millis(450);

/// The most rows the browse dock takes on a pane with `visible` rows: a
/// quarter of it, so that a long note does not push the list away.
fn dock_cap(visible: usize) -> usize {
    (visible / 4).max(4)
}

/// What the row budgets of a frame depend on.
struct Budgets<'a> {
    banner: Option<&'a str>,
    stale: Option<i64>,
    /// Terminal height and width.
    h: usize,
    w: usize,
    band_on: bool,
    details_open: bool,
    /// No prompt, search or picker is open.
    normal: bool,
    /// Rows of the key footer (`render::footer_lines`): it wraps when it
    /// does not fit on one line.
    footer_rows: usize,
}

/// Set the band's and the team's row budgets on `scene` for a terminal of
/// `h` × `w`. A wrapped title or banner takes its real rows from the pane,
/// and narrow panes reserve their taller browse inspector.
fn set_budgets(scene: &mut model::Scene, b: Budgets<'_>) {
    let banner_rows = b.banner.map_or(0, |text| render::banner_lines(text, b.w).len());
    let header_rows = render::header_lines(scene, b.stale, b.w).len().max(1);
    let pane_rows = b.h.saturating_sub(banner_rows + header_rows);
    // the band is budgeted for the usual dock, so it does not pin and
    // unpin as the selection moves
    let inspector_rows = render::INSPECTOR_ROWS;
    // browse mode draws a blank line above the footer; focus draws a rule
    let footer_rows = b.footer_rows + usize::from(!b.details_open);
    let resume_rows = scene.recovery.as_ref().map_or(0, |recovery| {
        render::resume_lines(recovery, scene.recovery_disk_error.as_deref(), b.w).len() + 1
    });
    let purpose_rows = if b.band_on { render::band_height(scene, b.w) } else { 0 };
    // Keep the recovery section beside the purpose when there is space for
    // the graph, inspector, and team as well. R always opens the full text.
    let graph_reserve = scene.rows.len().min(MIN_GRAPH_ROWS);
    // Two rows separate the header and toolbar. Keep room for the team
    // to dock with at least its heading where the graph has no sidecar.
    let team_reserve = usize::from(scene.team.is_some() && b.w < render::FOLD_WIDTH) * 2;
    let reserve = purpose_rows + graph_reserve + inspector_rows + footer_rows + 2 + team_reserve;
    scene.recovery_expanded = b.normal && !b.details_open && resume_rows > 0
        && pane_rows.saturating_sub(reserve) >= resume_rows;
    let pane_rows = pane_rows.saturating_sub(if scene.recovery_expanded { resume_rows } else { 0 });
    let budget = band_budget(pane_rows, b.details_open, inspector_rows, footer_rows);
    scene.band_rows = Some(if !b.band_on || !b.normal {
        0
    } else if b.details_open {
        budget
    } else {
        // zero would hide it: too short to pin only means it scrolls
        budget.max(1)
    });
    scene.team_rows = if b.w >= render::FOLD_WIDTH && !b.details_open {
        None
    } else if b.details_open || !b.normal {
        Some(0)
    } else {
        // only a pinned band takes rows away from the team
        let band = render::band_height(scene, b.w);
        let pinned = if band <= scene.band_rows.unwrap_or(usize::MAX) { band } else { 0 };
        Some(team_budget(pane_rows, pinned, inspector_rows, footer_rows))
    };
}

/// Graph rows in `body_rows` screen lines: wrapped rows take several
/// lines, so a half page moves the cursor by rows that fit, not by lines.
fn rows_per_page(frame: &render::Frame, body_rows: usize) -> usize {
    let Some(&first) = frame.row_starts.first() else { return body_rows };
    let lines = frame.row_end.saturating_sub(first).max(1);
    (body_rows * frame.row_starts.len() / lines).clamp(1, body_rows.max(1))
}

#[cfg(test)]
fn screen_frame_mode(
    frame: &render::Frame,
    visible: usize,
    width: usize,
    scroll: usize,
    details_open: bool,
    detail_scroll: usize,
) -> ScreenFrame {
    screen_frame_lifted(frame, visible, width, scroll, details_open, detail_scroll, 0)
}

/// `lift` scrolls above the first row, see [`App::move_sel`].
fn screen_frame_lifted(
    frame: &render::Frame,
    visible: usize,
    width: usize,
    scroll: usize,
    details_open: bool,
    detail_scroll: usize,
    lift: usize,
) -> ScreenFrame {
    if visible == 0 {
        return ScreenFrame {
            lines: Vec::new(),
            hits: Vec::new(),
            graph_start: 0,
            graph_rows: 0,
            body_rows: 0,
            lift: 0,
            detail_scroll: 0,
            detail_scroll_max: 0,
            detail_page_rows: 0,
            animated: false,
        };
    }

    let graph_end = frame.graph_end.min(frame.lines.len());
    let team_end = frame.team_end.clamp(graph_end, frame.lines.len());
    let detail_end = frame.detail_end.clamp(team_end, frame.lines.len());
    let footer_len = frame.lines.len().saturating_sub(detail_end);
    let footer_take = footer_len.min(visible);
    let footer_start = frame.lines.len().saturating_sub(footer_take);
    let remaining = visible.saturating_sub(footer_take);

    let detail_len = detail_end.saturating_sub(team_end);
    let team_len = team_end.saturating_sub(graph_end);
    let (graph_rows, team_take, detail_take) = if details_open {
        // Focus mode makes one deliberate, terminal-sized transition. Its
        // boundary is independent of content length and selection.
        let min_detail = 5.min(remaining);
        let graph_rows = graph_end.min(remaining.saturating_sub(min_detail));
        (graph_rows, 0, remaining.saturating_sub(graph_rows))
    } else {
        // The team section docks above the detail dock with what the graph
        // reserve and the inspector leave; the view budgets it to fit.
        let graph_reserve = graph_end.min(MIN_GRAPH_ROWS).min(remaining);
        let spare = remaining.saturating_sub(graph_reserve);
        // the browse dock starts with its titled rule: past its two rows it
        // takes only what the team leaves, and never much of the pane
        let detail_budget = if frame.lines.get(team_end).is_some_and(|l| !l.is_empty()) {
            spare.saturating_sub(team_len).min(dock_cap(visible)).max(render::INSPECTOR_ROWS.min(spare))
        } else {
            spare
        };
        let detail_take = detail_len.min(detail_budget);
        let team_take = team_len.min(spare - detail_take);
        (remaining.saturating_sub(detail_take + team_take), team_take, detail_take)
    };
    // When a summary band is drawn, the run header (title, banner, band,
    // spacer) stays pinned while the graph rows under it scroll, as long as at least
    // `MIN_GRAPH_ROWS` rows are left to scroll; on a pane too short for
    // that, the header scrolls with the graph as before. Focus mode keeps
    // its own fixed lens and never pins.
    let header = frame.header_end.min(graph_end);
    let pinned = if !details_open && header > 0 && graph_rows >= header + MIN_GRAPH_ROWS.min(graph_end - header) {
        header
    } else {
        0
    };
    let body_rows = graph_rows - pinned;
    let graph_start = if details_open {
        // The causal lens is the final six graph rows. On very short panes,
        // sacrifice the run heading/spacer before sacrificing either side of
        // the selected node; the user opened this mode to see inputs *and*
        // outputs together.
        graph_end.saturating_sub(graph_rows)
    } else {
        let sel = frame.sel_line.and_then(|first| {
            let end = frame.sel_end.unwrap_or(first + 1).max(first + 1);
            Some((first.checked_sub(pinned)?, end.saturating_sub(pinned)))
        });
        pinned + viewport_start_span(graph_end - pinned, body_rows, sel, scroll.saturating_sub(pinned))
    };
    // A header that is not pinned has scrolled away. On the first
    // row the view starts as high as it can while showing that row, so the
    // plan comes back; `lift` goes further up when the plan alone fills it.
    let at_top = !details_open
        && pinned == 0
        && frame.toolbar.is_some()
        && frame.sel_line.is_some()
        && frame.sel_line == frame.row_starts.first().copied();
    let (graph_start, lift) = if at_top {
        let sel = frame.sel_line.map(|first| (first, frame.sel_end.unwrap_or(first + 1)));
        let settled = viewport_start_span(graph_end, body_rows, sel, 0);
        (settled - lift.min(settled), lift.min(settled))
    } else {
        (graph_start, 0)
    };

    // The toolbar stays: once it has scrolled off, it takes the first row.
    let stuck = frame
        .toolbar
        .filter(|&at| !details_open && pinned == 0 && graph_start > at && graph_rows > MIN_GRAPH_ROWS);
    let (graph_start, body_rows) = if stuck.is_some() {
        let sel = frame.sel_line.map(|first| (first, frame.sel_end.unwrap_or(first + 1)));
        (viewport_start_span(graph_end, body_rows - 1, sel, graph_start), body_rows - 1)
    } else {
        (graph_start, body_rows)
    };

    let mut planned = Vec::with_capacity(visible);
    planned.extend((0..pinned).chain(stuck).map(ScreenLine::Frame));
    planned.extend(
        (graph_start..graph_end)
            .take(body_rows)
            .map(ScreenLine::Frame),
    );
    while planned.len() < graph_rows {
        planned.push(ScreenLine::Generated(String::new()));
    }
    planned.extend((graph_end..team_end).take(team_take).map(ScreenLine::Frame));
    let (detail_lines, detail_scroll, detail_scroll_max, detail_page_rows) = if details_open {
        scroll_detail(frame, team_end, detail_end, detail_take, width, detail_scroll)
    } else if frame.lines.get(team_end).is_some_and(String::is_empty) {
        (fit_detail(team_end, detail_end, detail_take, width), 0, 0, 0)
    } else {
        // the browse dock reads from its titled rule down
        let mut dock: Vec<ScreenLine> = (team_end..detail_end).take(detail_take).map(ScreenLine::Frame).collect();
        if detail_take < detail_end - team_end && detail_take > render::INSPECTOR_ROWS {
            let more = style::Style::dim(style::MUTED);
            // indented like the dock's text, less where that would reach the
            // last cell
            let hint = "↓ d shows the rest";
            let indent = width.saturating_sub(1 + hint.chars().count()).min(3);
            dock[detail_take - 1] = ScreenLine::Generated(style::paint(&format!("{:indent$}{hint}", ""), more));
        }
        (dock, 0, 0, 0)
    };
    planned.extend(detail_lines);
    planned.extend((footer_start..frame.lines.len()).map(ScreenLine::Frame));

    let mut source_to_screen = vec![None; frame.lines.len()];
    for (screen_line, source) in planned.iter().enumerate() {
        let ScreenLine::Frame(source_line) = source else { continue };
        if let Some(slot) = source_to_screen.get_mut(*source_line) {
            *slot = Some(screen_line);
        }
    }
    let hits = frame
        .hits
        .iter()
        .filter_map(|hit| {
            let screen_line = source_to_screen.get(hit.line).copied().flatten()?;
            let mut hit = hit.clone();
            hit.line = screen_line;
            Some(hit)
        })
        .collect();
    let animated = frame.animated.iter().any(|&line| source_to_screen.get(line).copied().flatten().is_some());
    let lines = planned
        .into_iter()
        .map(|line| match line {
            ScreenLine::Frame(i) => frame.lines.get(i).cloned().unwrap_or_default(),
            ScreenLine::Generated(line) => line,
        })
        .collect();
    ScreenFrame {
        lines,
        hits,
        graph_start,
        graph_rows,
        body_rows,
        lift,
        detail_scroll,
        detail_scroll_max,
        detail_page_rows,
        animated,
    }
}

impl App {
    /// The `/` search text shown on the bottom row, if any.
    fn search_line(&self) -> Option<String> {
        let es = |n: usize| if n == 1 { "" } else { "es" };
        match (&self.mode, &self.search) {
            (Mode::Search { buf: q }, _) => Some(format!(
                "/{q}▏  {} match{} — enter keeps it · esc clears",
                self.search_matches,
                es(self.search_matches)
            )),
            (Mode::Picker(_) | Mode::Resume { .. }, _) => None,
            (_, Some(q)) => Some(format!(
                "/{q}  n/N cycles {} match{}",
                self.search_matches,
                es(self.search_matches)
            )),
            _ => None,
        }
    }

    /// Rows the frame gets on a terminal of `h` rows: all of them, so that
    /// the key hints sit on the bottom border.
    fn frame_height(&self, h: usize) -> usize {
        h.saturating_sub(usize::from(self.search_line().is_some()))
    }
}

fn draw(app: &mut App, stdout: &mut std::io::Stdout) -> Result<(), String> {
    let (w, h) = terminal::size().map_err(|e| e.to_string())?;
    let (w, h) = ((w as usize).min(crate::scale::MAX_FRAME_WIDTH), h as usize);
    let main_view = !app.help && matches!(app.mode, Mode::Normal | Mode::Search { .. } | Mode::Message { .. });
    let frame = if let Mode::Resume { scroll } = &mut app.mode {
        let unavailable = resume::Recovery::unavailable(resume::INVALID_RUN);
        let recovery = app.loaded.recovery.as_ref().unwrap_or(&unavailable);
        let mut lines = render::resume_lines(recovery, app.resume_disk_error.as_deref(), w);
        let hint = "esc back · j/k scroll";
        let footer = style::trunc(hint, w);
        let body_size = h.saturating_sub(1);
        *scroll = (*scroll).min(lines.len().saturating_sub(body_size));
        lines = lines.into_iter().skip(*scroll).take(body_size).collect();
        lines.push(footer);
        render::Frame {
            header_end: 0,
            toolbar: None,
            graph_end: lines.len(),
            team_end: lines.len(),
            detail_end: lines.len(),
            lines,
            sel_line: None,
            sel_end: None,
            row_starts: Vec::new(),
            animated: Vec::new(),
            row_end: 0,
            column_end: 0,
            hits: Vec::new(),
        }
    } else if app.help {
        let lines = render::help_lines(w);
        render::Frame {
            header_end: 0,
            toolbar: None,
            graph_end: lines.len(),
            team_end: lines.len(),
            detail_end: lines.len(),
            lines,
            sel_line: None,
            sel_end: None,
            row_starts: Vec::new(),
            animated: Vec::new(),
            row_end: 0,
            column_end: 0,
            hits: Vec::new(),
        }
    } else if let Mode::Picker(st) = &app.mode {
        let (lines, sel) = picker::lines(st, w);
        render::Frame {
            header_end: 0,
            toolbar: None,
            graph_end: lines.len(),
            team_end: lines.len(),
            detail_end: lines.len(),
            lines,
            sel_line: sel,
            sel_end: sel.map(|s| s + 1),
            row_starts: Vec::new(),
            animated: Vec::new(),
            row_end: 0,
            column_end: 0,
            hits: Vec::new(),
        }
    } else {
        let hints = app.hints();
        let mut scene = model::build(
            &app.loaded.doc,
            app.selected.as_deref(),
            hints.as_ref(),
            app.loaded.chip.as_deref(),
            &app.view_opts(),
        );
        // A banner adds a header row and an open prompt adds footer rows;
        // the band gives way to both rather than take graph rows.
        // Alerts report in the team heading; a run without a drawn team
        // shows them in the banner instead.
        let alert_status = app.alert_status();
        let team_drawn = !app.team_hidden && !team::members(&app.loaded.doc).is_empty();
        let banner = match (&alert_status, team_drawn) {
            (Some(status), false) => Some(match &app.loaded.banner {
                Some(b) => format!("{b} · {status}"),
                None => status.clone(),
            }),
            _ => app.loaded.banner.clone(),
        };
        let stale = stale_min(app.loaded.generated_min);
        // The team: a panel under the queue in the sidecar (it scrolls with
        // the trace), a bounded section above the inspector in the cockpit
        // that gives way to an open prompt or the detail view.
        if !app.team_hidden {
            scene.team = team::view(&app.loaded.doc, &app.team_state(hints.as_ref()));
            if let Some(team) = &mut scene.team {
                team.alerts = alert_status.clone();
            }
        }
        // Herdr is live when the socket link or the CLI poll reads it (the
        // socket worker runs on unix only)
        let polled = app.team_live.as_ref().map(team::TeamLive::state);
        let herdr_link = link_indicator(hints.as_ref().map(|h| h.connected), polled.as_ref());
        let flash = app.flash.as_ref().map(|(m, _)| m.clone());
        let footer_rows = render::footer_lines(
            &render::Footer {
                focus: app.details_open,
                watching: true,
                flash: flash.as_deref(),
                herdr: herdr_link,
            },
            w,
        )
        .len();
        scene.recovery = app.loaded.recovery.clone();
        scene.recovery_disk_error = app.resume_disk_error.clone();
        let footer_rows = footer_rows + scene.recovery.as_ref().map_or(0, |recovery| {
            render::resume_hint(recovery, scene.recovery_disk_error.is_some(), w).len()
        });
        scene.anim = animation_step(style::state_glyph("working"), app.started.elapsed());
        set_budgets(
            &mut scene,
            Budgets {
                banner: banner.as_deref(),
                stale,
                h,
                w,
                band_on: !app.band_hidden,
                details_open: app.details_open,
                normal: matches!(app.mode, Mode::Normal),
                footer_rows,
            },
        );
        compose_fitted(&mut scene, app.frame_height(h), w, |scene| {
            render::compose_with_inspector(
                &render::FrameInput {
                    doc: &app.loaded.doc,
                    scene,
                    selected: app.selected.as_deref(),
                    banner: banner.clone(),
                    flash: flash.clone(),
                    stale_min: stale,
                    watching: true,
                    herdr: hints.as_ref(),
                    herdr_link,
                    prompt: app.prompt_line(),
                    messages: &app.loaded.message_summaries,
                },
                w,
                if app.details_open {
                    render::InspectorMode::Focus
                } else {
                    render::InspectorMode::Compact
                },
            )
        })
    };
    let search = app.search_line();
    let visible = app.frame_height(h);
    let layout_scroll = if app.help || matches!(app.mode, Mode::Resume { .. }) { 0 } else { app.scroll };
    let layout_details = main_view && app.details_open;
    let screen = screen_frame_lifted(
        &frame,
        visible,
        w,
        layout_scroll,
        layout_details,
        app.detail_scroll,
        app.lift,
    );
    app.animating = screen.animated;
    app.hits = screen.hits;
    app.view_rows = visible;
    app.page_rows = rows_per_page(&frame, screen.body_rows);
    app.detail_scroll = screen.detail_scroll;
    app.detail_scroll_max = screen.detail_scroll_max;
    app.detail_page_rows = screen.detail_page_rows;
    if main_view && !app.details_open {
        app.scroll = screen.graph_start;
        app.lift = screen.lift;
    }
    app.frame = screen.lines;
    // Paint into ONE buffer and write it in ONE syscall. The old path
    // flushed a full-screen Clear on its own and then flushed again per
    // line, so the terminal had a genuinely blank screen to draw between
    // them — that is the flicker. Each row now ends with a clear-to-EOL
    // instead, which erases the old content of that row in the same write
    // that draws the new one.
    let mut buf: Vec<u8> = Vec::with_capacity(w * visible.max(1) + 64);
    let mut drawn = 0usize;
    for (i, idx) in (0..app.frame.len()).take(visible.max(1)).enumerate() {
        let line = &app.frame[idx];
        queue!(buf, cursor::MoveTo(0, i as u16)).map_err(|e| e.to_string())?;
        match app.sel.and_then(|s| s.cols_on(idx, w)) {
            Some((c0, c1)) => write!(buf, "{}", select::highlight(line, c0, c1)),
            None => write!(buf, "{line}"),
        }
        .map_err(|e| e.to_string())?;
        queue!(buf, terminal::Clear(ClearType::UntilNewLine)).map_err(|e| e.to_string())?;
        drawn = i + 1;
    }
    // rows the frame no longer reaches (it shrank, or the terminal grew)
    for i in drawn..visible {
        queue!(buf, cursor::MoveTo(0, i as u16), terminal::Clear(ClearType::UntilNewLine))
            .map_err(|e| e.to_string())?;
    }
    // the live `/` query takes the bottom row while it is shown, so it is
    // always on screen no matter where the trace is
    if let Some(t) = search.filter(|_| h > 0) {
        queue!(buf, cursor::MoveTo(0, (h - 1) as u16), terminal::Clear(ClearType::UntilNewLine))
            .map_err(|e| e.to_string())?;
        write!(
            buf,
            " {}",
            style::paint(&style::trunc(&t, w.saturating_sub(3)), style::Style::bold(style::ACCENT))
        )
        .map_err(|e| e.to_string())?;
    }
    // An identical frame is not worth a repaint: the event loop wakes on a
    // 300ms poll timeout whether or not anything happened, and repainting
    // an unchanged screen three times a second is the other half of the
    // flicker.
    if buf == app.painted {
        return Ok(());
    }
    stdout.write_all(&buf).map_err(|e| e.to_string())?;
    app.painted = buf;
    stdout.flush().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use event::{KeyCode, KeyModifiers};


    #[test]
    fn interactive_recovery_refreshes_on_reload_and_fits_a_normal_pane() {
        let dir = std::env::temp_dir().join(format!("dagr-view-resume-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("run.json");
        let sidecar = dir.join("RESUME.txt");
        let mut doc = serde_json::json!({
            "dagr": 3,
            "run": {
                "id": "resume", "purpose": "To verify manual recovery",
                "herdr_session": "isolated",
                "orchestrator": {"agent": "lead", "pane": "w1:p1"}
            },
            "generated_at": "2026-12-11T12:00:00Z",
            "team": [{
                "role": "Lead", "agent": "lead", "pane": "w1:p1", "provider": "codex",
                "session_id": "7d1f7d3e-049a-4bff-91d4-9a900027e365",
                "worktree": "C:/Example/worktrees/example-recovery/a long recovery worktree", "branch": "main"
            }],
            "tasks": [{
                "id": "T1", "title": "Recovery test", "kind": "check", "state": "queued"
            }]
        });
        std::fs::write(&path, doc.to_string()).unwrap();
        let mut app = message_test_app();
        app.path = path.to_string_lossy().into_owned();
        app.reload();
        assert!(std::fs::read_to_string(&sidecar).unwrap().contains("codex resume"));
        for (w, h, full) in [(90, 30, true), (58, 29, true), (37, 20, false)] {
            let mut scene = app.scene();
            scene.recovery = app.loaded.recovery.clone();
            scene.team = team::view(&app.loaded.doc, &team::Live::default());
            set_budgets(&mut scene, Budgets {
                banner: None, stale: None, h, w, band_on: true,
                details_open: false, normal: true, footer_rows: 4,
            });
            assert_eq!(scene.recovery_expanded, full);
            let frame = render::compose_with_inspector(&render::FrameInput {
                doc: &app.loaded.doc, scene: &scene, selected: None, banner: None, flash: None,
                stale_min: None, watching: true, herdr: None, herdr_link: None, prompt: None,
                messages: &[],
            }, w, render::InspectorMode::Compact);
            let visible = screen_frame(&frame, h, w, 0);
            assert_eq!(visible.lines.iter().any(|line| line.contains("herdr session attach")), full);
            assert!(visible.lines.iter().any(|line| line.contains("R Resume")));
            if w == 58 {
                assert!(visible.lines.iter().any(|line| line.contains("C:/Example/worktrees/")));
                assert!(visible.lines.iter().any(|line| line.contains("worktree")), "{:?}", visible.lines);
                assert!(!visible.lines.iter().any(|line| line.contains('…')));
            }
        }

        let other = dir.join("unrelated.json");
        std::fs::write(&other, "{}").unwrap();
        app.path = other.to_string_lossy().into_owned();
        app.reload();
        assert!(std::fs::read_to_string(&sidecar).unwrap().contains("codex resume"));

        app.path = path.to_string_lossy().into_owned();
        let lock = std::fs::OpenOptions::new().read(true).write(true)
            .open(dir.join(".dagr-resume.lock")).unwrap();
        lock.lock().unwrap();
        doc["team"][0]["provider"] = serde_json::json!("claude");
        std::fs::write(&path, doc.to_string()).unwrap();
        app.reload();
        assert!(app.resume_retry.is_some());
        assert!(app.resume_disk_error.is_some());
        assert!(std::fs::read_to_string(&sidecar).unwrap().contains("codex resume"));
        assert!(app.loaded.recovery.as_ref().unwrap().lines().iter()
            .any(|line| line.contains("claude --resume")));
        drop(lock);
        app.refresh_resume(true);
        assert!(app.resume_disk_error.is_none());
        let saved = std::fs::read_to_string(&sidecar).unwrap();
        assert!(saved.contains("claude --resume"));

        std::fs::write(&sidecar, "guide for another tool").unwrap();
        app.reload();
        assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), "guide for another tool");
        let recovery = app.loaded.recovery.as_ref().unwrap();
        let disk_error = app.resume_disk_error.as_deref().unwrap();
        let hint = render::resume_hint(recovery, true, 58).join("\n");
        assert!(hint.contains("disk copy unavailable"));
        assert!(!hint.contains("RESUME.txt"));
        let lines = render::resume_lines(recovery, Some(disk_error), 90).join("\n");
        assert!(lines.contains("Disk copy unavailable"));
        assert!(lines.contains("claude --resume"));
        assert!(app.resume_retry.is_none());
        std::fs::write(&sidecar, saved).unwrap();

        doc["run"].as_object_mut().unwrap().remove("herdr_session");
        std::fs::write(&path, doc.to_string()).unwrap();
        app.reload();
        assert!(!std::fs::read_to_string(&sidecar).unwrap().contains("claude --resume"));
        assert!(matches!(app.loaded.recovery, Some(resume::Recovery::Unavailable { .. })));

        std::fs::remove_dir_all(dir).unwrap();
    }

    fn message_test_app() -> App {
        let starters = message::defaults();
        App {
            started: Instant::now(),
            animating: false,
            path: "run.json".into(),
            loaded: Loaded {
                doc: serde_json::from_str(
                    r#"{"dagr":3,"run":{"id":"r","orchestrator":{"pane":"wX:p1"}},"tasks":[]}"#,
                )
                .unwrap(),
                banner: None,
                generated_min: None,
                chip: None,
                message_starters: starters,
                message_config_path: "actions.json".into(),
                message_summaries: Vec::new(),
                recovery: None,
            },
            resume_disk_error: None,
            resume_retry: None,
            selected: None,
            queue_pos: 0,
            flash: None,
            help: false,
            scroll: 0,
            herdr: None,
            mode: Mode::Normal,
            bg_rx: None,
            hits: Vec::new(),
            view_rows: 0,
            page_rows: 0,
            details_open: false,
            detail_scroll: 0,
            detail_scroll_max: 0,
            detail_page_rows: 0,
            frame: Vec::new(),
            sel: None,
            painted: Vec::new(),
            zoom: Vec::new(),
            folded: std::collections::HashSet::new(),
            opened: std::collections::HashSet::new(),
            detail: model::Detail::Normal,
            search: None,
            search_matches: 0,
            last_click: None,
            band_hidden: false,
        lift: 0,
            team_hidden: false,
            team_live: None,
            herdr_session: None,
            alert_settings: None,
            alerts: None,
            alert_rx: None,
            markers: None,
            marker_source: |_| None,
        }
    }

    #[test]
    fn keyboard_navigation_treats_projects_as_real_inert_nodes() {
        let mut app = message_test_app();
        app.loaded.doc = serde_json::from_value(serde_json::json!({
            "dagr": 3,
            "run": {"id": "projects"},
            "projects": [
                {"id": "ROOT", "title": "Recovery"},
                {"id": "CORE", "title": "Core", "parent": "ROOT"}
            ],
            "tasks": [
                {"id": "PLAN", "title": "plan", "kind": "plan", "project": "CORE",
                 "state": "done", "deps": [], "attempts": []},
                {"id": "DEV", "title": "dev", "kind": "impl", "project": "CORE",
                 "state": "queued", "deps": ["PLAN"], "attempts": []}
            ]
        }))
        .unwrap();

        assert_eq!(
            app.selectable_keys(),
            ["project:ROOT", "project:CORE", "PLAN", "DEV"]
        );
        app.open_or_zoom("project:ROOT".into());
        assert_eq!(app.zoom, ["project:ROOT"]);
        app.selected = Some("project:ROOT".into());
        app.fold_or_up();
        assert!(app.zoom.is_empty(), "left at the zoom root zooms out first");
        app.fold_or_up();
        assert!(app.folded.contains("project:ROOT"));
        app.open_or_zoom("project:ROOT".into());
        assert!(!app.folded.contains("project:ROOT"));

        app.selected = Some("DEV".into());
        app.fold_or_up();
        assert_eq!(app.selected.as_deref(), Some("project:CORE"));
        app.selected = Some("project:CORE".into());
        assert!(app.task_target().is_none(), "project rows cannot receive task messages");

        app.loaded.doc = serde_json::from_value(serde_json::json!({
            "tasks": [
                {"id": "DUP", "attempts": []},
                {"id": "DUP", "attempts": []}
            ]
        }))
        .unwrap();
        app.selected = Some("DUP".into());
        assert!(app.task_target().is_none(), "ambiguous ids fail closed");

        app.loaded.doc = serde_json::from_value(serde_json::json!({
            "tasks": [
                {"id": "A", "attempts": [{"id": "ATT", "n": 1}]},
                {"id": "B", "attempts": [{"id": "ATT", "n": 1}]}
            ]
        }))
        .unwrap();
        app.selected = Some("ATT".into());
        assert!(app.task_target().is_none(), "ambiguous attempt ids fail closed");
        app.selected = Some("A".into());
        assert!(app.task_target().is_none(), "messages cannot inherit an ambiguous attempt");
    }

    #[test]
    fn message_composer_cycles_editable_starters_and_authority_independently() {
        let mut app = message_test_app();
        let draft = message::Draft::from_starter(
            "G1".into(),
            &app.loaded.message_starters,
            0,
        );
        app.message_key(
            draft,
            event::KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        );
        let draft = match std::mem::replace(&mut app.mode, Mode::Normal) {
            Mode::Message { draft } => draft,
            _ => panic!("Tab should keep the composer open"),
        };
        assert_eq!(draft.starter, 1);
        assert_eq!(draft.authority, message::Authority::Recommend);
        assert!(draft.text.contains("independent guidance"));

        app.message_key(
            draft,
            event::KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
        );
        let draft = match std::mem::replace(&mut app.mode, Mode::Normal) {
            Mode::Message { draft } => draft,
            _ => panic!("authority toggle should keep the composer open"),
        };
        assert_eq!(draft.authority, message::Authority::Decide);

        app.message_key(
            draft,
            event::KeyEvent::new(KeyCode::Char('7'), KeyModifiers::NONE),
        );
        let draft = match std::mem::replace(&mut app.mode, Mode::Normal) {
            Mode::Message { draft } => draft,
            _ => panic!("ordinary text should keep the composer open"),
        };
        assert!(draft.text.ends_with('7'), "digits remain free-form text");
        app.message_key(draft, event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(app.mode, Mode::Normal));
    }

    #[test]
    fn reload_cancels_a_message_when_its_unique_target_becomes_duplicate() {
        let dir = std::env::temp_dir().join(format!(
            "dagr-message-reload-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("run.json");
        let unique = r#"{
            "dagr":3,
            "run":{"id":"r","orchestrator":{"pane":"wX:p1"}},
            "generated_at":"2026-08-20T01:02:03Z",
            "tasks":[{"id":"A","state":"queued","deps":[],"attempts":[]}]
        }"#;
        let duplicate = r#"{
            "dagr":3,
            "run":{"id":"r","orchestrator":{"pane":"wX:p1"}},
            "generated_at":"2026-08-20T01:02:04Z",
            "tasks":[
                {"id":"A","state":"queued","deps":[],"attempts":[]},
                {"id":"A","state":"queued","deps":[],"attempts":[]}
            ]
        }"#;
        std::fs::write(&path, unique).unwrap();

        let mut app = message_test_app();
        app.path = path.to_string_lossy().into_owned();
        app.loaded = load(&app.path).unwrap();
        app.selected = Some("A".into());
        app.start_message();
        assert!(matches!(app.mode, Mode::Message { .. }));

        std::fs::write(&path, duplicate).unwrap();
        app.reload();
        assert!(matches!(app.mode, Mode::Normal));
        assert!(
            app.flash.as_ref().is_some_and(|(text, _)| text.contains("target is no longer unique")),
            "reload should explain why the draft was cancelled: {:?}",
            app.flash
        );
        assert!(!message::journal_path(&path).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn tall_doc(criteria: Option<String>) -> Doc {
        let tasks = (0..40)
            .map(|i| {
                serde_json::json!({
                    "id": format!("T{i:02}"),
                    "title": format!("task {i:02}"),
                    "kind": "impl",
                    "owner": "developer",
                    "state": "queued",
                    "deps": [],
                    "criteria": (i == 20).then(|| criteria.clone()).flatten(),
                    "attempts": []
                })
            })
            .collect::<Vec<_>>();
        serde_json::from_value(serde_json::json!({
            "dagr": 3,
            "run": {"id": "tall"},
            "tasks": tasks
        }))
        .unwrap()
    }

    fn composed(doc: &Doc, selected: &str, width: usize, prompt: Option<String>) -> render::Frame {
        let scene = model::build(
            doc,
            Some(selected),
            None,
            None,
            &model::ViewOpts::default(),
        );
        render::compose(
            &render::FrameInput {
                doc,
                scene: &scene,
                selected: Some(selected),
                banner: None,
                flash: None,
                stale_min: None,
                watching: false,
                herdr: None,
                herdr_link: None,
                prompt,
                messages: &[],
            },
            width,
        )
    }

    fn composed_with(
        doc: &Doc,
        selected: &str,
        width: usize,
        inspector: render::InspectorMode,
    ) -> render::Frame {
        let scene = model::build(
            doc,
            Some(selected),
            None,
            None,
            &model::ViewOpts::default(),
        );
        render::compose_with_inspector(
            &render::FrameInput {
                doc,
                scene: &scene,
                selected: Some(selected),
                banner: None,
                flash: None,
                stale_min: None,
                watching: false,
                herdr: None,
                herdr_link: None,
                prompt: None,
                messages: &[],
            },
            width,
            inspector,
        )
    }

    #[test]
    fn narrow_tall_columns_fit_the_screen_with_wrapped_text() {
        let doc = crate::render::tests::wrap_doc();
        let banner = "could not read F:/source/petrofahed/app/run.json: the file is locked by another process";
        let live = crate::team::Live {
            agents: Some(crate::team::tests::agents(&[
                ("w1:p1", "working"),
                ("w1:p2", "idle"),
                ("w1:p3", "working"),
            ])),
            ..crate::team::Live::default()
        };
        // the owner's 20% Herdr column today and on a big screen, and a short pane
        for (w, h) in [(37usize, 56usize), (58, 87), (37, 30)] {
            let visible = h - 1;
            let mut scene = model::build(&doc, Some("A1·a1"), None, None, &model::ViewOpts::default());
            scene.team = crate::team::view(&doc, &live);
            let footer = render::Footer { focus: false, watching: true, flash: None, herdr: None };
            let footer_rows = render::footer_lines(&footer, w).len();
            set_budgets(
                &mut scene,
                Budgets { banner: Some(banner), stale: None, h, w, band_on: true, details_open: false, normal: true, footer_rows },
            );
            let frame = render::compose_with_inspector(
                &render::FrameInput {
                    doc: &doc,
                    scene: &scene,
                    selected: Some("A1·a1"),
                    banner: Some(banner.into()),
                    flash: None,
                    stale_min: None,
                    watching: true,
                    herdr: None,
                    herdr_link: None,
                    prompt: None,
                    messages: &[],
                },
                w,
                render::InspectorMode::Compact,
            );
            let screen = screen_frame_mode(&frame, visible, w, 0, false, 0);
            let plain = screen.lines.iter().map(|l| select::plain(l)).collect::<Vec<_>>();
            let at = format!("{w}x{h}");
            let dump = plain.join("\n");
            assert_eq!(plain.len(), visible, "{at}\n{dump}");
            for line in &plain {
                assert!(unicode_width::UnicodeWidthStr::width(line.as_str()) <= w, "{at}: {line:?}\n{dump}");
            }
            // the inspector and the key footer (wrapped when narrow) are the last rows
            let inspector = render::inspector_rows(&doc, Some(&scene), Some("A1·a1"), w).min(dock_cap(visible));
            let keys = plain[visible - footer_rows..].join(" ");
            assert!(keys.contains("d details") && keys.contains("⟳ watching"), "{at}\n{dump}");
            assert!(plain[visible - footer_rows - 1 - inspector].starts_with("── A1"), "{at}\n{dump}");
            assert_eq!(plain[visible - footer_rows - 1].trim(), "", "{at}\n{dump}");
            // a pinned band and the team keep within a third of the pane each
            let band = render::band_height(&scene, w);
            let team = frame.team_end - frame.graph_end;
            assert!(frame.header_end == 0 || band <= visible / 3, "{at}: band {band}\n{dump}");
            assert!(team <= visible / 3, "{at}: team {team}\n{dump}");
            // every line of the stacked selection is on screen and clickable
            let (first, end) = (frame.sel_line.unwrap(), frame.sel_end.unwrap());
            assert!(end - first >= 2, "{at}: A1 stacks");
            let hits = screen
                .hits
                .iter()
                .filter(|h| matches!(&h.target, render::HitTarget::Row(k) if k == "A1·a1"))
                .count();
            // a block taller than the scrolling rows shows from its start
            assert_eq!(hits, (end - first).min(screen.body_rows), "{at}: selection partly off screen\n{dump}");
            assert!(plain.iter().any(|l| l.contains("A1 store")), "{at}: the selected row's head is on screen\n{dump}");
            if h >= 56 {
                let text = plain.join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
                for want in ["⚠ record says working", "⚠ not in record", "idle: Verifier", "Phase 1: API", "Phase 2: sidebar"] {
                    assert!(text.contains(want), "{at}: {want:?} not on screen\n{dump}");
                }
                // the title, banner, band and graph rows have room: nothing
                // there is cut. The team may cut once its third is used up.
                let logical = frame.lines[..frame.graph_end].iter().map(|l| select::plain(l)).collect::<Vec<_>>();
                assert!(!logical.iter().any(|l| l.contains('…')), "{at}: cut with rows to spare\n{dump}");
                if frame.lines[frame.graph_end..frame.team_end].iter().any(|l| select::plain(l).contains('…')) {
                    assert!(team + 2 >= scene.team_rows.unwrap(), "{at}: team cut with rows to spare\n{dump}");
                }
            }
        }
    }

    /// Five phases with descriptions long enough that the whole plan needs
    /// more than a third of a 68-column pane, and a few tasks under each.
    fn plan_doc() -> Doc {
        let words = "we browse the box for something warming after so we can serve lunch ";
        let projects = (1..=5)
            .map(|i| serde_json::json!({"id": format!("P{i}"), "title": format!("Phase {i}"),
                "description": format!("{words}{}end-of-{i}.", words.repeat(i / 3))}))
            .collect::<Vec<_>>();
        let tasks = (0..30)
            .map(|i| serde_json::json!({"id": format!("T{i:02}"), "title": format!("task {i:02}"),
                "kind": "impl", "owner": "dev", "project": format!("P{}", i / 6 + 1),
                "state": "done", "deps": [], "attempts": []}))
            .collect::<Vec<_>>();
        serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "plan", "title": "Plan",
                    "purpose": format!("Add search to the recipe box so a cook finds dishes,\n{}by name or by an ingredient on hand, without scrolling at all.", words.repeat(15))},
            "projects": projects,
            "tasks": tasks
        }))
        .unwrap()
    }

    #[test]
    fn only_a_working_mark_on_screen_asks_for_animation() {
        let doc: Doc = serde_json::from_value(crate::render::tests::run_like_doc()).unwrap();
        let screen = |h: usize, details: bool| {
            let mut scene = model::build(&doc, Some("project:survey"), None, None, &model::ViewOpts::default());
            scene.anim = Some(1);
            scene.band_rows = Some(0);
            let frame = render::compose_with_inspector(
                &render::FrameInput {
                    doc: &doc,
                    scene: &scene,
                    selected: Some("project:survey"),
                    banner: None,
                    flash: None,
                    stale_min: None,
                    watching: true,
                    herdr: None,
                    herdr_link: None,
                    prompt: None,
                    messages: &[],
                },
                87,
                if details { render::InspectorMode::Focus } else { render::InspectorMode::Compact },
            );
            screen_frame_mode(&frame, h, 87, 0, details, 0)
        };
        assert!(screen(60, false).animated, "the working rows are on screen");
        assert!(!screen(12, false).animated, "they are below the fold");
        assert!(!screen(60, true).animated, "the detail view draws no tree");
    }

    #[test]
    fn the_star_glyph_override_turns_the_animation_off() {
        assert_eq!(animation_step('◎', Duration::from_millis(0)), Some(0));
        assert_eq!(animation_step('◎', Duration::from_millis(470)), Some(3));
        assert_eq!(animation_step('*', Duration::from_millis(470)), None);
    }

    /// The live view's own budgets, composition and screen plan.
    fn live_screen(doc: &Doc, selected: &str, w: usize, h: usize, details: bool, lift: usize) -> (render::Frame, ScreenFrame) {
        let chip = crate::stats::header_chip(doc);
        let mut scene = model::build(doc, Some(selected), None, chip.as_deref(), &model::ViewOpts::default());
        scene.team = crate::team::view(doc, &crate::team::Live::default());
        let footer = render::Footer { focus: details, watching: true, flash: None, herdr: Some(false) };
        let footer_rows = render::footer_lines(&footer, w).len();
        set_budgets(
            &mut scene,
            Budgets { banner: None, stale: Some(1390), h, w, band_on: true, details_open: details, normal: true, footer_rows },
        );
        let frame = compose_fitted(&mut scene, h - 1, w, |scene| {
            render::compose_with_inspector(
                &render::FrameInput {
                    doc,
                    scene,
                    selected: Some(selected),
                    banner: None,
                    flash: None,
                    stale_min: Some(1390),
                    watching: true,
                    herdr: None,
                    herdr_link: Some(false),
                    prompt: None,
                    messages: &[],
                },
                w,
                if details { render::InspectorMode::Focus } else { render::InspectorMode::Compact },
            )
        });
        let screen = screen_frame_lifted(&frame, h - 1, w, 0, details, 0, lift);
        (frame, screen)
    }

    fn run_like() -> Doc {
        serde_json::from_value(crate::render::tests::run_like_doc()).unwrap()
    }

    /// The whole composed frame of the live view, plain, at usual pane sizes.
    fn run_like_frame(w: usize, h: usize, selected: &str) -> (render::Frame, Vec<String>) {
        let (frame, _) = live_screen(&run_like(), selected, w, h, false, 0);
        let plain = frame.lines.iter().map(|l| select::plain(l).trim_end().to_string()).collect();
        (frame, plain)
    }

    #[test]
    fn exactly_one_blank_line_or_titled_rule_separates_the_sections() {
        for w in [68usize, 87] {
            let (frame, plain) = run_like_frame(w, 61, "project:survey");
            let dump = plain.join("\n");
            assert!(!plain.windows(2).any(|p| p[0].is_empty() && p[1].is_empty()), "w={w}\n{dump}");
            let at = |start: &str| plain.iter().position(|l| l.starts_with(start)).unwrap_or_else(|| panic!("w={w} no {start:?}\n{dump}"));
            let blanks_before = |i: usize| (plain[i - 1].is_empty(), !plain[i - 2].is_empty());
            for start in [" j/k"] {
                assert_eq!(blanks_before(at(start)), (true, true), "w={w} before {start:?}\n{dump}");
            }
            let toolbar = frame.toolbar.expect("toolbar");
            assert_eq!(frame.row_starts[0], toolbar + 1, "w={w}: right above the first phase\n{dump}");
            assert_eq!(blanks_before(toolbar), (true, true), "w={w} before the tree\n{dump}");
            assert_eq!(blanks_before(at(" team  ")), (true, true), "w={w} before the team\n{dump}");
            // the detail box opens with its titled rule: no blank line too
            let detail = &plain[frame.team_end];
            assert!(detail.contains('─') && detail.contains("1 Survey"), "w={w}: {detail:?}");
            assert!(!plain[frame.team_end - 1].is_empty(), "w={w}\n{dump}");
        }
    }

    #[test]
    fn the_metrics_never_break_inside_a_figure() {
        for w in [30usize, 40, 55, 60, 66, 68, 72, 80, 87] {
            let (_, plain) = run_like_frame(w, 61, "project:survey");
            let end = plain.iter().position(|l| l.is_empty()).unwrap();
            let header = &plain[..end];
            for unit in ["started 13:25", "running 23h 10m", "2 working", "1 blocked", "eta ~60m", "⚠ data 1390m old"] {
                assert!(header.iter().any(|l| l.contains(unit)), "w={w}: {unit:?} split: {header:#?}");
            }
            assert!(!header.iter().any(|l| l.starts_with(" ·") || l.ends_with(" ·")), "w={w}: {header:#?}");
        }
    }

    #[test]
    fn the_purpose_flows_as_one_paragraph() {
        let (_, plain) = run_like_frame(87, 61, "project:survey");
        let first = plain.iter().position(|l| l.starts_with(" Add search so cooks")).unwrap();
        assert!(plain[first].contains("on hand, with"), "{:#?}", &plain[first..first + 3]);
    }

    #[test]
    fn the_footer_takes_the_bottom_row_unless_a_search_is_shown() {
        let mut app = message_test_app();
        assert_eq!(app.frame_height(61), 61);
        app.search = Some("w1".into());
        assert_eq!(app.frame_height(61), 60);
        app.search = None;
        app.mode = Mode::Search { buf: String::new() };
        assert_eq!(app.frame_height(61), 60);
    }

    fn flowed(lines: &[String]) -> String {
        let text = lines.iter().map(|l| select::plain(l)).collect::<Vec<_>>().join(" ");
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn on_screen(screen: &ScreenFrame, key: &str) -> bool {
        screen.hits.iter().any(|h| matches!(&h.target, render::HitTarget::Row(k) if k == key))
    }

    #[test]
    fn the_live_view_never_cuts_a_plan_line_at_any_height() {
        let doc = plan_doc();
        for w in [37usize, 68, 87, 160] {
            for h in 14..=90 {
                for selected in ["project:P1", "T14", "T29"] {
                    let (frame, screen) = live_screen(&doc, selected, w, h, false, 0);
                    let at = format!("{w}x{h} {selected}");
                    let plan = &frame.lines[..frame.graph_end];
                    assert!(!plan.iter().any(|l| select::plain(l).contains('…')), "{at}: {plan:#?}");
                    let text = flowed(plan);
                    for i in 1..=5 {
                        assert!(text.contains(&format!("end-of-{i}.")), "{at}: phase {i} not whole: {text}");
                    }
                    assert!(text.contains("without scrolling at all."), "{at}: {text}");
                    assert!(on_screen(&screen, selected), "{at}: selection off screen");
                }
            }
        }
    }

    #[test]
    fn a_plan_taller_than_a_third_scrolls_and_the_first_row_brings_it_back() {
        let doc = plan_doc();
        // tall enough for the whole plan beside the first row, too short to pin it
        let (frame, screen) = live_screen(&doc, "T29", 68, 50, false, 0);
        assert_eq!(frame.header_end, 0, "not pinned");
        assert!(screen.graph_start > 0 && on_screen(&screen, "T29"), "it scrolled away");
        let (_, screen) = live_screen(&doc, "project:P1", 68, 50, false, 0);
        assert_eq!(screen.graph_start, 0);
        assert!(flowed(&screen.lines).contains("Add search to the recipe box"), "title and purpose back");
        assert!(flowed(&screen.lines).contains("end-of-1."));

        // shorter still: the plan alone fills the graph rows; scrolling up
        // from the first row reaches its top, one line at a time
        let (_, still) = live_screen(&doc, "project:P1", 68, 26, false, 0);
        assert!(still.graph_start > 1 && on_screen(&still, "project:P1"));
        let (_, one) = live_screen(&doc, "project:P1", 68, 26, false, 1);
        assert_eq!((one.graph_start, one.lift), (still.graph_start - 1, 1));
        let (_, top) = live_screen(&doc, "project:P1", 68, 26, false, usize::MAX);
        assert_eq!((top.graph_start, top.lift), (0, still.graph_start));
        // only the first row lifts the view
        let (_, other) = live_screen(&doc, "T29", 68, 26, false, usize::MAX);
        assert_eq!(other.lift, 0);
        assert!(on_screen(&other, "T29"));

        // a pane tall enough keeps it pinned, as before
        let (frame, screen) = live_screen(&doc, "T29", 68, 90, false, 0);
        assert!(frame.header_end > 0);
        assert!(flowed(&screen.lines).contains("end-of-5."));
    }

    #[test]
    fn keys_scroll_above_the_first_row_before_the_selection_moves() {
        let mut app = message_test_app();
        app.loaded.doc = plan_doc();
        let keys = app.selectable_keys();
        app.selected = Some(keys[0].clone());
        app.move_sel(-1);
        app.move_sel(-1);
        assert_eq!((app.lift, app.selected.as_deref()), (2, Some(keys[0].as_str())));
        app.move_sel(1);
        assert_eq!((app.lift, app.selected.as_deref()), (1, Some(keys[0].as_str())));
        app.move_sel(1);
        app.move_sel(1);
        assert_eq!((app.lift, app.selected.as_deref()), (0, Some(keys[1].as_str())));
    }

    #[test]
    fn a_long_dock_takes_a_third_and_says_there_is_more() {
        let doc: Doc = serde_json::from_value(crate::render::tests::run_like_doc()).unwrap();
        let (frame, screen) = live_screen(&doc, "W1·a1", 40, 24, false, 0);
        assert!(frame.detail_end - frame.team_end > dock_cap(23), "the fixture needs a long dock");
        let plain: Vec<String> = screen.lines.iter().map(|l| select::plain(l)).collect();
        let head = plain.iter().position(|l| l.starts_with("── W1")).expect("dock");
        assert!(plain[head + dock_cap(23) - 1].starts_with("   ↓ d shows the rest"), "{plain:#?}");
        assert!(screen.graph_rows >= 8, "{plain:#?}");
    }

    #[test]
    fn the_more_below_line_fits_a_narrow_dock() {
        let doc: Doc = serde_json::from_value(crate::render::tests::run_like_doc()).unwrap();
        for w in [20, 21, 22, 40] {
            let (_, screen) = live_screen(&doc, "W1·a1", w, 24, false, 0);
            let plain: Vec<String> = screen.lines.iter().map(|l| select::plain(l).trim_end().to_string()).collect();
            let line = plain.iter().find(|l| l.ends_with("d shows the rest")).unwrap_or_else(|| panic!("w={w}: {plain:#?}"));
            // the terminal's last cell stays empty
            assert!(line.chars().count() < w, "w={w}: {line:?}");
            assert_eq!(line.trim_start(), "↓ d shows the rest", "w={w}");
        }
    }

    #[test]
    fn the_queue_wraps_in_full_only_where_the_right_column_fits_the_pane() {
        let title = "Open the beta to cooks and their families next week and tell them how to send notes";
        let run = |n: usize| -> Doc {
            let tasks: Vec<serde_json::Value> = (1..=n)
                .map(|i| serde_json::json!({"id": format!("B{i}"), "title": title, "kind": "impl",
                    "state": "blocked", "unblock": "owner decides whether guests may search too", "deps": []}))
                .collect();
            serde_json::from_value(serde_json::json!({"dagr": 3, "run": {"id": "jam"}, "tasks": tasks,
                "team": [{"role": "Lead"}, {"role": "Writer", "agent": "w"}]}))
            .unwrap()
        };
        let column = |n: usize, h: usize| -> (usize, usize, Vec<String>) {
            let (frame, screen) = live_screen(&run(n), "B1", 160, h, false, 0);
            let right = screen.lines.iter().take(screen.graph_rows)
                .map(|l| select::slice(&select::plain(l), 160 - 53, 160).trim_end().to_string())
                .collect();
            (frame.column_end, screen.graph_rows, right)
        };
        // few entries: in full, the long name on its own lines
        let (end, rows, right) = column(3, 45);
        assert!(end <= rows, "{right:#?}");
        assert!(!right.iter().any(|l| l.contains('…')), "{right:#?}");
        assert!(right.iter().any(|l| l.trim_start().starts_with("→ owner decides")), "{right:#?}");
        // too many for the pane: capped, so every entry and the team stay on screen
        let (end, rows, right) = column(8, 45);
        assert!(end <= rows, "{end} > {rows}: {right:#?}");
        assert_eq!(right.iter().filter(|l| l.contains("■ B")).count(), 8, "{right:#?}");
        assert!(right.iter().any(|l| l.trim_start().starts_with("team")), "{right:#?}");
        assert!(right.iter().any(|l| l.contains("… 0m")), "{right:#?}");
        // a taller pane holds them in full again
        let (_, _, right) = column(8, 80);
        assert!(!right.iter().any(|l| l.contains('…')), "{right:#?}");
    }

    /// Compose what the app would draw and take its click regions.
    fn lay_out(app: &mut App) -> Vec<String> {
        let scene = app.scene();
        let frame = render::compose_with_inspector(
            &render::FrameInput {
                doc: &app.loaded.doc,
                scene: &scene,
                selected: app.selected.as_deref(),
                banner: None,
                flash: None,
                stale_min: None,
                watching: false,
                herdr: None,
                herdr_link: None,
                prompt: None,
                messages: &[],
            },
            80,
            if app.details_open { render::InspectorMode::Focus } else { render::InspectorMode::Compact },
        );
        let screen = screen_frame_mode(&frame, 60, 80, 0, app.details_open, 0);
        app.hits = screen.hits;
        app.view_rows = screen.lines.len();
        screen.lines.iter().map(|l| select::plain(l)).collect()
    }

    fn line_with(lines: &[String], text: &str) -> usize {
        lines.iter().position(|l| l.contains(text)).unwrap_or_else(|| panic!("no {text:?}: {lines:#?}"))
    }

    fn click_at(app: &mut App, col: usize, text: &str, at: Instant) {
        let row = line_with(&lay_out(app), text);
        app.mouse_click(col, row, at);
    }

    /// Two clicks 100ms apart at one spot, the screen redrawn between them.
    fn double_at(app: &mut App, col: usize, row: usize, at: Instant) {
        lay_out(app);
        app.mouse_click(col, row, at);
        lay_out(app);
        app.mouse_click(col, row, at + Duration::from_millis(100));
    }

    fn recipe_app() -> App {
        let mut app = message_test_app();
        app.loaded.doc = serde_json::from_value(crate::render::tests::run_like_doc()).unwrap();
        app.selected = Some("project:beta".into());
        app
    }

    fn shown(app: &mut App) -> String {
        lay_out(app).join("\n")
    }

    /// Click `text` on the toolbar row.
    fn press(app: &mut App, text: &str, at: Instant) {
        let lines = lay_out(app);
        let row = line_with(&lines, "[−] [+]");
        let byte = lines[row].find(text).unwrap_or_else(|| panic!("no {text:?}: {:?}", lines[row]));
        app.mouse_click(style::text_width(&lines[row][..byte]), row, at);
    }

    const PHASES: [&str; 6] =
        ["1 Survey", "2 Index", "3 Verify", "4 Pantry Sync", "5 Beta kitchen", "6 Launch"];

    fn arrows(app: &mut App) -> String {
        let lines = lay_out(app);
        PHASES
            .iter()
            .filter_map(|p| lines.iter().find(|l| l.contains(p) && (l.starts_with(" ▸ ") || l.starts_with(" ▾ "))))
            .map(|l| l.chars().nth(1).unwrap())
            .collect()
    }

    fn phased_app() -> App {
        let mut app = recipe_app();
        app.loaded.doc = crate::render::tests::phased_doc();
        app
    }

    #[test]
    fn one_click_or_key_opens_or_closes_every_phase() {
        let mut app = phased_app();
        let t = Instant::now();
        let at_first = arrows(&mut app);
        assert!(at_first.contains('▸') && at_first.contains('▾'), "{at_first}");
        press(&mut app, "▾▾", t);
        let all = arrows(&mut app);
        assert!(!all.contains('▸') && all.len() > at_first.len() / 2, "{all}\n{}", shown(&mut app));
        press(&mut app, "close all", secs(t, 1));
        let none = arrows(&mut app);
        assert!(!none.contains('▾') && none.chars().count() == all.chars().count(), "{none}");
        assert!(app.selected.as_deref().is_some_and(|s| s.starts_with("project:")), "{:?}", app.selected);

        assert!(app.view_key('e'));
        assert_eq!(arrows(&mut app), all);
        assert!(app.view_key('c'));
        assert_eq!(arrows(&mut app), none);
    }

    #[test]
    fn the_detail_buttons_and_keys_step_one_level_and_stop_at_the_ends() {
        let mut app = phased_app();
        let t = Instant::now();
        let level = |app: &App| match app.detail {
            model::Detail::Less => "less",
            model::Detail::Normal => "normal",
            model::Detail::More => "more",
        };
        press(&mut app, "[+]", t);
        assert_eq!(level(&app), "more");
        // a fast second click is a second click, never a double-click
        press(&mut app, "[+]", t + Duration::from_millis(100));
        assert_eq!(level(&app), "more");
        assert!(!app.details_open);
        assert!(shown(&mut app).contains("detail more [−] [+]"));
        press(&mut app, "[−]", secs(t, 1));
        press(&mut app, "[−]", secs(t, 1) + Duration::from_millis(100));
        assert_eq!(level(&app), "less");
        assert!(!app.details_open);
        for (key, want) in [('-', "less"), ('+', "normal"), ('=', "more"), ('+', "more"), ('-', "normal")] {
            assert!(app.view_key(key));
            assert_eq!(level(&app), want, "after {key}");
        }
        assert!(!app.view_key('x'));
    }

    #[test]
    fn a_level_that_drops_the_selected_try_lands_on_its_task() {
        let mut app = recipe_app();
        let mut doc = crate::render::tests::run_like_doc();
        let task = doc["tasks"].as_array_mut().unwrap().iter_mut().find(|t| t["id"] == "W1").unwrap();
        let mut again = task["attempts"][0].clone();
        again["id"] = "W1·a2".into();
        again["n"] = 2.into();
        task["attempts"].as_array_mut().unwrap().push(again);
        app.loaded.doc = serde_json::from_value(doc).unwrap();
        app.selected = Some("W1·a2".into());
        assert!(app.selectable_keys().contains(&"W1·a2".to_string()), "{:?}", app.selectable_keys());
        app.view_key('-');
        let keys = app.selectable_keys();
        assert!(app.selected.as_ref().is_some_and(|s| keys.contains(s) && s.starts_with("W1")), "{:?} {keys:?}", app.selected);
    }

    #[test]
    fn the_toolbar_stays_on_screen_when_an_unpinned_list_scrolls() {
        let doc = tall_doc(None);
        for (visible, selected) in [(24, "T39"), (24, "T20"), (12, "T39")] {
            let frame = composed_with(&doc, selected, 72, render::InspectorMode::Compact);
            assert_eq!(frame.header_end, 0, "no band, so no pinned header");
            let screen = screen_frame_mode(&frame, visible, 72, 0, false, 0);
            let plain: Vec<String> = screen.lines.iter().map(|l| select::plain(l)).collect();
            let at = format!("{visible} {selected}: {plain:#?}");
            assert!(screen.graph_start > frame.toolbar.unwrap(), "{at}");
            assert!(plain[0].contains("[−] [+]"), "{at}");
            assert_eq!(screen.body_rows, screen.graph_rows - 1, "{at}");
            assert!(plain[1..screen.graph_rows].iter().any(|l| l.contains(selected)), "{at}");
            let row = screen
                .hits
                .iter()
                .find(|h| matches!(&h.target, render::HitTarget::Row(k) if k == selected))
                .unwrap_or_else(|| panic!("{at}"));
            assert!(plain[row.line].contains(selected), "{at}");
            assert!(screen.hits.iter().any(|h| h.line == 0 && matches!(h.target, render::HitTarget::More)), "{at}");
        }
        // at the top it is where it was drawn, once
        let frame = composed_with(&doc, "T00", 72, render::InspectorMode::Compact);
        let screen = screen_frame_mode(&frame, 24, 72, 0, false, 0);
        let plain: Vec<String> = screen.lines.iter().map(|l| select::plain(l)).collect();
        assert_eq!(plain.iter().filter(|l| l.contains("[−] [+]")).count(), 1, "{plain:#?}");
        assert_eq!(screen.body_rows, screen.graph_rows);
    }

    fn secs(start: Instant, n: u64) -> Instant {
        start + Duration::from_secs(n)
    }

    #[test]
    fn a_click_selects_and_a_double_click_opens_and_closes_what_is_under_it() {
        let mut app = recipe_app();
        let t = Instant::now();
        // a task: its details
        click_at(&mut app, 12, "Review the photo layout", t);
        assert_eq!((app.selected.as_deref(), app.details_open), (Some("Q1"), false));
        let row = line_with(&lay_out(&mut app), "Review the photo layout");
        double_at(&mut app, 12, row, secs(t, 1));
        assert!(app.details_open && app.zoom.is_empty());
        double_at(&mut app, 12, row, secs(t, 2));
        assert!(!app.details_open && app.selected.as_deref() == Some("Q1"));

        // a phase: its tasks; a second double-click reverses it
        let row = line_with(&lay_out(&mut app), "2 Index");
        double_at(&mut app, 12, row, secs(t, 3));
        assert!(lay_out(&mut app).iter().any(|l| l.contains("Port the query parser")));
        double_at(&mut app, 12, row, secs(t, 4));
        assert!(lay_out(&mut app).iter().all(|l| !l.contains("Port the query parser")));
        assert!(!app.details_open && app.zoom.is_empty(), "the mouse never zooms");

        // two slow clicks are two clicks
        click_at(&mut app, 12, "2 Index", secs(t, 6));
        click_at(&mut app, 12, "2 Index", secs(t, 7));
        assert!(app.is_folded("project:index"));
    }

    #[test]
    fn the_arrow_opens_and_closes_and_its_two_clicks_do_not_undo_each_other() {
        let mut app = recipe_app();
        let t = Instant::now();
        assert!(!app.is_folded("project:beta") && app.is_folded("project:index"));
        click_at(&mut app, 1, "5 Beta kitchen", t);
        assert!(app.is_folded("project:beta"), "a click on the open arrow closes");
        click_at(&mut app, 1, "5 Beta kitchen", secs(t, 1));
        assert!(!app.is_folded("project:beta"));
        let row = line_with(&lay_out(&mut app), "2 Index");
        double_at(&mut app, 1, row, secs(t, 2));
        assert!(!app.is_folded("project:index"), "one double-click, one change");
        let row = line_with(&lay_out(&mut app), "2 Index");
        double_at(&mut app, 1, row, secs(t, 3));
        assert!(app.is_folded("project:index"));
        assert!(app.zoom.is_empty() && !app.details_open);
    }

    #[test]
    fn the_dock_takes_a_double_click_too() {
        let mut app = recipe_app();
        app.selected = Some("Q1".into());
        let t = Instant::now();
        click_at(&mut app, 12, "── Q1", t);
        assert!(!app.details_open, "one click only selects");
        click_at(&mut app, 12, "── Q1", t + Duration::from_millis(100));
        assert!(app.details_open);
    }

    #[test]
    fn half_pages_move_by_the_rows_that_fit() {
        let doc = crate::render::tests::wrap_doc();
        let frame = composed_with(&doc, "A1·a1", 37, render::InspectorMode::Compact);
        let lines = frame.row_end - frame.row_starts[0];
        assert!(lines > frame.row_starts.len(), "rows wrap at 37 columns");
        let page = rows_per_page(&frame, 20);
        assert!(page >= 1 && page * lines <= 20 * frame.row_starts.len(), "page {page}");
        assert!(page < 20, "a page of wrapped rows is fewer rows than lines");
        let wide = composed_with(&tall_doc(None), "T00", 120, render::InspectorMode::Compact);
        assert_eq!(rows_per_page(&wide, 20), 20, "one line per row: unchanged");
    }

    #[test]
    fn viewport_follows_selection_inside_the_graph_region() {
        assert_eq!(viewport_start(32, 23, Some(3), 0), 0);
        assert_eq!(viewport_start(10, 23, Some(3), 0), 0);
        assert_eq!(viewport_start(32, 23, Some(30), 0), 8);
        // a wrapped selection keeps every line on screen, its first line
        // winning when the block is taller than the viewport
        assert_eq!(viewport_start_span(40, 10, Some((8, 12)), 0), 2);
        assert_eq!(viewport_start_span(40, 10, Some((8, 12)), 5), 5);
        assert_eq!(viewport_start_span(40, 10, Some((8, 12)), 9), 8);
        assert_eq!(viewport_start_span(40, 3, Some((8, 12)), 0), 8);
    }

    #[test]
    fn a_long_dock_never_pushes_the_list_away() {
        let short = tall_doc(None);
        let long = tall_doc(Some("criterion ".repeat(120)));
        let short = composed_with(&short, "T20", 72, render::InspectorMode::Compact);
        let long = composed_with(&long, "T20", 72, render::InspectorMode::Compact);
        assert_eq!(short.detail_end - short.graph_end, render::INSPECTOR_ROWS);
        assert!(long.detail_end - long.graph_end > dock_cap(20));

        let short_screen = screen_frame_mode(&short, 20, 72, 0, false, 0);
        let long_screen = screen_frame_mode(&long, 20, 72, 0, false, 0);
        assert_eq!(long_screen.graph_rows + dock_cap(20), short_screen.graph_rows + render::INSPECTOR_ROWS);
        assert_eq!(short_screen.graph_rows, 15, "20 rows - 2 dock - blank - 2 footer");
        assert_eq!(short_screen.lines.len(), 20);
        assert_eq!(long_screen.lines.len(), 20);
        assert!(
            long_screen
                .lines
                .last()
                .is_some_and(|line| select::plain(line).contains("d details"))
        );
    }

    #[test]
    fn focus_details_keep_a_fixed_lens_and_scroll_only_the_body() {
        let mut long = tall_doc(Some("criterion ".repeat(120)));
        let tasks = long.tasks.as_mut().expect("fixture tasks");
        tasks[20].deps = vec!["T19".into()];
        tasks[21].deps = vec!["T20".into()];
        let logical = composed_with(&long, "T20", 72, render::InspectorMode::Focus);
        let top = screen_frame_mode(&logical, 20, 72, 0, true, 0);
        let bottom = screen_frame_mode(&logical, 20, 72, 0, true, usize::MAX);
        assert_eq!(top.graph_rows, bottom.graph_rows);
        assert_eq!(top.graph_rows, logical.graph_end, "the six-row lens and run header fit");
        assert!(top.detail_scroll_max > 0, "long detail must be independently scrollable");
        assert_eq!(bottom.detail_scroll, bottom.detail_scroll_max);
        assert!(bottom.detail_scroll > top.detail_scroll);

        let top_plain = top.lines.iter().map(|line| select::plain(line)).collect::<Vec<_>>();
        let bottom_plain = bottom.lines.iter().map(|line| select::plain(line)).collect::<Vec<_>>();
        assert_eq!(
            &top_plain[..top.graph_rows],
            &bottom_plain[..bottom.graph_rows],
            "scrolling details must not move or repaint the graph lens"
        );
        for screen in [&top_plain, &bottom_plain] {
            assert!(screen.iter().any(|line| line.contains("focus") && line.contains("T20")));
            assert!(screen.iter().any(|line| line.contains("details ")));
            assert!(screen.iter().any(|line| line.contains("[m] message orchestrator")));
            assert!(screen.iter().any(|line| line.ends_with('┘')));
        }

        let short = tall_doc(None);
        let short = composed_with(&short, "T20", 72, render::InspectorMode::Focus);
        let short = screen_frame_mode(&short, 20, 72, 0, true, 0);
        assert_eq!(short.graph_rows, top.graph_rows, "detail length cannot move the boundary");

        let tiny = screen_frame_mode(&logical, 13, 40, 0, true, 0);
        let tiny_plain = tiny.lines.iter().map(|line| select::plain(line)).collect::<Vec<_>>();
        assert!(tiny_plain.iter().any(|line| line.contains("inputs") && line.contains("T19")));
        assert!(tiny_plain.iter().any(|line| line.contains("focus") && line.contains("T20")));
        assert!(tiny_plain.iter().any(|line| line.contains("unlocks") && line.contains("T21")));

        let mut app = message_test_app();
        app.loaded.doc = long;
        app.selected = Some("T20".into());
        app.scroll = 17;
        app.toggle_details();
        assert!(app.details_open);
        app.toggle_details();
        assert_eq!(app.selected.as_deref(), Some("T20"));
        assert_eq!(app.scroll, 17, "closing details restores the exact graph context");
    }

    #[test]
    fn long_graph_keeps_selection_detail_and_footer_on_screen() {
        let doc = tall_doc(None);
        for selected in ["T00", "T20", "T39"] {
            let logical = composed(&doc, selected, 120, None);
            assert!(logical.graph_end > 40, "fixture must exceed the viewport");
            let screen = screen_frame(&logical, 20, 120, 0);
            let plain = screen
                .lines
                .iter()
                .map(|line| select::plain(line))
                .collect::<Vec<_>>();
            assert_eq!(plain.len(), 20);
            assert!(
                plain.iter().any(|line| line.contains(&format!("○ {selected}"))),
                "selected graph row disappeared for {selected}:\n{}",
                plain.join("\n")
            );
            assert!(
                plain.iter().any(|line| line.contains(&format!("─ {selected} ·"))),
                "detail heading is not docked for {selected}:\n{}",
                plain.join("\n")
            );
            assert!(plain.iter().any(|line| line.contains("[m] message orchestrator")));
            assert!(plain.last().is_some_and(|line| line.contains("j/k")), "footer is fixed");

            let message_hit = screen
                .hits
                .iter()
                .find(|hit| matches!(hit.target, render::HitTarget::Message))
                .expect("message action remains clickable after regional layout");
            assert!(plain[message_hit.line].contains("[m] message"));
            let row_hit = screen
                .hits
                .iter()
                .find(|hit| matches!(&hit.target, render::HitTarget::Row(key) if key == selected))
                .expect("selected graph row remains clickable after scrolling");
            assert!(plain[row_hit.line].contains(selected));
        }
    }

    #[test]
    fn the_herdr_indicator_is_on_when_the_socket_or_the_cli_poll_reads_herdr() {
        let states = crate::team::Live {
            agents: Some(crate::team::tests::agents(&[("w1:p1", "working")])),
            ..crate::team::Live::default()
        };
        let failing = crate::team::Live { record_only: true, ..crate::team::Live::default() };
        let quiet = crate::team::Live::default();
        // the live Windows run: a pane's socket path, no socket link (the
        // worker runs on unix only), states from `--herdr-session`'s poll
        assert_eq!(link_indicator(Some(false), Some(&states)), Some(true));
        assert_eq!(link_indicator(None, Some(&states)), Some(true), "--herdr-session outside a pane");
        assert_eq!(link_indicator(Some(true), Some(&quiet)), Some(true), "the socket link, poll paused");
        assert_eq!(link_indicator(Some(true), None), Some(true));
        assert_eq!(link_indicator(Some(false), Some(&failing)), Some(false));
        // outside Herdr with no --herdr-session, a team with panes polls
        // `herdr agent list`; after two failed reads (`record_only`) the
        // footer says "⟂ herdr off" where it used to show nothing
        assert_eq!(link_indicator(None, Some(&failing)), Some(false));
        assert_eq!(link_indicator(Some(false), None), Some(false));
        assert_eq!(link_indicator(Some(false), Some(&quiet)), Some(false));
        // no Herdr read either way: no indicator, as before
        assert_eq!(link_indicator(None, None), None);
        assert_eq!(link_indicator(None, Some(&quiet)), None, "a poller reading git alone");
    }

    #[test]
    fn a_wrapped_footer_takes_its_real_rows_from_the_graph() {
        let doc = tall_doc(None);
        let flash = "copied T20 to the clipboard";
        for w in [37usize, 55, 87] {
            let footer = render::Footer { focus: false, watching: true, flash: Some(flash), herdr: Some(true) };
            let keys = render::footer_lines(&footer, w);
            let scene = model::build(&doc, Some("T20"), None, None, &model::ViewOpts::default());
            let frame = render::compose_with_inspector(
                &render::FrameInput {
                    doc: &doc,
                    scene: &scene,
                    selected: Some("T20"),
                    banner: None,
                    flash: Some(flash.into()),
                    stale_min: None,
                    watching: true,
                    herdr: None,
                    herdr_link: Some(true),
                    prompt: None,
                    messages: &[],
                },
                w,
                render::InspectorMode::Compact,
            );
            let visible = 24;
            let screen = screen_frame_mode(&frame, visible, w, 0, false, 0);
            let at = format!("w={w}\n{}", screen.lines.iter().map(|l| select::plain(l)).collect::<Vec<_>>().join("\n"));
            assert_eq!(screen.lines.len(), visible, "{at}");
            assert_eq!(&screen.lines[visible - keys.len()..], &keys[..], "{at}");
            let inspector = render::inspector_rows(&doc, Some(&scene), Some("T20"), w).min(dock_cap(visible));
            assert_eq!(screen.graph_rows, visible - keys.len() - 1 - inspector, "{at}: a blank line above the keys");
            assert_eq!(screen.body_rows, screen.graph_rows - 1, "{at}: the toolbar keeps a row");
            // ctrl-d/u move by graph rows on screen, not counting the footer
            assert_eq!(rows_per_page(&frame, screen.body_rows), screen.body_rows, "{at}");
            if w < 60 {
                assert!(keys.len() >= 2, "{at}");
            }
            // focus mode: the detail rows are what the rule and footer leave
            let keys = render::footer_lines(&render::Footer { focus: true, ..footer }, w);
            let frame = render::compose_with_inspector(
                &render::FrameInput {
                    doc: &doc,
                    scene: &scene,
                    selected: Some("T20"),
                    banner: None,
                    flash: Some(flash.into()),
                    stale_min: None,
                    watching: true,
                    herdr: None,
                    herdr_link: Some(true),
                    prompt: None,
                    messages: &[],
                },
                w,
                render::InspectorMode::Focus,
            );
            let screen = screen_frame_mode(&frame, visible, w, 0, true, 0);
            assert_eq!(screen.lines.len(), visible, "{at}");
            assert_eq!(&screen.lines[visible - keys.len()..], &keys[..], "{at}");
            let detail = visible - 1 - keys.len() - screen.graph_rows;
            assert!(screen.detail_page_rows <= detail, "{at}");
        }
    }

    #[test]
    fn the_band_and_team_budgets_leave_the_footer_its_rows() {
        assert_eq!(band_budget(12, false, 4, 1), 2);
        assert_eq!(band_budget(12, false, 4, 3), 0, "a three-line footer leaves no band");
        assert_eq!(band_budget(30, false, 4, 3), 10);
        assert_eq!(band_budget(20, true, 4, 1), 5);
        assert_eq!(band_budget(20, true, 4, 3), 3);
        assert_eq!(team_budget(13, 0, 4, 1), 2, "three rows, one of them the blank before it");
        assert_eq!(team_budget(13, 0, 4, 3), 0);
    }

    #[test]
    fn constrained_height_preserves_context_actions_and_names_omitted_detail() {
        let doc = tall_doc(Some("criterion ".repeat(120)));
        let logical = composed(&doc, "T20", 40, None);
        let screen = screen_frame(&logical, 12, 40, 0);
        let plain = screen
            .lines
            .iter()
            .map(|line| select::plain(line))
            .collect::<Vec<_>>();
        assert_eq!(plain.len(), 12);
        assert!(plain.iter().any(|line| line.contains("○ T20")), "graph context survives");
        assert!(
            plain.iter().any(|line| line.contains("─ T20 ·")),
            "card heading survives:\n{}",
            plain.join("\n")
        );
        assert!(plain.iter().any(|line| line.contains("more detail rows")), "clipping is explicit");
        assert!(plain.iter().any(|line| line.contains("[m] message orchestrator")), "action survives");
        assert!(plain.iter().any(|line| line.ends_with('┘')), "card remains framed");
        // 40 columns wrap the key legend; its last line ends the screen
        assert!(plain.last().is_some_and(|line| line.contains("q quit")), "{}", plain.join("\n"));
        assert!(plain.iter().rev().take(3).any(|line| line.contains("d details")), "{}", plain.join("\n"));
    }

    #[test]
    fn composer_footer_is_fixed_without_displacing_the_selected_row() {
        let doc = tall_doc(None);
        let prompt = "line one\nline two\nline three".to_string();
        let logical = composed(&doc, "T20", 72, Some(prompt));
        let screen = screen_frame(&logical, 18, 72, 0);
        let plain = screen
            .lines
            .iter()
            .map(|line| select::plain(line))
            .collect::<Vec<_>>();
        assert!(plain.iter().any(|line| line.contains("○ T20")));
        for line in ["line one", "line two", "line three"] {
            assert!(plain.iter().any(|row| row.contains(line)), "missing prompt {line:?}");
        }
        assert!(plain[plain.len() - 2].contains("j/k move"), "{}", plain.join("\n"));
    }

    fn banded_doc() -> Doc {
        let tasks = (0..40)
            .map(|i| {
                serde_json::json!({
                    "id": format!("T{i:02}"),
                    "title": format!("task {i:02}"),
                    "kind": "impl",
                    "owner": "developer",
                    "project": format!("P{}", i / 10 + 1),
                    "state": "queued",
                    "deps": if i == 0 { Vec::new() } else { vec![format!("T{:02}", i - 1)] },
                    "attempts": []
                })
            })
            .collect::<Vec<_>>();
        let projects = (1..=4)
            .map(|n| {
                serde_json::json!({"id": format!("P{n}"), "title": format!("Phase {n}"),
                                   "description": format!("What phase {n} does.")})
            })
            .collect::<Vec<_>>();
        serde_json::from_value(serde_json::json!({
            "dagr": 3,
            "run": {"id": "banded", "title": "Banded",
                    "purpose": format!("Why the run exists.\n{}", "It gets there one phase at a time. ".repeat(13))},
            "projects": projects,
            "tasks": tasks
        }))
        .unwrap()
    }

    fn banded_frame(doc: &Doc, selected: &str, band_rows: usize, mode: render::InspectorMode) -> render::Frame {
        let mut scene = model::build(doc, Some(selected), None, None, &model::ViewOpts::default());
        scene.band_rows = Some(band_rows);
        render::compose_with_inspector(
            &render::FrameInput {
                doc,
                scene: &scene,
                selected: Some(selected),
                banner: None,
                flash: None,
                stale_min: None,
                watching: false,
                herdr: None,
                herdr_link: None,
                prompt: None,
                messages: &[],
            },
            72,
            mode,
        )
    }

    /// Lines of the purpose between the title and the spacer.
    fn band_len(frame: &render::Frame) -> usize {
        let plain = frame.lines.iter().map(|l| select::plain(l)).collect::<Vec<_>>();
        plain.iter().position(|l| l.trim().is_empty()).map_or(0, |end| end - 1)
    }

    #[test]
    fn short_panes_unpin_the_band_instead_of_cutting_it() {
        assert_eq!(band_budget(10, false, 4, 1), 0, "title + 3 graph rows + inspector + footer");
        assert_eq!(band_budget(12, false, 4, 1), 2);
        assert_eq!(band_budget(30, false, 4, 1), 10, "a third of the pane");
        assert_eq!(band_budget(15, true, 4, 1), 0, "focus keeps its lens first");
        assert_eq!(band_budget(20, true, 4, 1), 5);

        let doc = banded_doc();
        let full = banded_frame(&doc, "T00", usize::MAX, render::InspectorMode::Compact);
        assert_eq!(band_len(&full), 7, "the whole purpose");

        for visible in 10..=40 {
            let budget = band_budget(visible, false, 4, 1);
            let frame = banded_frame(&doc, "T00", budget.max(1), render::InspectorMode::Compact);
            assert_eq!(band_len(&frame), 7, "visible={visible}: never shortened");
            assert_eq!(frame.header_end > 0, budget >= 7, "visible={visible}: pinned only within budget");
            let screen = screen_frame_mode(&frame, visible, 72, 0, false, 0);
            let plain = screen.lines.iter().map(|l| select::plain(l)).collect::<Vec<_>>();
            assert!(plain.iter().any(|l| l.contains("T00")), "visible={visible}: selection on screen");
        }

        for visible in 15..=40 {
            let budget = band_budget(visible, true, 4, 1);
            let frame = banded_frame(&doc, "T15", budget, render::InspectorMode::Focus);
            assert!(matches!(band_len(&frame), 0 | 7), "visible={visible}: focus: whole or absent");
            let screen = screen_frame_mode(&frame, visible, 72, 0, true, 0);
            assert_eq!(
                screen.graph_rows, frame.graph_end,
                "visible={visible}: title, band and the six-row lens all fit"
            );
        }
    }

    #[test]
    fn the_band_stays_pinned_while_the_graph_scrolls() {
        let doc = banded_doc();
        let visible = 24;
        let budget = band_budget(visible, false, 4, 1);
        for selected in ["T00", "T25", "T39"] {
            let frame = banded_frame(&doc, selected, budget, render::InspectorMode::Compact);
            let header = frame.header_end;
            assert_eq!(header, 1 + 7 + 1 + 1, "title, purpose, spacer, toolbar");
            let logical = frame.lines.iter().map(|l| select::plain(l)).collect::<Vec<_>>();
            for scroll in [0, 10, 1000] {
                let screen = screen_frame_mode(&frame, visible, 72, scroll, false, 0);
                let plain = screen.lines.iter().map(|l| select::plain(l)).collect::<Vec<_>>();
                let at = format!("selected={selected} scroll={scroll}");
                assert_eq!(plain.len(), visible, "{at}");
                assert_eq!(&plain[..header], &logical[..header], "{at}: the header is pinned");
                assert!(plain[0].contains("Banded"), "{at}");
                assert!(plain[1].contains("Why the run exists."), "{at}");
                assert!(screen.graph_start >= header, "{at}");
                assert_eq!(screen.body_rows, screen.graph_rows - header, "{at}");
                // the selected row is on screen under the header, and its
                // hit names the screen line it is drawn on
                let hit = screen
                    .hits
                    .iter()
                    .find(|h| matches!(&h.target, render::HitTarget::Row(k) if k == selected))
                    .unwrap_or_else(|| panic!("{at}: selected row off screen"));
                assert!(hit.line >= header && hit.line < screen.graph_rows, "{at}");
                assert!(plain[hit.line].contains(selected), "{at}: {:?}", plain[hit.line]);
            }
        }
        // Deep in the graph the rows did scroll: the first task is gone,
        // the band is not.
        let frame = banded_frame(&doc, "T39", budget, render::InspectorMode::Compact);
        let screen = screen_frame_mode(&frame, visible, 72, 0, false, 0);
        assert!(screen.graph_start > frame.header_end, "the graph scrolled");
        assert!(!screen.hits.iter().any(|h| matches!(&h.target, render::HitTarget::Row(k) if k == "T00")));
        let plain = screen.lines.iter().map(|l| select::plain(l)).collect::<Vec<_>>();
        assert!(plain[1].contains("Why the run exists."));

        // A pane too short to keep MIN_GRAPH_ROWS under the header lets the
        // header scroll with the graph, as before.
        let short = banded_frame(&doc, "T39", band_budget(9, false, 4, 1), render::InspectorMode::Compact);
        let screen = screen_frame_mode(&short, 9, 72, 0, false, 0);
        assert_eq!(screen.body_rows, screen.graph_rows - 1, "nothing pinned but the toolbar");
        let plain = screen.lines.iter().map(|l| select::plain(l)).collect::<Vec<_>>();
        assert!(!plain[0].contains("Banded"), "the title scrolled away: {:?}", plain[0]);
        assert!(plain.iter().any(|l| l.contains("T39")));

        // A run without a band renders as before: nothing is pinned.
        let plain_doc = tall_doc(None);
        let frame = composed_with(&plain_doc, "T39", 72, render::InspectorMode::Compact);
        assert_eq!(frame.header_end, 0);
        let screen = screen_frame_mode(&frame, visible, 72, 0, false, 0);
        assert_eq!(screen.body_rows, screen.graph_rows - 1);
        let plain = screen.lines.iter().map(|l| select::plain(l)).collect::<Vec<_>>();
        assert!(plain[0].contains("[−] [+]"), "only the toolbar stays: {:?}", plain[0]);
        assert!(!plain[0].contains("tall"), "the title scrolls with the graph: {:?}", plain[0]);
        assert!(plain.iter().any(|l| l.contains("T39")));
    }

    fn team_doc() -> Doc {
        // the reference team over a trace long enough to need scrolling
        let mut raw = crate::team::tests::team_doc();
        let tasks = raw["tasks"].as_array_mut().unwrap();
        for i in 0..30 {
            tasks.push(serde_json::json!({"id": format!("T{i:02}"), "title": format!("task {i:02}"),
                "kind": "impl", "owner": "dev", "state": "queued", "deps": [], "attempts": []}));
        }
        serde_json::from_value(raw).unwrap()
    }

    fn team_screen(doc: &Doc, visible: usize, w: usize) -> (render::Frame, ScreenFrame) {
        let mut scene = model::build(doc, Some("T00"), None, None, &model::ViewOpts::default());
        let footer = render::Footer { focus: false, watching: false, flash: None, herdr: None };
        let footer_rows = render::footer_lines(&footer, w).len();
        scene.band_rows = Some(band_budget(visible, false, render::INSPECTOR_ROWS, footer_rows));
        let live = crate::team::Live {
            agents: Some(crate::team::tests::agents(&[("w1:p1", "working"), ("w1:p2", "working")])),
            ..crate::team::Live::default()
        };
        scene.team = crate::team::view(doc, &live);
        scene.team_rows = Some(team_budget(visible, render::band_height(&scene, w), render::INSPECTOR_ROWS, footer_rows + 1));
        let frame = render::compose_with_inspector(
            &render::FrameInput {
                doc,
                scene: &scene,
                selected: Some("T00"),
                banner: None,
                flash: None,
                stale_min: None,
                watching: false,
                herdr: None,
                herdr_link: None,
                prompt: None,
                messages: &[],
            },
            w,
            render::InspectorMode::Compact,
        );
        let screen = screen_frame_mode(&frame, visible, w, 0, false, 0);
        (frame, screen)
    }

    #[test]
    fn cockpit_docks_a_bounded_team_above_the_inspector() {
        assert_eq!(team_budget(10, 0, 4, 1), 0, "title, spacer, 3 graph rows, inspector, footer");
        assert_eq!(team_budget(13, 0, 4, 1), 2);
        assert_eq!(team_budget(30, 0, 4, 1), 9, "a third of the pane, less the blank before it");
        assert_eq!(team_budget(30, 4, 4, 1), 9);
        assert_eq!(team_budget(20, 6, 4, 1), 3, "the band's rows come first");

        let doc = team_doc();
        for visible in 8..=40 {
            let (frame, screen) = team_screen(&doc, visible, 80);
            let team_rows = frame.team_end - frame.graph_end;
            assert!(team_rows <= visible / 3, "visible={visible}: team {team_rows} over a third");
            assert_eq!(screen.lines.len(), visible, "visible={visible}");
            let plain = screen.lines.iter().map(|l| select::plain(l)).collect::<Vec<_>>();
            // inspector and footer stay docked at the bottom
            let keys = render::footer_lines(&render::Footer { focus: false, watching: false, flash: None, herdr: None }, 80).len();
            assert!(plain[visible - keys..].join(" ").contains("d details"), "visible={visible}: {plain:#?}");
            if visible >= 13 {
                assert!(screen.graph_rows >= 2 + MIN_GRAPH_ROWS, "visible={visible}: {}", screen.graph_rows);
                // the team sits directly above the two dock rows, one blank
                // line below the graph; the footer has one above it
                let blank = visible - keys - 1 - render::INSPECTOR_ROWS - team_rows;
                assert_eq!(plain[blank].trim(), "", "visible={visible}: {plain:#?}");
                assert!(plain[blank + 1].starts_with(" team  "), "visible={visible}: {plain:#?}");
                assert!(plain.iter().any(|l| l.contains("T00")), "visible={visible}: selection on screen");
            }
        }
        // a tall pane shows every active member and who is idle
        let section = |visible| {
            let (frame, screen) = team_screen(&doc, visible, 80);
            assert_eq!(screen.lines.len(), visible);
            frame.lines[frame.graph_end..frame.team_end]
                .iter()
                .map(|l| select::plain(l).trim_end().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            section(40),
            ["", " team  ✻ Lead: Coordinating", "       ✻ Writer on build", "       idle: Verifier"]
        );
        // a short one has the counts
        assert_eq!(section(12), ["", " team  2 working · 1 idle"]);
        let (_, screen) = team_screen(&doc, 16, 80);
        assert_eq!(screen.lines.len(), 16);
    }

    fn alert_run(name: &str) -> (std::path::PathBuf, Vec<u8>) {
        let dir = std::env::temp_dir().join(format!(
            "dagr-view-alert-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("run.json");
        let raw = serde_json::to_vec_pretty(&serde_json::json!({
            "dagr": 3, "run": {"id": "r", "orchestrator": {"pane": "w1:p1"}},
            "tasks": [{"id": "BUILD", "state": "working", "attempts": [
                {"id": "b1", "actor": "Writer", "state": "working", "locator": {"pane": "w1:p2"}}]}],
            "team": [{"role": "Lead", "pane": "w1:p1"}, {"role": "Writer", "pane": "w1:p2"}]
        }))
        .unwrap();
        std::fs::write(&path, &raw).unwrap();
        (path, raw)
    }

    #[test]
    fn without_alert_lead_nothing_changes() {
        let (path, raw) = alert_run("off");
        let mut app = message_test_app();
        app.path = path.display().to_string();
        app.loaded.doc = serde_json::from_slice(&raw).unwrap();
        for _ in 0..20 {
            app.tick_alerts();
        }
        assert!(app.alerts.is_none() && app.alert_rx.is_none(), "no engine, no thread");
        assert_eq!(app.alert_status(), None, "no status line");
        assert!(!message::journal_path(&path).exists(), "no journal writes");
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Two views of one run: only the one holding the alert lease marks the
    /// working pane, and quitting it puts the label back.
    #[test]
    fn only_the_view_with_the_alert_lease_marks_working_panes() {
        use crate::marker::tests::Fake;
        let (path, _) = alert_run("marks");
        let doc = serde_json::json!({
            "dagr": 3, "run": {"id": "r", "orchestrator": {"pane": "w1:p1"}},
            "tasks": [{"id": "T7", "state": "working", "attempts": [
                {"id": "a", "state": "working", "actor": "Writer", "locator": {"pane": "w1:p2"}}]}],
            "team": [{"role": "Lead", "pane": "w1:p1"},
                     {"role": "Writer", "pane": "w1:p2", "task": "T7"}]
        });
        let view = |fake: &Fake| {
            let mut app = message_test_app();
            app.path = path.display().to_string();
            app.loaded.doc = serde_json::from_value(doc.clone()).unwrap();
            app.alert_settings = Some(alert::Settings { grace: Duration::ZERO, silent: Duration::ZERO });
            app.markers = Some(marker::Flasher::start(Box::new(fake.clone()), Duration::from_millis(10)));
            app.tick_alerts();
            app
        };
        let panes = [("w1:p1", Some("lead")), ("w1:p2", Some("writer"))];
        let (held, other) = (Fake::with(&panes), Fake::with(&panes));
        let first = view(&held);
        let second = view(&other);
        let until = Instant::now() + Duration::from_secs(2);
        while held.label("w1:p2").as_deref() == Some("writer") && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(held.label("w1:p2").unwrap().ends_with(" T7 · writer"), "{:?}", held.label("w1:p2"));
        assert!(held.state().renames.iter().all(|(pane, _)| pane == "w1:p2"));
        let calls = { let s = other.state(); (s.lists, s.renames.len()) };
        assert_eq!(calls, (0, 0), "no lease, no calls");
        drop(second);
        drop(first);
        assert_eq!(held.label("w1:p2").as_deref(), Some("writer"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn alert_lead_without_live_state_waits_and_never_writes_the_record() {
        let (path, raw) = alert_run("on");
        let mut app = message_test_app();
        app.path = path.display().to_string();
        app.loaded.doc = serde_json::from_slice(&raw).unwrap();
        app.alert_settings = Some(alert::Settings { grace: Duration::ZERO, silent: Duration::ZERO });
        for _ in 0..20 {
            app.tick_alerts();
        }
        assert!(app.alert_rx.is_none(), "no live Herdr state: nothing is sent");
        assert_eq!(app.alert_status().as_deref(), Some("alerts on · 0 sent · paused: no live Herdr state"));
        assert!(!message::journal_path(&path).exists());
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        // A working attempt outside the team still gets a Herdr reader.
        app.loaded.doc = serde_json::from_value(serde_json::json!({
            "dagr": 3, "run": {"id": "r", "orchestrator": {"pane": "w1:p1"}},
            "tasks": [{"id": "T", "state": "working", "attempts": [
                {"id": "t1", "state": "working", "locator": {"pane": "w1:p5"}}]}]
        }))
        .unwrap();
        app.follow_team();
        assert!(app.team_live.is_some(), "alerts read Herdr for attempt panes");
        app.alert_settings = None;
        app.follow_team();
        assert!(app.team_live.is_none(), "without alerts that run needs no reader");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn the_team_reader_starts_only_for_a_team_with_panes_or_folders() {
        let mut app = message_test_app();
        app.follow_team();
        assert!(app.team_live.is_none(), "no team, no thread");
        app.loaded.doc = serde_json::from_value(serde_json::json!({
            "dagr": 3, "run": {"id": "r"}, "tasks": [],
            "team": [{"role": "Lead", "branch": "main"}, {"agent": "no role", "pane": "w1:p9"}]
        }))
        .unwrap();
        app.follow_team();
        assert!(app.team_live.is_none(), "roles without panes or folders need no reader");
        app.loaded.doc = serde_json::from_value(serde_json::json!({
            "dagr": 3, "run": {"id": "r"}, "tasks": [],
            "team": [{"role": "Lead", "pane": "w1:p1", "branch": "main"}]
        }))
        .unwrap();
        app.follow_team();
        assert!(app.team_live.is_some());
        app.loaded.doc = empty_doc();
        app.follow_team();
        assert!(app.team_live.is_none(), "the reader stops with the team");
    }
}
