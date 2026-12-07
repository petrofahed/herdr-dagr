//! Operator → orchestrator messages. dagr records and transports intent;
//! it does not interpret it or run a second workflow engine. Prompt starters
//! are editable text, authority is a separate explicit field, and the
//! immutable journal is written before Herdr receives the message.

use crate::contract::Doc;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CONFIG_LIMIT: u64 = 64 * 1024;
pub const MESSAGE_LIMIT: usize = 32 * 1024;
const ACTION_LIMIT: usize = 9;
static MESSAGE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Authority {
    /// Gather/think/recommend, then return the decision to the user.
    Recommend,
    /// The orchestrator may decide and continue within existing scope.
    Decide,
}

impl Authority {
    pub fn label(self) -> &'static str {
        match self {
            Authority::Recommend => "return to me",
            Authority::Decide => "may decide + continue",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Authority::Recommend => Authority::Decide,
            Authority::Decide => Authority::Recommend,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Starter {
    pub id: String,
    pub label: String,
    pub prompt: String,
    pub authority: Authority,
}

#[derive(Deserialize)]
struct ConfigFile {
    version: Option<u64>,
    #[serde(default = "yes")]
    include_defaults: bool,
    #[serde(default)]
    actions: Vec<Starter>,
}

fn yes() -> bool {
    true
}

pub struct Config {
    pub starters: Vec<Starter>,
    pub path: PathBuf,
    pub warning: Option<String>,
}

pub fn defaults() -> Vec<Starter> {
    vec![
        Starter {
            id: "use-judgment".into(),
            label: "Use judgment".into(),
            prompt: "Use your best judgment on this and continue within the current scope.".into(),
            authority: Authority::Decide,
        },
        Starter {
            id: "get-guidance".into(),
            label: "Get guidance".into(),
            prompt: "Get independent guidance, synthesize it, and return with a recommendation."
                .into(),
            authority: Authority::Recommend,
        },
        Starter {
            id: "snooze".into(),
            label: "Snooze".into(),
            prompt: "Snooze this for now; keep monitoring it and surface it again when it becomes urgent or blocks downstream work."
                .into(),
            authority: Authority::Decide,
        },
    ]
}

pub fn config_path(run_path: &Path) -> PathBuf {
    run_path.parent().unwrap_or_else(|| Path::new(".")).join("actions.json")
}

pub fn journal_path(run_path: &Path) -> PathBuf {
    run_path.parent().unwrap_or_else(|| Path::new(".")).join("messages.jsonl")
}

/// Invalid optional configuration never takes down the run viewer: built-ins
/// remain available and the pane discloses the exact file problem.
pub fn load_config(run_path: &Path) -> Config {
    let path = config_path(run_path);
    let raw = match std::fs::metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Config { starters: defaults(), path, warning: None };
        }
        Err(e) => {
            return Config {
                starters: defaults(),
                path: path.clone(),
                warning: Some(format!("cannot read {}: {e}", path.display())),
            };
        }
        Ok(meta) if meta.len() > CONFIG_LIMIT => {
            return Config {
                starters: defaults(),
                path: path.clone(),
                warning: Some(format!("{} is larger than 64 KiB", path.display())),
            };
        }
        Ok(_) => match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(e) => {
                return Config {
                    starters: defaults(),
                    path: path.clone(),
                    warning: Some(format!("cannot read {}: {e}", path.display())),
                };
            }
        },
    };
    let parsed: ConfigFile = match serde_json::from_str(&raw) {
        Ok(c) => c,
        Err(e) => {
            return Config {
                starters: defaults(),
                path: path.clone(),
                warning: Some(format!("invalid {}: {e}", path.display())),
            };
        }
    };
    if parsed.version.is_some_and(|version| version != 1) {
        return Config {
            starters: defaults(),
            path: path.clone(),
            warning: Some(format!(
                "invalid {}: unsupported actions config version (expected 1)",
                path.display()
            )),
        };
    }
    let mut starters = if parsed.include_defaults { defaults() } else { Vec::new() };
    for custom in parsed.actions {
        if custom.id.trim().is_empty()
            || custom.label.trim().is_empty()
            || custom.prompt.trim().is_empty()
            || custom.id.len() > 128
            || custom.label.len() > 80
            || custom.prompt.len() > MESSAGE_LIMIT
            || custom.id.chars().any(char::is_control)
            || custom.label.chars().any(char::is_control)
            || custom
                .prompt
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Config {
                starters: defaults(),
                path: path.clone(),
                warning: Some(format!(
                    "invalid {}: every action needs safe, nonempty id, label, and prompt",
                    path.display()
                )),
            };
        }
        if let Some(slot) = starters.iter_mut().find(|s| s.id == custom.id) {
            *slot = custom;
        } else {
            starters.push(custom);
        }
    }
    if starters.is_empty() {
        return Config {
            starters: defaults(),
            path: path.clone(),
            warning: Some(format!("{} declares no actions; using defaults", path.display())),
        };
    }
    let warning = (starters.len() > ACTION_LIMIT).then(|| {
        format!(
            "{} declares more than {ACTION_LIMIT} actions; only the first {ACTION_LIMIT} are shown",
            path.display()
        )
    });
    starters.truncate(ACTION_LIMIT);
    Config { starters, path, warning }
}

#[derive(Clone, Debug)]
pub struct Draft {
    pub target: String,
    pub text: String,
    pub authority: Authority,
    pub starter: usize,
    pub starter_id: String,
    base: String,
}

impl Draft {
    pub fn from_starter(target: String, starters: &[Starter], starter: usize) -> Self {
        let idx = starter.min(starters.len().saturating_sub(1));
        let picked = starters.get(idx).cloned().unwrap_or_else(|| defaults()[0].clone());
        let base = picked.prompt.trim().to_string();
        Draft {
            target,
            text: format!("{base}\n"),
            authority: picked.authority,
            starter: idx,
            starter_id: picked.id,
            base,
        }
    }

    /// Change the starter without discarding instructions appended after
    /// its prefill. Editing is tail-oriented in the TUI, so this preserves
    /// the common "pick guidance, add model details, compare another
    /// starter" flow while still allowing Ctrl-U to begin from scratch.
    pub fn switch_to(self, starters: &[Starter], starter: usize) -> Self {
        let extra = if self.text.is_empty() {
            String::new()
        } else if self.base.starts_with(&self.text) {
            // The user only backspaced into the prefill; there is no custom
            // suffix to preserve or duplicate under the next starter.
            String::new()
        } else {
            self.text
                .strip_prefix(&self.base)
                .unwrap_or(&self.text)
                .trim_start_matches('\n')
                .to_string()
        };
        let mut next = Self::from_starter(self.target, starters, starter);
        if !extra.is_empty() {
            next.text.push_str(&extra);
        }
        next
    }
}

#[derive(Clone, Debug)]
enum Destination {
    Pane(String),
    Agent(String),
}

impl Destination {
    fn target(&self) -> &str {
        match self {
            Destination::Pane(s) | Destination::Agent(s) => s,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Destination::Pane(_) => "pane",
            Destination::Agent(_) => "agent",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Submission {
    pub id: String,
    run: String,
    journal: PathBuf,
    destination: Destination,
    envelope: String,
}

#[derive(Clone, Debug)]
pub struct Summary {
    pub id: String,
    pub target: String,
    pub starter: String,
    pub text: String,
    pub authority: Authority,
    pub status: String,
    queued_at_ms: u128,
}

/// Reconstruct current delivery state from the append-only journal. Unknown
/// record kinds are ignored so future receipts remain backward compatible.
pub fn read_summaries(run_path: &Path, run_id: Option<&str>) -> Result<Vec<Summary>, String> {
    let path = journal_path(run_path);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let mut by_id: std::collections::HashMap<String, Summary> =
        std::collections::HashMap::new();
    for (line_no, line) in std::io::BufReader::new(file).lines().enumerate() {
        let line = line.map_err(|e| {
            format!("cannot read {} line {}: {e}", path.display(), line_no + 1)
        })?;
        if line.trim().is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(&line).map_err(|e| {
            format!("invalid {} line {}: {e}", path.display(), line_no + 1)
        })?;
        let kind = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let id = value.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if id.is_empty() {
            continue;
        }
        if kind == "message_queued" {
            if value.get("run").and_then(|v| v.as_str()) != run_id {
                continue;
            }
            let authority = match value.get("authority").and_then(|v| v.as_str()) {
                Some("decide") => Authority::Decide,
                _ => Authority::Recommend,
            };
            by_id.insert(
                id.to_string(),
                Summary {
                    id: id.to_string(),
                    target: value
                        .get("task")
                        .or_else(|| value.get("target"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    starter: value
                        .get("starter")
                        .and_then(|v| v.as_str())
                        .unwrap_or("legacy")
                        .to_string(),
                    text: value
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    authority,
                    status: "recorded".into(),
                    queued_at_ms: value
                        .get("queued_at_ms")
                        .and_then(|v| v.as_u64())
                        .map(u128::from)
                        .unwrap_or(0),
                },
            );
        } else if value.get("run").and_then(|v| v.as_str()) == run_id {
            let Some(summary) = by_id.get_mut(id) else { continue };
            summary.status = match kind {
                "message_delivered" => "delivered",
                "message_delivery_failed" => "delivery failed",
                _ => continue,
            }
            .into();
        }
    }
    let mut out: Vec<Summary> = by_id.into_values().collect();
    out.sort_by(|a, b| (a.queued_at_ms, &a.id).cmp(&(b.queued_at_ms, &b.id)));
    Ok(out)
}

fn millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn fnv64(parts: &[&[u8]]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for part in parts {
        for b in *part {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn append_json(path: &Path, value: &serde_json::Value) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|e| format!("cannot append {}: {e}", path.display()))?;
    let mut line = serde_json::to_vec(value)
        .map_err(|e| format!("cannot encode {}: {e}", path.display()))?;
    line.push(b'\n');
    file.write_all(&line)
        .and_then(|()| file.flush())
        .and_then(|()| file.sync_data())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn envelope_field(value: &str) -> String {
    value
        .chars()
        .flat_map(|c| match c {
            '\n' => "\\n".chars().collect::<Vec<_>>(),
            '\r' => "\\r".chars().collect(),
            '\t' => "\\t".chars().collect(),
            c if c.is_control() => format!("\\u{{{:x}}}", c as u32).chars().collect(),
            c => vec![c],
        })
        .collect()
}

/// A draft may only target the same unambiguous task identity that the TUI
/// can select. Re-check at submission because the run can reload while the
/// composer is open.
pub(crate) fn unique_task_target(doc: &Doc, target: &str) -> bool {
    if !crate::contract::valid_identity(target) {
        return false;
    }
    let tasks = doc.tasks.as_deref().unwrap_or(&[]);
    let task_matches = tasks.iter().filter(|task| task.id.as_deref() == Some(target)).count();
    let attempt_collision = tasks
        .iter()
        .flat_map(|task| task.attempts.iter())
        .any(|attempt| attempt.id.as_deref() == Some(target));
    let project_row_collision = doc.projects.iter().any(|project| {
        project.id.as_deref().is_some_and(|id| format!("project:{id}") == target)
    });
    task_matches == 1 && !attempt_collision && !project_row_collision
}

/// The one place messages and alerts may go: `run.orchestrator`, by pane
/// when it names one, else by agent.
fn orchestrator_destination(doc: &Doc) -> Result<Destination, String> {
    let locator = doc.run.as_ref().and_then(|run| run.orchestrator.as_ref()).ok_or_else(|| {
        "run.orchestrator is not declared — the producer must record its pane or agent locator"
            .to_string()
    })?;
    if let Some(pane) = locator.pane.as_deref().filter(|s| !s.is_empty()) {
        Ok(Destination::Pane(pane.to_string()))
    } else if let Some(agent) = locator.agent.as_deref().filter(|s| !s.is_empty()) {
        Ok(Destination::Agent(agent.to_string()))
    } else {
        Err("run.orchestrator names neither pane nor agent".into())
    }
}

/// The orchestrator target in `doc` (pane, else agent), if it declares one.
pub fn orchestrator_target(doc: &Doc) -> Option<String> {
    orchestrator_destination(doc).ok().map(|d| d.target().to_string())
}

/// Persist the immutable raw intent before returning work that may be sent.
pub fn prepare(
    run_path: &Path,
    doc: &Doc,
    target: &str,
    starter: &str,
    text: &str,
    authority: Authority,
) -> Result<Submission, String> {
    if text.trim().is_empty() {
        return Err("message is empty".into());
    }
    if text.len() > MESSAGE_LIMIT {
        return Err("message is larger than 32 KiB".into());
    }
    let run = doc.run.as_ref().ok_or_else(|| "run block is missing".to_string())?;
    let run_id = run
        .id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "run.id is missing".to_string())?;
    if !unique_task_target(doc, target) {
        return Err(format!(
            "task {target:?} is no longer in this run as one unique valid target — re-select a current row"
        ));
    }
    let destination = orchestrator_destination(doc)?;
    if starter.trim().is_empty() {
        return Err("message starter is missing".into());
    }
    let queued_at_ms = millis();
    let revision = doc
        .generated_at
        .as_deref()
        .filter(|revision| !revision.is_empty())
        .ok_or_else(|| "generated_at is missing — cannot record the document revision".to_string())?;
    let sequence = MESSAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let hash = fnv64(&[
        run_id.as_bytes(),
        revision.as_bytes(),
        target.as_bytes(),
        text.as_bytes(),
        queued_at_ms.to_string().as_bytes(),
        std::process::id().to_string().as_bytes(),
        sequence.to_string().as_bytes(),
    ]);
    let id = format!("msg-{hash:016x}");
    let journal = journal_path(run_path);
    let record = serde_json::json!({
        "type": "message_queued",
        "id": id,
        "queued_at_ms": queued_at_ms,
        "run": run_id,
        "revision": revision,
        "task": target,
        "starter": starter,
        "authority": authority,
        "text": text,
        "destination": {"kind": destination.kind(), "target": destination.target()},
    });
    append_json(&journal, &record)?;
    let envelope = format!(
        "[DAGR OPERATOR MESSAGE]\nmessage_id: {id}\nrun: {}\nrevision: {}\ntarget: {}\nstarter: {}\nauthority: {}\n\n{text}\n\nAcknowledge this message. Preserve message_id in any resolution event you append to the run file.",
        envelope_field(run_id),
        envelope_field(revision),
        envelope_field(target),
        envelope_field(starter),
        match authority {
            Authority::Recommend => "recommend_and_return",
            Authority::Decide => "may_decide_and_continue",
        }
    );
    Ok(Submission {
        id,
        run: run_id.to_string(),
        journal,
        destination,
        envelope,
    })
}

/// Queue through Herdr, then append a delivery receipt. A failed transport
/// never erases the already-recorded operator intent.
pub fn deliver(submission: Submission) -> String {
    deliver_with(submission, crate::herdr::prompt)
}

fn deliver_with(
    submission: Submission,
    prompt: impl FnOnce(&str, &str) -> Result<(), String>,
) -> String {
    let result = prompt(submission.destination.target(), &submission.envelope);
    let (kind, detail) = match result {
        Ok(()) => ("message_delivered", None),
        Err(e) => ("message_delivery_failed", Some(e)),
    };
    let mut record = serde_json::json!({
        "type": kind,
        "id": submission.id,
        "run": submission.run,
        "at_ms": millis(),
    });
    if let Some(detail) = detail.as_deref() {
        record["detail"] = serde_json::Value::String(detail.to_string());
    }
    let journal_result = append_json(&submission.journal, &record);
    match (kind, detail, journal_result) {
        ("message_delivered", _, Ok(())) => format!("queued {} to orchestrator", submission.id),
        ("message_delivered", _, Err(e)) => {
            format!("queued {}, but delivery receipt failed: {e}", submission.id)
        }
        (_, Some(e), Ok(())) => format!("{} recorded; delivery failed: {e}", submission.id),
        (_, Some(e), Err(j)) => format!("delivery failed: {e}; receipt failed: {j}"),
        _ => format!("{} recorded", submission.id),
    }
}

// ── dagr alerts to the Lead (`dagr view --alert-lead`) ───────────────

/// Every alert line, and so every alert message, starts with this.
pub const ALERT_PREFIX: &str = "dagr alert";

/// One alert as journaled and sent: its dedupe key
/// (`pane|task/attempt|condition|onset_ms`), the watched pane it is about,
/// and its one line of text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertItem {
    pub key: String,
    pub pane: String,
    pub condition: &'static str,
    pub line: String,
}

/// Journal a batch of alerts (one `alert_queued` line each, sharing one
/// message id) and return the message to send. Not tied to a selected task
/// and not to `generated_at`. Refuses, before journaling, a destination
/// that is one of the watched panes: alerts only ever reach the
/// orchestrator.
pub fn prepare_alert(run_path: &Path, doc: &Doc, items: &[AlertItem]) -> Result<Submission, String> {
    if items.is_empty() {
        return Err("no alerts to send".into());
    }
    if items.iter().any(|i| !i.line.starts_with(ALERT_PREFIX) || i.line.contains('\n')) {
        return Err("an alert must be one line starting with \"dagr alert\"".into());
    }
    let run_id = doc
        .run
        .as_ref()
        .and_then(|run| run.id.as_deref())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "run.id is missing".to_string())?;
    let destination = orchestrator_destination(doc)?;
    let own = crate::alert::orchestrator_panes(doc);
    if items.iter().any(|i| i.pane == destination.target() || own.contains(&i.pane)) {
        return Err(format!(
            "refused: alert target {} is a watched session, not the orchestrator",
            destination.target()
        ));
    }
    let text = items.iter().map(|i| i.line.as_str()).collect::<Vec<_>>().join("\n");
    if text.len() > MESSAGE_LIMIT {
        return Err("alert message is larger than 32 KiB".into());
    }
    let queued_at_ms = millis();
    let sequence = MESSAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let keys = items.iter().map(|i| i.key.as_str()).collect::<Vec<_>>().join("\n");
    let hash = fnv64(&[
        run_id.as_bytes(),
        keys.as_bytes(),
        queued_at_ms.to_string().as_bytes(),
        std::process::id().to_string().as_bytes(),
        sequence.to_string().as_bytes(),
    ]);
    let id = format!("alert-{hash:016x}");
    let journal = journal_path(run_path);
    for item in items {
        let mut record = serde_json::json!({
            "type": "alert_queued",
            "id": id,
            "queued_at_ms": queued_at_ms,
            "run": run_id,
            "key": item.key,
            "condition": item.condition,
            "pane": item.pane,
            "text": item.line,
            "destination": {"kind": destination.kind(), "target": destination.target()},
        });
        if let Some(revision) = doc.generated_at.as_deref().filter(|r| !r.is_empty()) {
            record["revision"] = serde_json::Value::String(revision.to_string());
        }
        append_json(&journal, &record)?;
    }
    Ok(Submission { id, run: run_id.to_string(), journal, destination, envelope: text })
}

/// Send a prepared alert message, then journal its receipt. Fails closed:
/// a destination other than `expected` (the orchestrator of the record as
/// it is now) is never prompted; the refusal is journaled as a failed
/// delivery.
pub fn deliver_alert(submission: &Submission, expected: &str, session: Option<&str>) -> Result<(), String> {
    deliver_alert_with(submission, expected, |target, text| {
        crate::herdr::prompt_in(session, target, text)
    })
}

pub(crate) fn deliver_alert_with(
    submission: &Submission,
    expected: &str,
    prompt: impl FnOnce(&str, &str) -> Result<(), String>,
) -> Result<(), String> {
    let target = submission.destination.target();
    let result = if expected.is_empty() || target != expected {
        Err(format!("refused: {target} is not the orchestrator"))
    } else {
        prompt(target, &submission.envelope)
    };
    let mut record = serde_json::json!({
        "type": if result.is_ok() { "message_delivered" } else { "message_delivery_failed" },
        "id": submission.id,
        "run": submission.run,
        "at_ms": millis(),
    });
    if let Err(detail) = &result {
        record["detail"] = serde_json::Value::String(detail.clone());
    }
    // A lost receipt does not make this view retry: the caller gets the
    // prompt's own result. It can still cause one resend across a restart:
    // the journal then holds the alert as queued without a delivery, so the
    // next view reads it as undelivered and sends it again.
    let _ = append_json(&submission.journal, &record);
    result
}

/// One alert-related journal line, as [`read_alert_entries`] returns it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AlertEntry {
    /// `alert_queued`: the alert `key` went into message `id`.
    Queued { id: String, key: String },
    /// `message_delivered` for message `id` (any message; alert ids map
    /// back to their keys).
    Delivered { id: String },
    /// `alert_cleared`: the condition `key` was seen clear.
    Cleared { key: String },
}

/// This run's alert lines and delivery receipts, in journal order. Lines
/// of other kinds or other runs, and lines that do not parse, are skipped.
pub fn read_alert_entries(run_path: &Path, run_id: Option<&str>) -> Vec<AlertEntry> {
    let Ok(file) = std::fs::File::open(journal_path(run_path)) else { return Vec::new() };
    std::io::BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter(|line| line.contains("\"alert_") || line.contains("\"message_delivered\""))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(&line).ok())
        .filter(|v| v.get("run").and_then(|r| r.as_str()) == run_id)
        .filter_map(|v| {
            let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
            match v.get("type").and_then(|t| t.as_str())? {
                "alert_queued" => Some(AlertEntry::Queued { id: text("id")?, key: text("key")? }),
                "message_delivered" => Some(AlertEntry::Delivered { id: text("id")? }),
                "alert_cleared" => Some(AlertEntry::Cleared { key: text("key")? }),
                _ => None,
            }
        })
        .collect()
}

/// Journal that an alerted condition (`key` = `pane|work|condition|onset`)
/// was seen clear, so a later view sends its return.
pub fn journal_alert_cleared(run_path: &Path, run_id: Option<&str>, key: &str) -> Result<(), String> {
    let run = run_id.filter(|id| !id.is_empty()).ok_or_else(|| "run.id is missing".to_string())?;
    append_json(
        &journal_path(run_path),
        &serde_json::json!({"type": "alert_cleared", "run": run, "key": key, "at_ms": millis()}),
    )
}

// ── the alert lease: one sending `--alert-lead` view per run ─────────

/// How often the view holding the alert lease renews it.
pub const LEASE_RENEW: Duration = Duration::from_secs(2);
/// A lease not renewed for longer than this is stale: another view may
/// take it over. Over 3× the renew time.
pub const LEASE_TIMEOUT: Duration = Duration::from_secs(10);
/// A holder that could not renew for this long (the file stayed locked by
/// another view) stops sending until it renews again. A delivery it starts
/// just before that (up to the 5 s prompt limit) still ends before its lease
/// can go stale: `LEASE_HOLD + PROMPT_TIMEOUT < LEASE_TIMEOUT`.
pub const LEASE_HOLD: Duration = Duration::from_secs(4);
const _: () = {
    assert!(LEASE_RENEW.as_millis() < LEASE_HOLD.as_millis());
    assert!(LEASE_TIMEOUT.as_millis() >= 3 * LEASE_RENEW.as_millis());
    assert!(LEASE_HOLD.as_millis() + crate::herdr::PROMPT_TIMEOUT.as_millis() < LEASE_TIMEOUT.as_millis());
};
static LEASE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// The alert lease of run `run_id`, beside `messages.jsonl`: one file per
/// run id, since sibling runs may share the directory.
pub fn lease_path(run_path: &Path, run_id: Option<&str>) -> PathBuf {
    let tag = fnv64(&[run_id.unwrap_or("").as_bytes()]);
    run_path.parent().unwrap_or_else(|| Path::new(".")).join(format!("alerts-{tag:016x}.lock"))
}

/// What a view knows of its run's alert lease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lease {
    /// Not looked at yet.
    Unknown,
    /// This view holds it: it alone sends alerts.
    Held,
    /// Another live view holds it (its process id, for the heading).
    Other(Option<u32>),
    /// The lease file could not be used.
    Failed(String),
}

/// The lease file's content. An empty file is a free lease.
#[derive(Deserialize, Serialize)]
struct LeaseRecord {
    holder: String,
    pid: Option<u32>,
    run: Option<String>,
    heartbeat_ms: u64,
}

/// A single-holder lease for sending alerts. The holder writes a heartbeat
/// (`now`, so tests run on a fake clock); a heartbeat older than
/// [`LEASE_TIMEOUT`] is stale. Each step reads, decides and writes under an
/// OS file lock held only for that step, so two views never both win; the
/// token, not the process id, says who holds it.
pub struct AlertLease {
    path: PathBuf,
    token: String,
    run: Option<String>,
    state: Lease,
    renewed: Option<SystemTime>,
    /// Content that does not parse, and when this view first saw it.
    bad: Option<(Vec<u8>, SystemTime)>,
}

fn epoch_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn open_lease(path: &Path, create: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(create).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Replace the whole lease content through the locked handle. No fsync:
/// other views read it through the same OS cache, and after a crash a lost
/// heartbeat only makes the lease stale sooner.
fn write_lease(file: &mut std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Seek;
    file.set_len(0)?;
    file.seek(std::io::SeekFrom::Start(0))?;
    file.write_all(bytes)
}

impl AlertLease {
    pub fn new(run_path: &Path, run_id: Option<&str>) -> AlertLease {
        let sequence = LEASE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        AlertLease {
            path: lease_path(run_path, run_id),
            token: format!("{}-{}-{sequence}", std::process::id(), millis()),
            run: run_id.map(str::to_string),
            state: Lease::Unknown,
            renewed: None,
            bad: None,
        }
    }

    pub fn state(&self) -> &Lease {
        &self.state
    }

    /// One lease step at `now`: hold on (renewing every [`LEASE_RENEW`]),
    /// take a free or stale lease, or see another holder. A lease file
    /// another view is using this instant keeps the last state.
    pub fn poll(&mut self, now: SystemTime) -> &Lease {
        match self.step(now) {
            Ok(Some(state)) => self.state = state,
            Ok(None) => {
                let late = self.renewed.map_or(true, |r| now.duration_since(r).map_or(false, |d| d >= LEASE_HOLD));
                if self.state == Lease::Held && late {
                    self.state = Lease::Unknown;
                }
            }
            Err(e) => self.state = Lease::Failed(e),
        }
        &self.state
    }

    fn step(&mut self, now: SystemTime) -> Result<Option<Lease>, String> {
        // Declared before `file`, so it is dropped after it.
        #[cfg(test)]
        let _fence = crate::team::fence_read();
        let mut file = open_lease(&self.path, true).map_err(|e| e.to_string())?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(e)) => return Err(e.to_string()),
        }
        let mut raw = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut raw).map_err(|e| e.to_string())?;
        let current: Option<LeaseRecord> = serde_json::from_slice(&raw).ok();
        let stale = |heartbeat_ms: u64| epoch_ms(now).saturating_sub(heartbeat_ms) > LEASE_TIMEOUT.as_millis() as u64;
        let free = match &current {
            Some(c) if c.holder == self.token => {
                let due = self.renewed.map_or(true, |r| now.duration_since(r).map_or(true, |d| d >= LEASE_RENEW));
                if !due {
                    return Ok(Some(Lease::Held));
                }
                true
            }
            Some(c) => stale(c.heartbeat_ms),
            None if raw.iter().all(u8::is_ascii_whitespace) => true,
            None => {
                // unreadable: stale once it stayed the same for the timeout
                match &self.bad {
                    Some((seen, since)) if *seen == raw => {
                        now.duration_since(*since).is_ok_and(|d| d > LEASE_TIMEOUT)
                    }
                    _ => {
                        self.bad = Some((raw.clone(), now));
                        false
                    }
                }
            }
        };
        if !free {
            return Ok(Some(Lease::Other(current.and_then(|c| c.pid))));
        }
        let record = LeaseRecord {
            holder: self.token.clone(),
            pid: Some(std::process::id()),
            run: self.run.clone(),
            heartbeat_ms: epoch_ms(now),
        };
        let bytes = serde_json::to_vec(&record).map_err(|e| e.to_string())?;
        write_lease(&mut file, &bytes).map_err(|e| e.to_string())?;
        self.renewed = Some(now);
        self.bad = None;
        Ok(Some(Lease::Held))
    }

    /// Give the lease up if this view holds it, so another view takes it
    /// over at once. Best effort: else it goes stale after the timeout.
    pub fn release(&mut self) {
        if self.state != Lease::Held {
            return;
        }
        self.state = Lease::Unknown;
        self.renewed = None;
        #[cfg(test)]
        let _fence = crate::team::fence_read();
        let Ok(mut file) = open_lease(&self.path, false) else { return };
        let mut locked = false;
        for _ in 0..20 {
            match file.try_lock() {
                Ok(()) => {
                    locked = true;
                    break;
                }
                Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
                Err(std::fs::TryLockError::Error(_)) => return,
            }
        }
        if !locked {
            return;
        }
        let mut raw = Vec::new();
        if std::io::Read::read_to_end(&mut file, &mut raw).is_err() {
            return;
        }
        let mine = serde_json::from_slice::<LeaseRecord>(&raw).is_ok_and(|c| c.holder == self.token);
        if mine {
            let _ = write_lease(&mut file, b"");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_run(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dagr-message-{name}-{}-{}",
            std::process::id(),
            millis()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("run.json")
    }

    #[test]
    fn defaults_stay_small_and_authority_is_explicit() {
        let d = defaults();
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].authority, Authority::Decide);
        assert_eq!(d[1].authority, Authority::Recommend);
    }

    #[test]
    fn config_can_override_a_default_and_add_one() {
        let run = temp_run("config");
        let cfg = config_path(&run);
        std::fs::write(
            &cfg,
            r#"{"version":1,"actions":[
              {"id":"get-guidance","label":"Council","prompt":"Ask two reviewers.","authority":"recommend"},
              {"id":"custom","label":"Custom","prompt":"Do the custom thing.","authority":"decide"}
            ]}"#,
        )
        .unwrap();
        let loaded = load_config(&run);
        assert!(loaded.warning.is_none());
        assert_eq!(loaded.starters.len(), 4);
        assert_eq!(loaded.starters[1].label, "Council");
        let draft = Draft::from_starter("G1".into(), &loaded.starters, 1);
        assert_eq!(draft.starter_id, "get-guidance");
        assert_eq!(draft.text, "Ask two reviewers.\n");
        assert_eq!(draft.authority, Authority::Recommend);
        let _ = std::fs::remove_dir_all(run.parent().unwrap());
    }

    #[test]
    fn unsupported_config_version_is_visible_and_falls_back_safely() {
        let run = temp_run("config-version");
        std::fs::write(
            config_path(&run),
            r#"{"version":99,"include_defaults":false,"actions":[
              {"id":"surprise","label":"Surprise","prompt":"Do it.","authority":"decide"}
            ]}"#,
        )
        .unwrap();
        let loaded = load_config(&run);
        assert_eq!(loaded.starters, defaults());
        assert!(loaded.warning.as_deref().is_some_and(|w| w.contains("expected 1")));
        let _ = std::fs::remove_dir_all(run.parent().unwrap());
    }

    #[test]
    fn switching_starters_keeps_appended_operator_detail() {
        let starters = defaults();
        let mut draft = Draft::from_starter("G1".into(), &starters, 0);
        draft.text.push_str("Use sol5.6 max and one independent reviewer.");
        let draft = draft.switch_to(&starters, 1);
        assert!(draft.text.starts_with(&starters[1].prompt));
        assert!(draft.text.ends_with("Use sol5.6 max and one independent reviewer."));
        assert_eq!(draft.authority, Authority::Recommend);
        assert_eq!(draft.starter_id, "get-guidance");
    }

    #[test]
    fn composer_submission_delivers_once_and_persists_the_exact_resolution() {
        let run_path = temp_run("journal");
        let doc: Doc = serde_json::from_str(
            r#"{"dagr":3,"run":{"id":"r","orchestrator":{"pane":"wX:p1"}},"generated_at":"2026-08-17T01:02:03Z","tasks":[{"id":"G1"}]}"#,
        )
        .unwrap();
        let mut draft = Draft::from_starter("G1".into(), &defaults(), 1);
        draft.text.push_str("Use sol5.6 max, high reasoning, and two independent agents.  \n");
        let exact_text = draft.text.clone();
        let sub = prepare(
            &run_path,
            &doc,
            &draft.target,
            &draft.starter_id,
            &draft.text,
            draft.authority,
        )
        .unwrap();
        let id = sub.id.clone();
        let status = deliver_with(sub, |target, envelope| {
            assert_eq!(target, "wX:p1");
            assert!(envelope.contains("target: G1"));
            assert!(envelope.contains("authority: recommend_and_return"));
            assert!(envelope.contains(&exact_text));
            Ok(())
        });
        assert_eq!(status, format!("queued {id} to orchestrator"));

        let raw = std::fs::read_to_string(journal_path(&run_path)).unwrap();
        let records: Vec<serde_json::Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 2, "one intent and one delivery receipt: {raw}");
        assert_eq!(records[0]["type"], "message_queued");
        assert_eq!(records[0]["run"], "r");
        assert_eq!(records[0]["task"], "G1");
        assert_eq!(records[0]["revision"], "2026-08-17T01:02:03Z");
        assert_eq!(records[0]["starter"], "get-guidance");
        assert_eq!(records[0]["authority"], "recommend");
        assert_eq!(records[0]["text"], exact_text);
        assert_eq!(records[1]["type"], "message_delivered");
        append_json(
            &journal_path(&run_path),
            &serde_json::json!({
                "type":"message_queued","id":"other","queued_at_ms":1,
                "run":"another-run","target":"G1","authority":"decide","text":"not ours"
            }),
        )
        .unwrap();
        let summaries = read_summaries(&run_path, Some("r")).unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].status, "delivered");
        assert_eq!(summaries[0].target, "G1");
        assert_eq!(summaries[0].starter, "get-guidance");
        let _ = std::fs::remove_dir_all(run_path.parent().unwrap());
    }

    #[test]
    fn prepare_refuses_a_target_removed_by_a_live_reload() {
        let run_path = temp_run("stale-target");
        let doc: Doc = serde_json::from_str(
            r#"{"dagr":3,"run":{"id":"r","orchestrator":{"pane":"wX:p1"}},"tasks":[]}"#,
        )
        .unwrap();
        let error = prepare(&run_path, &doc, "gone", "use-judgment", "continue", Authority::Decide)
            .err()
            .expect("stale target must be refused");
        assert!(error.contains("no longer in this run"));
        assert!(!journal_path(&run_path).exists());
        let _ = std::fs::remove_dir_all(run_path.parent().unwrap());
    }

    #[test]
    fn prepare_refuses_a_target_duplicated_by_a_live_reload_before_journaling() {
        let run_path = temp_run("duplicate-target");
        let doc: Doc = serde_json::from_str(
            r#"{"dagr":3,"run":{"id":"r","orchestrator":{"pane":"wX:p1"}},"generated_at":"2026-08-20T01:02:03Z","tasks":[{"id":"A"},{"id":"A"}]}"#,
        )
        .unwrap();
        let error = prepare(&run_path, &doc, "A", "use-judgment", "continue", Authority::Decide)
            .err()
            .expect("ambiguous target must be refused");
        assert!(error.contains("one unique valid target"), "{error}");
        assert!(!journal_path(&run_path).exists());
        let _ = std::fs::remove_dir_all(run_path.parent().unwrap());
    }

    /// A child forked while a lease step has the file open shares its lock
    /// until it execs. On the fake clock that window spans many steps, so
    /// children started through `Tree::spawn` must not cost the holder a
    /// renewal (seen once on Linux CI as a lost lease).
    #[cfg(unix)]
    #[test]
    fn children_spawned_meanwhile_never_cost_the_holder_its_lease() {
        use std::os::unix::process::CommandExt;
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        use std::sync::Arc;
        let run = temp_run("lease-fork");
        let stop = Arc::new(AtomicBool::new(false));
        let spawned = Arc::new(AtomicUsize::new(0));
        let spawner = {
            let (stop, spawned) = (stop.clone(), spawned.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let mut cmd = std::process::Command::new("sh");
                    cmd.args(["-c", "true"]).stdin(std::process::Stdio::null());
                    cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
                    // SAFETY: the hook only sleeps; it widens the fork-to-exec
                    // window and makes std fork rather than posix_spawn.
                    unsafe {
                        cmd.pre_exec(|| {
                            std::thread::sleep(Duration::from_millis(20));
                            Ok(())
                        });
                    }
                    let mut tree = crate::team::Tree::spawn(&mut cmd).expect("sh starts");
                    let _ = tree.child.wait();
                    spawned.fetch_add(1, Ordering::Relaxed);
                }
            })
        };
        let t0 = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let (mut a, mut b) = (AlertLease::new(&run, Some("r1")), AlertLease::new(&run, Some("r1")));
        let start = std::time::Instant::now();
        let first = spawned.load(Ordering::Relaxed);
        let mut lost = None;
        let mut secs = 0;
        // At least 600 fake seconds, and at least 10 children started meanwhile.
        while secs <= 600
            || (spawned.load(Ordering::Relaxed) < first + 10 && start.elapsed() < Duration::from_secs(20))
        {
            let now = t0 + Duration::from_secs(secs);
            let (sa, sb) = (a.poll(now).clone(), b.poll(now).clone());
            if sa != Lease::Held || sb == Lease::Held {
                lost = Some((secs, sa, sb));
                break;
            }
            secs += 2;
        }
        let during = spawned.load(Ordering::Relaxed) - first;
        stop.store(true, Ordering::Relaxed);
        spawner.join().unwrap();
        a.release();
        let _ = std::fs::remove_dir_all(run.parent().unwrap());
        assert_eq!(lost, None, "after {during} children");
        assert!(during >= 10, "only {during} children started during the steps");
    }
}
