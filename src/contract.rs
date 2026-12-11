//! Serde types for the dagr run-state contract, v3 (see CONTRACT.md).
//!
//! Parsing is deliberately permissive: every field is optional at the type
//! level and unknown fields are ignored, so structurally sparse documents
//! parse and `check` reports their problems as findings. (A field of the
//! wrong JSON *type* still fails the whole serde parse and surfaces as a
//! single E001 — field-level findings apply to documents that parse.) The
//! exception is the descriptive fields (`run.purpose`, `projects[].description`,
//! `tasks[].description`, top-level `team`): producers wrote them before the
//! contract named them, so they are kept as raw JSON and a wrong type becomes
//! a specific finding (E190/E191/E194) instead of an E001 for the whole run.
//! The validator, not the type system, is the contract's enforcement surface.

// Fields parsed but not yet consumed are still contract surface (future
// renderer/analytics milestones); keep the schema complete without noise.
#![allow(dead_code)]

use serde::Deserialize;

/// Version 3 makes the contextual composer the sole user-facing action.
/// Versions 1 and 2 remain readable without activating their legacy argv.
pub const CONTRACT_VERSION: u64 = 3;
pub const CONTRACT_VERSIONS: &[u64] = &[1, 2, 3];

pub const TASK_STATES: &[&str] = &[
    "queued", "working", "review", "blocked", "done", "failed", "rejected", "canceled",
    "settled_unverified",
];
pub const ATTEMPT_STATES: &[&str] = &[
    "queued", "working", "done", "failed", "rejected", "settled_unverified", "lost",
];
/// Attempt states that require an `outcome`.
pub const TERMINAL_STATES: &[&str] = &["done", "failed", "rejected", "settled_unverified"];
pub const EVIDENCE_TIERS: &[&str] = &["verified", "reported", "heuristic", "asserted"];
pub const CAUSE_TYPES: &[&str] = &["initial", "sent_back", "gate_failed", "followup", "superseded"];
pub const FUTURE_ON: &[&str] = &["pass", "fail"];
pub const ATTRIBUTIONS: &[&str] = &["planned", "predicted"];
pub const EVENT_TYPES: &[&str] = &[
    "attempt_started", "attempt_settled", "promoted", "directive", "message_resolved", "note",
];
pub const DIRECTIVE_VERBS: &[&str] = &["reject", "unblock", "answer", "rule"];
/// Identities are interaction handles, not just labels. Empty/blank ids and
/// terminal-active controls cannot safely name a selectable row or action.
/// The validator reports them and the view keeps their rows visible but inert.
pub fn valid_identity(id: &str) -> bool {
    !id.trim().is_empty() && !id.chars().any(crate::style::terminal_active)
}

#[derive(Deserialize)]
pub struct Doc {
    pub dagr: Option<u64>,
    pub run: Option<Run>,
    pub generated_at: Option<String>,
    /// v2: recursive visual/organizational scopes. The run is the implicit
    /// root project; these are optional named descendants.
    #[serde(default)]
    pub projects: Vec<Project>,
    pub tasks: Option<Vec<Task>>,
    #[serde(default)]
    pub events: Vec<Event>,
    /// v1/v2 producer argv declarations are accepted as opaque history.
    /// v3 never validates, binds, expands, or executes this data.
    pub actions: Option<serde_json::Value>,
    /// Who is on the team: an array of member objects (see [`TeamMember`]).
    /// Kept as raw JSON so a wrong shape is a finding, not an E001; read it
    /// through [`Doc::team_members`].
    #[serde(default)]
    pub team: Option<serde_json::Value>,
}

impl Doc {
    /// The team as typed members. Lenient: entries that are not objects are
    /// skipped and fields that are not strings read as absent; `check`
    /// reports both.
    pub fn team_members(&self) -> Vec<TeamMember> {
        let Some(serde_json::Value::Array(slots)) = &self.team else {
            return Vec::new();
        };
        slots
            .iter()
            .filter_map(serde_json::Value::as_object)
            .map(|m| {
                let text = |key: &str| m.get(key).and_then(|v| v.as_str()).map(str::to_string);
                TeamMember {
                    role: text("role"),
                    agent: text("agent"),
                    pane: text("pane"),
                    goal: text("goal"),
                    doing: text("doing"),
                    task: text("task"),
                    worktree: text("worktree"),
                    branch: text("branch"),
                }
            })
            .collect()
    }
}

/// One session on the team. `role` is required; the rest are optional.
/// `pane` is a Herdr pane id (`w2:p3`) and `task` a task id in this run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TeamMember {
    pub role: Option<String>,
    pub agent: Option<String>,
    pub pane: Option<String>,
    pub goal: Option<String>,
    pub doing: Option<String>,
    pub task: Option<String>,
    pub worktree: Option<String>,
    pub branch: Option<String>,
}

/// A descriptive field read as text: `Some` only when it is a JSON string.
fn text_of(value: &Option<serde_json::Value>) -> Option<&str> {
    value.as_ref().and_then(serde_json::Value::as_str)
}

#[derive(Deserialize)]
pub struct Run {
    pub id: Option<String>,
    pub title: Option<String>,
    pub started_at: Option<String>,
    /// Where operator messages from the pane should be queued. This is a
    /// transport locator, not a second workflow engine.
    pub orchestrator: Option<Locator>,
    /// The literal Herdr name. Preserve explicit null so check can flag it.
    #[serde(default, deserialize_with = "present_json")]
    pub herdr_session: Option<serde_json::Value>,
    /// What the run is for, in one or two plain lines. Raw JSON so a wrong
    /// type is a finding; read it through [`Run::purpose_text`].
    #[serde(default)]
    pub purpose: Option<serde_json::Value>,
}

fn present_json<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(deserializer).map(Some)
}

impl Run {
    pub fn purpose_text(&self) -> Option<&str> {
        text_of(&self.purpose)
    }
}

#[derive(Deserialize)]
pub struct Project {
    pub id: Option<String>,
    pub title: Option<String>,
    /// Omit for a direct child of the run root.
    pub parent: Option<String>,
    pub owner: Option<String>,
    pub note: Option<String>,
    /// One plain sentence saying what this project or phase does.
    #[serde(default)]
    pub description: Option<serde_json::Value>,
}

impl Project {
    pub fn description_text(&self) -> Option<&str> {
        text_of(&self.description)
    }
}

#[derive(Deserialize)]
pub struct Task {
    pub id: Option<String>,
    pub title: Option<String>,
    pub kind: Option<String>,
    pub owner: Option<String>,
    /// v2 visual home. Dependencies may freely cross project boundaries;
    /// those edges remain graph edges rather than forcing duplicate homes.
    pub project: Option<String>,
    pub state: Option<String>,
    #[serde(default)]
    pub deps: Vec<String>,
    pub inputs: Option<Vec<String>>,
    pub unblock: Option<String>,
    pub note: Option<String>,
    /// Human-readable acceptance/gate criterion. It is displayed as
    /// context, never executed by dagr.
    pub criteria: Option<String>,
    pub policy: Option<Policy>,
    #[serde(default)]
    pub attempts: Vec<Attempt>,
    /// One plain sentence saying what this assignment does ("In plain words").
    #[serde(default)]
    pub description: Option<serde_json::Value>,
    /// What a finished task still needs, and the proof of what it has. Raw
    /// JSON so a wrong shape is a finding; read it through [`Task::delivery`].
    #[serde(default)]
    pub delivery: Option<serde_json::Value>,
    /// The open pull request the work is in: `#<digits>` or an `https://`
    /// URL. Raw JSON so a wrong type is a finding; read it through
    /// [`Task::pr_text`] and [`Task::pr_label`].
    #[serde(default)]
    pub pr: Option<serde_json::Value>,
}

/// `tasks[].delivery`: separate from `state`. Every part is optional.
#[derive(Default, Clone, Copy)]
pub struct Delivery<'a> {
    /// `approval`, `merge` or `install`.
    pub needs: Option<&'a str>,
    /// Proof that it reached main: a PR or a commit.
    pub merged: Option<&'a str>,
    /// Proof that it is installed: the version.
    pub installed: Option<&'a str>,
}

pub const DELIVERY_NEEDS: &[&str] = &["approval", "merge", "install"];

impl Task {
    /// A wrong type or a blank string reads as absent; `check` reports it.
    pub fn delivery(&self) -> Delivery<'_> {
        let field = |key: &str| {
            self.delivery
                .as_ref()
                .and_then(|d| d.get(key))
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
        };
        Delivery { needs: field("needs"), merged: field("merged"), installed: field("installed") }
    }

    /// Every task this one takes from: `deps`, then a gate's `inputs`.
    pub fn links(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for id in self.deps.iter().chain(self.inputs.iter().flatten()) {
            if !out.contains(&id.as_str()) {
                out.push(id);
            }
        }
        out
    }

    pub fn description_text(&self) -> Option<&str> {
        text_of(&self.description)
    }

    /// `pr` as written, without surrounding spaces. A wrong type or a blank
    /// string reads as absent; `check` reports it.
    pub fn pr_text(&self) -> Option<&str> {
        text_of(&self.pr).map(str::trim).filter(|s| !s.is_empty())
    }

    /// How a row or team line names the PR, always short: `#n` for `#n`
    /// and for an `https://` URL whose path has `/pull/<n>`, else
    /// [`PR_ELSEWHERE`]. The details give the full text.
    pub fn pr_label(&self) -> Option<String> {
        let text = self.pr_text()?;
        let number = pr_number(text.strip_prefix('#').unwrap_or("")).or_else(|| pull_number(text));
        Some(number.map_or_else(|| PR_ELSEWHERE.to_string(), |n| format!("#{n}")))
    }
}

/// The label of a PR that has no number dagr can read: the details have it.
pub const PR_ELSEWHERE: &str = "↗";

/// A PR number: digits, not all zeros.
fn pr_number(digits: &str) -> Option<&str> {
    let ok = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && digits.bytes().any(|b| b != b'0');
    ok.then_some(digits)
}

/// The `<n>` of an `https://` URL whose path has `/pull/<n>`, followed by
/// the end, `/`, `?` or `#`. Other schemes have no number.
fn pull_number(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("https://")?;
    rest.match_indices("/pull/").find_map(|(i, m)| {
        let after = &rest[i + m.len()..];
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        pr_number(&after[..end])
    })
}

/// A `pr` of the expected shape, spaces around it aside: `#<n>` (n > 0) or
/// an `https://` URL.
pub fn pr_shape_ok(text: &str) -> bool {
    let text = text.trim();
    let number = text.strip_prefix('#').and_then(pr_number).is_some();
    let url = text.strip_prefix("https://").is_some_and(|rest| !rest.is_empty() && !rest.contains(char::is_whitespace));
    number || url
}

#[derive(Deserialize)]
pub struct Policy {
    pub rounds_max: Option<u64>,
    pub gate_cmd: Option<Vec<String>>,
    #[serde(default)]
    pub futures: Vec<Future>,
}

#[derive(Deserialize)]
pub struct Future {
    pub on: Option<String>,
    pub streak: Option<u64>,
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    pub node: Option<FutureNode>,
    pub after: Option<String>,
    pub loop_back: Option<bool>,
    pub source: Option<String>,
}

#[derive(Deserialize)]
pub struct FutureNode {
    pub id: Option<String>,
    pub title: Option<String>,
    pub actor: Option<String>,
    pub model: Option<String>,
    pub attribution: Option<String>,
}

#[derive(Deserialize)]
pub struct Attempt {
    pub id: Option<String>,
    pub n: Option<u64>,
    pub cause: Option<Cause>,
    pub actor: Option<String>,
    pub model: Option<String>,
    pub locator: Option<Locator>,
    pub state: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub outcome: Option<Outcome>,
    pub progress: Option<Progress>,
    pub liveness: Option<Liveness>,
    pub chain_key: Option<String>,
    /// The assignment sent for this attempt, and what came back.
    #[serde(default)]
    pub assignment: Option<serde_json::Value>,
    #[serde(default)]
    pub receipts: Option<serde_json::Value>,
}

impl Attempt {
    /// `None` without an assignment. `Some(true)` once a receipt accepts
    /// exactly this one: its id, version, delivery and recipient session.
    pub fn accepted(&self) -> Option<bool> {
        let sent = self.assignment.as_ref()?.as_object()?;
        let session = sent.get("recipient").and_then(|r| r.get("session_id"));
        let receipts = self.receipts.as_ref().and_then(serde_json::Value::as_array);
        Some(receipts.into_iter().flatten().any(|r| {
            r.get("accepts").and_then(serde_json::Value::as_bool) == Some(true)
                && r.get("assignment_id") == sent.get("id")
                && r.get("version") == sent.get("version")
                && r.get("delivery_id") == sent.get("delivery_id")
                && r.get("recipient_session") == session
        }))
    }
}

#[derive(Deserialize)]
pub struct Cause {
    #[serde(rename = "type")]
    pub cause_type: Option<String>,
    pub by: Option<String>,
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    pub reason: Option<String>,
}

#[derive(Deserialize)]
pub struct Locator {
    pub pane: Option<String>,
    pub agent: Option<String>,
}

#[derive(Deserialize)]
pub struct Outcome {
    pub result: Option<String>,
    pub evidence: Option<String>,
    pub receipt: Option<String>,
    pub reason: Option<String>,
}

#[derive(Deserialize)]
pub struct Progress {
    pub done: Option<u64>,
    pub total: Option<u64>,
    pub note: Option<String>,
}

#[derive(Deserialize)]
pub struct Liveness {
    pub prompt_acknowledged: Option<bool>,
    pub last_output_at: Option<String>,
    pub queued_input: Option<u64>,
}

#[derive(Deserialize)]
pub struct Event {
    pub at: Option<String>,
    #[serde(rename = "type")]
    pub event_type: Option<String>,
    pub task: Option<String>,
    pub attempt: Option<String>,
    pub actor: Option<String>,
    pub verb: Option<String>,
    pub by: Option<String>,
    pub detail: Option<String>,
    /// Durable correlation back to the immutable operator message journal.
    pub message_id: Option<String>,
    #[serde(default)]
    pub source_messages: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptive_fields_read_as_text_and_tolerate_wrong_types() {
        let doc: Doc = serde_json::from_str(
            r#"{"run": {"id": "r", "purpose": "Ship the pane."},
                "projects": [{"id": "P", "description": 5}],
                "tasks": [{"id": "T", "description": "Write the parser."}],
                "team": [{"role": "Lead", "pane": "w2:p2", "goal": 3}, 7, {"role": "Writer"}]}"#,
        )
        .expect("wrong descriptive types still parse");
        assert_eq!(doc.run.as_ref().unwrap().purpose_text(), Some("Ship the pane."));
        assert_eq!(doc.projects[0].description_text(), None);
        assert_eq!(doc.tasks.as_ref().unwrap()[0].description_text(), Some("Write the parser."));
        let team = doc.team_members();
        assert_eq!(team.len(), 2, "the non-object slot is skipped");
        assert_eq!(team[0].role.as_deref(), Some("Lead"));
        assert_eq!(team[0].pane.as_deref(), Some("w2:p2"));
        assert_eq!(team[0].goal, None, "a non-string field reads as absent");
        assert_eq!(team[1].role.as_deref(), Some("Writer"));

        let shapeless: Doc = serde_json::from_str(r#"{"team": {}}"#).expect("a team object parses");
        assert!(shapeless.team_members().is_empty());
    }

    #[test]
    fn a_pr_reads_as_its_number_where_it_has_one() {
        let task = |pr: serde_json::Value| -> Task {
            serde_json::from_value(serde_json::json!({"id": "T", "pr": pr})).expect("any pr type parses")
        };
        // (pr, its text, its label)
        let url = "https://git.example.com/acme/demo/pull/42";
        let other = "https://git.example.com/acme/a-rather-long-repository-name/merge_requests/1234567";
        for (pr, text, label) in [
            ("#42", "#42", "#42"),
            (" #42 ", "#42", "#42"),
            (url, url, "#42"),
            ("https://git.example.com/acme/demo/pull/42/", "https://git.example.com/acme/demo/pull/42/", "#42"),
            ("https://git.example.com/acme/demo/pull/42/files", "https://git.example.com/acme/demo/pull/42/files", "#42"),
            ("https://git.example.com/acme/demo/pull/42#issuecomment-1", "https://git.example.com/acme/demo/pull/42#issuecomment-1", "#42"),
            ("https://git.example.com/acme/demo/pull/42?w=1", "https://git.example.com/acme/demo/pull/42?w=1", "#42"),
            // only an https:// URL has a number dagr reads
            ("http://git.example.com/acme/demo/pull/42", "http://git.example.com/acme/demo/pull/42", PR_ELSEWHERE),
            ("https://git.example.com/acme/demo/pull/42abc", "https://git.example.com/acme/demo/pull/42abc", PR_ELSEWHERE),
            ("https://git.example.com/acme/demo/pull/0", "https://git.example.com/acme/demo/pull/0", PR_ELSEWHERE),
            (other, other, PR_ELSEWHERE),
            ("#0", "#0", PR_ELSEWHERE),
            ("a draft with a long name", "a draft with a long name", PR_ELSEWHERE),
        ] {
            let t = task(serde_json::json!(pr));
            assert_eq!((t.pr_text(), t.pr_label().as_deref()), (Some(text), Some(label)), "{pr:?}");
        }
        for absent in [serde_json::json!("  "), serde_json::json!(42), serde_json::Value::Null] {
            let t = task(absent.clone());
            assert_eq!((t.pr_text(), t.pr_label()), (None, None), "{absent}");
        }
        for ok in ["#1", "#42", " #42 ", "https://git.example.com/acme/demo/pull/42", "https://example.com/x"] {
            assert!(pr_shape_ok(ok), "{ok}");
        }
        for odd in ["42", "#", "#0", "#00", "#4a", "PR 42", "http://example.com/pull/1", "https://", "https://a b"] {
            assert!(!pr_shape_ok(odd), "{odd}");
        }
    }
}
