//! Integration tests for `dagr check`, driven through the real binary
//! (CARGO_BIN_EXE_dagr) so they exercise the CLI contract — exit codes,
//! --json shape, finding codes — exactly as a producer's write→check→fix
//! loop sees them.

use std::process::Command;

fn run_check(doc: &str) -> (i32, Vec<(String, String)>) {
    let dir = std::env::temp_dir().join(format!(
        "dagr-test-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("run.json");
    std::fs::write(&path, doc).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_dagr"))
        .args(["check", path.to_str().unwrap(), "--json"])
        .output()
        .expect("dagr runs");
    let code = out.status.code().unwrap_or(-1);
    let findings: Vec<(String, String)> = serde_json::from_slice::<serde_json::Value>(&out.stdout)
        .ok()
        .and_then(|v| {
            v.as_array().map(|a| {
                a.iter()
                    .map(|f| {
                        (
                            f["level"].as_str().unwrap_or("").to_string(),
                            f["code"].as_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            })
        })
        .unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    (code, findings)
}

fn has(findings: &[(String, String)], code: &str) -> bool {
    findings.iter().any(|(_, c)| c == code)
}

#[test]
fn version_reports_the_current_contract_and_compatibility() {
    let out = Command::new(env!("CARGO_BIN_EXE_dagr"))
        .arg("--version")
        .output()
        .expect("dagr runs");
    assert!(out.status.success());
    let version = String::from_utf8_lossy(&out.stdout);
    assert!(version.contains("dagr 0.4.7 (contract v3; reads v1/v2)"), "{version}");
}

/// A minimal valid document: one done task, one verified attempt.
fn base() -> serde_json::Value {
    serde_json::json!({
        "dagr": 1,
        "run": {"id": "r1", "title": "t", "started_at": "2026-01-01T10:00:00Z"},
        "generated_at": "2026-01-01T11:00:00Z",
        "tasks": [{
            "id": "A", "title": "task a", "kind": "impl", "state": "done", "deps": [],
            "attempts": [{
                "id": "A·a1", "n": 1, "cause": {"type": "initial"},
                "actor": "dev", "state": "done",
                "started_at": "2026-01-01T10:05:00Z", "ended_at": "2026-01-01T10:30:00Z",
                "outcome": {"result": "done", "evidence": "verified", "receipt": "test ✓"}
            }]
        }],
        "events": []
    })
}

#[test]
fn clean_doc_exits_zero() {
    let (code, findings) = run_check(&base().to_string());
    assert_eq!(code, 0, "clean doc should exit 0, findings: {findings:?}");
    assert!(findings.is_empty(), "unexpected findings: {findings:?}");
}

#[test]
fn v2_projects_and_orchestrator_locator_are_clean() {
    let mut d = base();
    d["dagr"] = serde_json::json!(2);
    d["run"]["orchestrator"] = serde_json::json!({"pane": "wX:p1"});
    d["projects"] = serde_json::json!([
        {"id": "P", "title": "Product"},
        {"id": "A", "title": "Stream A", "parent": "P"}
    ]);
    d["tasks"][0]["project"] = serde_json::json!("A");
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 0, "v2 document should be clean: {findings:?}");
}

#[test]
fn project_hierarchy_and_task_homes_are_validated() {
    let mut d = base();
    d["dagr"] = serde_json::json!(2);
    d["projects"] = serde_json::json!([
        {"id": "A", "title": "A", "parent": "B"},
        {"id": "B", "title": "B", "parent": "A"}
    ]);
    d["tasks"][0]["project"] = serde_json::json!("MISSING");
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E106"), "project cycle: {findings:?}");
    assert!(has(&findings, "E107"), "unknown task home: {findings:?}");
}

#[test]
fn a_gate_cannot_claim_a_project_that_excludes_an_input() {
    let mut d = base();
    d["dagr"] = serde_json::json!(2);
    d["projects"] = serde_json::json!([
        {"id": "P", "title": "Parent"},
        {"id": "A", "title": "A", "parent": "P"},
        {"id": "B", "title": "B", "parent": "P"}
    ]);
    d["tasks"][0]["project"] = serde_json::json!("A");
    let gate = serde_json::json!({
        "id":"G", "title":"join", "kind":"gate", "project":"B",
        "state":"queued", "deps":["A"], "attempts":[]
    });
    d["tasks"].as_array_mut().unwrap().push(gate);
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E108"), "{findings:?}");
}

#[test]
fn empty_orchestrator_locator_is_e103() {
    let mut d = base();
    d["dagr"] = serde_json::json!(2);
    d["run"]["orchestrator"] = serde_json::json!({});
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E103"), "{findings:?}");
}

#[test]
fn not_json_is_e001() {
    let (code, findings) = run_check("{nope");
    assert_eq!(code, 1);
    assert!(has(&findings, "E001"), "{findings:?}");
}

#[test]
fn wrong_version_is_e100() {
    let mut d = base();
    d["dagr"] = serde_json::json!(99);
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 1);
    assert!(has(&findings, "E100"), "{findings:?}");
}

#[test]
fn duplicate_task_id_is_e110() {
    let mut d = base();
    let t = d["tasks"][0].clone();
    d["tasks"].as_array_mut().unwrap().push(t);
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 1);
    assert!(has(&findings, "E110"), "{findings:?}");
}

#[test]
fn terminal_active_and_blank_identities_are_rejected() {
    let mut d = base();
    d["tasks"][0]["id"] = serde_json::json!("  ");
    d["tasks"][0]["attempts"][0]["id"] = serde_json::json!("A\u{1b}");
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 1);
    assert!(has(&findings, "E111"), "blank task identity: {findings:?}");
    assert!(has(&findings, "E131"), "terminal-active attempt identity: {findings:?}");
}

#[test]
fn task_identity_cannot_alias_a_project_row_key() {
    let mut d = base();
    d["dagr"] = serde_json::json!(2);
    d["projects"] = serde_json::json!([{"id": "P", "title": "Project"}]);
    d["tasks"][0]["id"] = serde_json::json!("project:P");
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 1);
    assert!(has(&findings, "E113"), "{findings:?}");
}

#[test]
fn bad_task_state_is_e112() {
    let mut d = base();
    d["tasks"][0]["state"] = serde_json::json!("zombie");
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E112"), "{findings:?}");
}

#[test]
fn canceled_is_a_task_level_state_with_or_without_history() {
    let mut with_history = base();
    with_history["tasks"][0]["state"] = serde_json::json!("canceled");
    let (code, findings) = run_check(&with_history.to_string());
    assert_eq!(code, 0, "historical attempts remain valid: {findings:?}");
    assert!(findings.is_empty(), "{findings:?}");

    let mut before_start = with_history;
    before_start["tasks"][0]["attempts"] = serde_json::json!([]);
    let (code, findings) = run_check(&before_start.to_string());
    assert_eq!(code, 0, "cancel-before-start is valid: {findings:?}");
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn dangling_dep_is_e120() {
    let mut d = base();
    d["tasks"][0]["deps"] = serde_json::json!(["NOPE"]);
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E120"), "{findings:?}");
}

#[test]
fn dangling_gate_input_is_e121() {
    let mut d = base();
    d["tasks"][0]["kind"] = serde_json::json!("gate");
    d["tasks"][0]["inputs"] = serde_json::json!(["NOPE"]);
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E121"), "{findings:?}");
}

#[test]
fn duplicate_attempt_id_is_e130() {
    let mut d = base();
    let a = d["tasks"][0]["attempts"][0].clone();
    d["tasks"][0]["attempts"].as_array_mut().unwrap().push(a);
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E130"), "{findings:?}");
}

#[test]
fn bad_cause_type_is_e133() {
    let mut d = base();
    d["tasks"][0]["attempts"][0]["cause"] = serde_json::json!({"type": "vibes"});
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E133"), "{findings:?}");
}

#[test]
fn bad_evidence_tier_is_e142() {
    let mut d = base();
    d["tasks"][0]["attempts"][0]["outcome"]["evidence"] = serde_json::json!("trust-me");
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E142"), "{findings:?}");
}

#[test]
fn task_state_contradicting_attempts_is_e150() {
    let mut d = base();
    // task says done, its only attempt failed
    d["tasks"][0]["attempts"][0]["state"] = serde_json::json!("failed");
    d["tasks"][0]["attempts"][0]["outcome"] = serde_json::json!(
        {"result": "failed", "evidence": "verified", "reason": "boom"});
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E150"), "{findings:?}");
}

#[test]
fn bad_timestamp_is_e180() {
    let mut d = base();
    d["tasks"][0]["attempts"][0]["started_at"] = serde_json::json!("yesterday-ish");
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E180"), "{findings:?}");
}

#[test]
fn dependency_cycle_is_e122() {
    let mut d = base();
    d["tasks"][0]["deps"] = serde_json::json!(["B"]);
    let mut b = d["tasks"][0].clone();
    b["id"] = serde_json::json!("B");
    b["deps"] = serde_json::json!(["A"]);
    b["attempts"] = serde_json::json!([]);
    b["state"] = serde_json::json!("queued");
    d["tasks"].as_array_mut().unwrap().push(b);
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E122"), "{findings:?}");
}

#[test]
fn cycle_doc_still_renders_rows() {
    // the same cyclic doc must not produce an empty trace
    let mut d = base();
    d["tasks"][0]["deps"] = serde_json::json!(["B"]);
    let mut b = d["tasks"][0].clone();
    b["id"] = serde_json::json!("B");
    b["deps"] = serde_json::json!(["A"]);
    b["attempts"] = serde_json::json!([]);
    b["state"] = serde_json::json!("queued");
    d["tasks"].as_array_mut().unwrap().push(b);
    let (code, out) = run_snapshot(&d.to_string(), &[]);
    assert_eq!(code, 0);
    assert!(out.contains("task a"), "cyclic tasks must stay visible:\n{out}");
}

#[test]
fn mutual_cause_cycle_is_e135() {
    let mut d = base();
    d["tasks"][0]["state"] = serde_json::json!("working");
    d["tasks"][0]["attempts"] = serde_json::json!([
        {"id": "A·a1", "n": 1, "cause": {"type": "followup", "ref": "A·a2"},
         "actor": "dev", "state": "done",
         "started_at": "2026-01-01T10:05:00Z", "ended_at": "2026-01-01T10:06:00Z",
         "outcome": {"result": "done", "evidence": "verified"}},
        {"id": "A·a2", "n": 2, "cause": {"type": "followup", "ref": "A·a1"},
         "actor": "dev", "state": "working",
         "started_at": "2026-01-01T10:07:00Z"}
    ]);
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E135"), "{findings:?}");
}

#[test]
fn cause_from_the_future_is_e136() {
    let mut d = base();
    d["tasks"][0]["state"] = serde_json::json!("working");
    d["tasks"][0]["attempts"] = serde_json::json!([
        {"id": "A·a1", "n": 1, "cause": {"type": "followup", "ref": "A·a2"},
         "actor": "dev", "state": "done",
         "started_at": "2026-01-01T10:05:00Z", "ended_at": "2026-01-01T10:06:00Z",
         "outcome": {"result": "done", "evidence": "verified"}},
        {"id": "A·a2", "n": 2, "cause": {"type": "initial"},
         "actor": "dev", "state": "working",
         "started_at": "2026-01-01T10:30:00Z"}
    ]);
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E136"), "{findings:?}");
}

#[test]
fn after_outside_own_policy_is_e162() {
    let mut d = base();
    d["tasks"][0]["state"] = serde_json::json!("working");
    d["tasks"][0]["attempts"][0]["state"] = serde_json::json!("working");
    d["tasks"][0]["attempts"][0]["outcome"] = serde_json::Value::Null;
    d["tasks"][0]["attempts"][0]["ended_at"] = serde_json::Value::Null;
    d["tasks"][0]["policy"] = serde_json::json!({
        "futures": [{"on": "fail", "after": "GHOST",
                     "node": {"id": "F1", "title": "fix"}}]
    });
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E162"), "{findings:?}");
}

#[test]
fn duplicate_future_node_id_is_e164() {
    let mut d = base();
    d["tasks"][0]["state"] = serde_json::json!("working");
    d["tasks"][0]["attempts"][0]["state"] = serde_json::json!("working");
    d["tasks"][0]["attempts"][0]["outcome"] = serde_json::Value::Null;
    d["tasks"][0]["attempts"][0]["ended_at"] = serde_json::Value::Null;
    d["tasks"][0]["policy"] = serde_json::json!({
        "futures": [
            {"on": "fail", "node": {"id": "F1", "title": "fix"}},
            {"on": "fail", "node": {"id": "F1", "title": "fix again"}}
        ]
    });
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E164"), "{findings:?}");
}

#[test]
fn impossible_calendar_dates_are_e180() {
    for bad in [
        "2026-99-99T99:99:00Z",
        "2026-02-30T10:00:00Z",
        "2026-00-10T10:00:00Z",
        "2026-01-01T25:00:00Z",
        "2026-01-01T10:61:00Z",
    ] {
        let mut d = base();
        d["tasks"][0]["attempts"][0]["started_at"] = serde_json::json!(bad);
        let (_, findings) = run_check(&d.to_string());
        assert!(has(&findings, "E180"), "{bad} should be E180: {findings:?}");
    }
}

#[test]
fn offset_timestamps_are_valid_and_normalized() {
    let mut d = base();
    // 05:05-05:00 == 10:05Z: started_at before ended_at only if the
    // offset is actually applied
    d["tasks"][0]["attempts"][0]["started_at"] = serde_json::json!("2026-01-01T05:05:00-05:00");
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 0, "offset timestamp should be valid: {findings:?}");
}

#[test]
fn attempt_id_colliding_with_task_id_is_e113() {
    let mut d = base();
    d["tasks"][0]["attempts"][0]["id"] = serde_json::json!("A");
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E113"), "{findings:?}");
}

#[test]
fn ended_before_started_is_e181() {
    let mut d = base();
    d["tasks"][0]["attempts"][0]["ended_at"] = serde_json::json!("2026-01-01T09:00:00Z");
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E181"), "{findings:?}");
}

#[test]
fn queued_task_with_working_attempt_is_e150() {
    let mut d = base();
    d["tasks"][0]["state"] = serde_json::json!("queued");
    d["tasks"][0]["attempts"][0]["state"] = serde_json::json!("working");
    d["tasks"][0]["attempts"][0]["outcome"] = serde_json::Value::Null;
    d["tasks"][0]["attempts"][0]["ended_at"] = serde_json::Value::Null;
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E150"), "{findings:?}");
}

#[test]
fn queued_task_with_settled_latest_is_e150() {
    let mut d = base();
    d["tasks"][0]["state"] = serde_json::json!("queued");
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E150"), "backward move: {findings:?}");
}

#[test]
fn failed_task_with_lost_latest_attempt_is_legal() {
    let mut d = base();
    d["tasks"][0]["state"] = serde_json::json!("failed");
    d["tasks"][0]["attempts"][0]["state"] = serde_json::json!("lost");
    d["tasks"][0]["attempts"][0]["outcome"] = serde_json::Value::Null;
    let (_, findings) = run_check(&d.to_string());
    assert!(
        !findings.iter().any(|(_, c)| c == "E150"),
        "lost latest attempt fails the task legally: {findings:?}"
    );
}

#[test]
fn gate_with_explicit_empty_inputs_warns_w202() {
    let mut d = base();
    d["tasks"][0]["kind"] = serde_json::json!("gate");
    d["tasks"][0]["inputs"] = serde_json::json!([]);
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "W202"), "{findings:?}");
}

#[test]
fn empty_liveness_object_still_warns_w208() {
    let mut d = base();
    d["tasks"][0]["state"] = serde_json::json!("working");
    d["tasks"][0]["attempts"][0]["state"] = serde_json::json!("working");
    d["tasks"][0]["attempts"][0]["outcome"] = serde_json::Value::Null;
    d["tasks"][0]["attempts"][0]["ended_at"] = serde_json::Value::Null;
    d["tasks"][0]["attempts"][0]["locator"] = serde_json::json!({"pane": "x:1"});
    d["tasks"][0]["attempts"][0]["liveness"] = serde_json::json!({});
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "W208"), "{findings:?}");
}

#[test]
fn underspecified_events_are_e172() {
    let mut d = base();
    d["events"] = serde_json::json!([
        {"at": "2026-01-01T10:31:00Z", "type": "attempt_settled"},
        {"at": "2026-01-01T10:32:00Z", "type": "promoted"},
        {"at": "2026-01-01T10:33:00Z", "type": "directive", "verb": "bogus"}
    ]);
    let (_, findings) = run_check(&d.to_string());
    let e172 = findings.iter().filter(|(_, c)| c == "E172").count();
    assert!(e172 >= 4, "settled/promoted subjects, bad verb, missing by: {findings:?}");
}

#[test]
fn completion_without_evidence_warns_w201() {
    let mut d = base();
    d["tasks"][0]["attempts"][0]["outcome"] = serde_json::json!({"result": "done"});
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 0, "warnings alone keep exit 0");
    assert!(has(&findings, "W201"), "{findings:?}");
}

#[test]
fn strict_turns_warnings_into_failure() {
    let mut d = base();
    d["tasks"][0]["attempts"][0]["outcome"] = serde_json::json!({"result": "done"});
    let dir = std::env::temp_dir().join(format!("dagr-strict-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("run.json");
    std::fs::write(&path, d.to_string()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_dagr"))
        .args(["check", path.to_str().unwrap(), "--strict"])
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn legacy_action_data_is_readable_but_inert_in_v1_v2_and_v3() {
    for version in [1, 2, 3] {
        let mut d = base();
        d["dagr"] = serde_json::json!(version);
        d["actions"] = serde_json::json!({
            "unblock": {"argv": ["/tmp/must-not-run", "{task}"]},
            "arbitrary-old-shape": [false, 42, {"shell": "touch sentinel"}]
        });
        let (code, findings) = run_check(&d.to_string());
        assert_eq!(code, 0, "v{version} legacy data must remain readable: {findings:?}");
        assert!(findings.is_empty(), "v{version}: {findings:?}");
    }

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(!root.join("src/action.rs").exists(), "the producer executor must not ship");
    let view = std::fs::read_to_string(root.join("src/view.rs")).unwrap();
    assert!(!view.contains("start_action"), "legacy argv must have no interaction binding");
    assert!(!view.contains("std::process::Command"), "the viewer must not spawn arbitrary commands");
}

#[test]
fn a_cycle_through_gate_inputs_is_e122() {
    // L1 waits on G1; G1 fans in L1 via inputs only. Without inputs in
    // the E122 edge set this deadlock is validator-clean.
    let d = serde_json::json!({
        "dagr": 1, "generated_at": "2026-01-01T10:00:00Z",
        "tasks": [
            {"id": "L1", "title": "lane", "kind": "impl", "state": "queued", "deps": ["G1"], "attempts": []},
            {"id": "G1", "title": "gate", "kind": "gate", "state": "queued", "deps": [], "inputs": ["L1"], "attempts": []}
        ]
    });
    let (_, findings) = run_check(&d.to_string());
    assert!(has(&findings, "E122"), "{findings:?}");
}

// ── dagr stats ─────────────────────────────────────────────────────────

#[test]
fn stats_reports_flow_over_the_state_matrix() {
    let dir = std::env::temp_dir().join(format!("dagr-stats-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("run.json");
    std::fs::write(&path, STATES).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_dagr"))
        .args(["stats", path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["wip"], 2, "T2 and T10 are the working tasks: {v}");
    assert!(v["critical_path"].as_array().is_some_and(|p| !p.is_empty()));
    assert_eq!(v["settled"], 6, "canceled is terminal for flow stats: {v}");
    assert!(v["tasks"].as_array().is_some_and(|t| t.len() == 13));
}

fn run_stats(doc: &serde_json::Value) -> serde_json::Value {
    let dir = std::env::temp_dir().join(format!(
        "dagr-stats-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("run.json");
    std::fs::write(&path, doc.to_string()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_dagr"))
        .args(["stats", path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn critical_path_stops_at_settled_dependencies() {
    // L1 → R1(done) → B1: R1 is settled, so L1 and B1 are separate
    // 1-chains — the path must NOT thread through R1. The real longest
    // chain is C2 → C1, both unfinished with a genuine deps edge.
    let doc = serde_json::json!({
        "dagr": 1, "generated_at": "2026-01-01T12:00:00Z",
        "tasks": [
            {"id": "B1", "state": "working", "deps": [], "attempts": []},
            {"id": "R1", "state": "done", "deps": ["B1"], "attempts": []},
            {"id": "L1", "state": "queued", "deps": ["R1"], "attempts": []},
            {"id": "C1", "state": "working", "deps": [], "attempts": []},
            {"id": "C2", "state": "queued", "deps": ["C1"], "attempts": []}
        ]
    });
    let v = run_stats(&doc);
    assert_eq!(
        v["critical_path"],
        serde_json::json!(["C1", "C2"]),
        "settled R1 must break the L1→R1→B1 chain: {v}"
    );
}

#[test]
fn critical_path_follows_gate_inputs_edges() {
    // the same gate, declared the skill's way: fan-in in `inputs`, empty
    // `deps`. The path must NOT truncate at the gate — the deps-only
    // blind spot E122 had, in a different consumer.
    let doc = serde_json::json!({
        "dagr": 1, "generated_at": "2026-01-01T12:00:00Z",
        "tasks": [
            {"id": "L1", "state": "working", "deps": [], "attempts": []},
            {"id": "L2", "state": "queued", "deps": ["L1"], "attempts": []},
            {"id": "G1", "kind": "gate", "state": "queued", "deps": [], "inputs": ["L1", "L2"], "attempts": []},
            {"id": "S1", "state": "queued", "deps": ["G1"], "attempts": []}
        ]
    });
    let v = run_stats(&doc);
    assert_eq!(
        v["critical_path"],
        serde_json::json!(["L1", "L2", "G1", "S1"]),
        "an inputs-declared gate must not halve the path: {v}"
    );
}

#[test]
fn lost_attempts_contribute_no_duration() {
    // `lost` is not a settlement (CONTRACT: the runtime vanished); a
    // 90-minute lost span must not inflate the mean or the ETA built on
    // it.
    let doc = serde_json::json!({
        "dagr": 1, "generated_at": "2026-01-01T12:00:00Z",
        "tasks": [{
            "id": "A", "state": "working", "deps": [],
            "attempts": [
                {"id": "A·a1", "n": 1, "state": "lost",
                 "started_at": "2026-01-01T09:00:00Z", "ended_at": "2026-01-01T10:30:00Z"},
                {"id": "A·a2", "n": 2, "state": "done",
                 "started_at": "2026-01-01T10:30:00Z", "ended_at": "2026-01-01T10:50:00Z",
                 "outcome": {"result": "done", "evidence": "reported"}},
                {"id": "A·a3", "n": 3, "state": "working",
                 "started_at": "2026-01-01T11:00:00Z"}
            ]
        }]
    });
    let v = run_stats(&doc);
    assert_eq!(v["avg_attempt_min"], 20, "only the settled 20m attempt counts: {v}");
    assert_eq!(v["tasks"][0]["worked_min"], 20, "{v}");
}

#[test]
fn clock_falls_back_to_latest_timestamp_and_says_so() {
    // no generated_at; the latest timestamp anywhere is an event's `at`
    let doc = serde_json::json!({
        "dagr": 1,
        "run": {"id": "r", "started_at": "2026-01-01T10:00:00Z"},
        "tasks": [{
            "id": "A", "state": "working", "deps": [],
            "attempts": [{
                "id": "A·a1", "n": 1, "state": "working",
                "started_at": "2026-01-01T10:10:00Z",
                "liveness": {"last_output_at": "2026-01-01T11:30:00Z"}
            }]
        }],
        "events": [{"at": "2026-01-01T11:45:00Z", "type": "note", "task": "A"}]
    });
    let v = run_stats(&doc);
    assert_eq!(v["clock"], "latest_timestamp", "{v}");
    // 11:45 is the doc's clock → A's latest start was 95 minutes ago
    let task = &v["tasks"][0];
    assert_eq!(task["since_latest_start_min"], 95, "{v}");

    let with_clock = run_stats(&serde_json::json!({
        "dagr": 1, "generated_at": "2026-01-01T12:00:00Z",
        "tasks": [{"id": "A", "state": "working", "deps": [], "attempts": []}]
    }));
    assert_eq!(with_clock["clock"], "generated_at", "{with_clock}");
}

#[test]
fn durations_are_terminal_only_and_rework_is_cause_based() {
    let doc = serde_json::json!({
        "dagr": 1, "generated_at": "2026-01-01T12:00:00Z",
        "tasks": [
            // live attempt: its started→ended-less span must not count
            {"id": "A", "state": "working", "deps": [], "attempts": [
                {"id": "A·a1", "n": 1, "state": "done",
                 "started_at": "2026-01-01T10:00:00Z", "ended_at": "2026-01-01T10:20:00Z"},
                {"id": "A·a2", "n": 2, "state": "working",
                 "cause": {"type": "sent_back", "ref": "R"},
                 "started_at": "2026-01-01T11:00:00Z", "ended_at": "2026-01-01T11:59:00Z"}
            ]},
            // second attempt by deliberate iteration: NOT rework
            {"id": "B", "state": "done", "deps": [], "attempts": [
                {"id": "B·a1", "n": 1, "state": "done",
                 "started_at": "2026-01-01T10:00:00Z", "ended_at": "2026-01-01T10:20:00Z"},
                {"id": "B·a2", "n": 2, "state": "done", "cause": {"type": "followup"},
                 "started_at": "2026-01-01T10:30:00Z", "ended_at": "2026-01-01T10:50:00Z"}
            ]}
        ]
    });
    let v = run_stats(&doc);
    // three terminal attempts of 20m each; A·a2 (live, 59m) excluded
    assert_eq!(v["avg_attempt_min"], 20, "{v}");
    // A bounced (sent_back); B iterated (followup) — 1 of 2
    assert_eq!(v["rework"]["reworked"], 1, "{v}");
    assert_eq!(v["rework"]["attempted"], 2, "{v}");
    // settled B reports no since_latest_start; live A does
    assert_eq!(v["tasks"][1]["since_latest_start_min"], serde_json::Value::Null, "{v}");
    assert_eq!(v["tasks"][0]["since_latest_start_min"], 60, "{v}");
}

// ── view --snapshot robustness: hostile-but-parsing inputs must not panic ──

#[test]
fn snapshot_never_sends_alerts_and_is_unchanged_by_the_flag() {
    let dir = std::env::temp_dir().join(format!(
        "dagr-alert-snap-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("run.json");
    let doc = serde_json::json!({
        "dagr": 3, "generated_at": "2026-12-05T22:00:00Z",
        "run": {"id": "r", "title": "alerts", "orchestrator": {"pane": "w1:p1"}},
        "tasks": [{"id": "BUILD", "title": "build", "state": "working", "deps": [],
                   "attempts": [{"id": "b1", "n": 1, "actor": "Writer", "state": "working",
                                 "locator": {"pane": "w1:p2"}, "started_at": "2026-12-05T20:00:00Z"}]}],
        "team": [{"role": "Lead", "pane": "w1:p1"}, {"role": "Writer", "pane": "w1:p2"}]
    });
    let raw = serde_json::to_vec_pretty(&doc).unwrap();
    std::fs::write(&path, &raw).unwrap();
    let snap = |extra: &[&str], env: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dagr"));
        command.args(["view", path.to_str().unwrap(), "--snapshot", "--width", "100"]).args(extra);
        command.env_remove("DAGR_ALERT_LEAD").env_remove("DAGR_WORKING_GLYPH");
        if let Some(v) = env {
            command.env("DAGR_ALERT_LEAD", v);
        }
        let out = command.output().unwrap();
        (out.status.code().unwrap_or(-1), out.stdout)
    };
    let (code, plain) = snap(&[], None);
    assert_eq!(code, 0);
    assert!(!plain.is_empty());
    assert_eq!(snap(&["--alert-lead"], None), (0, plain.clone()));
    assert_eq!(snap(&["--alert-lead", "--alert-grace", "1", "--alert-silent", "1"], None), (0, plain.clone()));
    assert_eq!(snap(&[], Some("1")), (0, plain.clone()));
    assert!(!dir.join("messages.jsonl").exists(), "--snapshot never sends");
    assert_eq!(std::fs::read(&path).unwrap(), raw, "the run file is untouched");
    // Thresholds alone, or without a number, are usage errors.
    assert_eq!(snap(&["--alert-grace", "5"], None).0, 2);
    assert_eq!(snap(&["--alert-lead", "--alert-silent", "soon"], None).0, 2);
    assert_eq!(snap(&["--alert-lead", "--alert-grace", "0"], None).0, 2);
    let _ = std::fs::remove_dir_all(&dir);
}

fn run_snapshot(doc: &str, extra: &[&str]) -> (i32, String) {
    run_snapshot_with_working_glyph(doc, extra, None)
}

fn run_snapshot_with_working_glyph(
    doc: &str,
    extra: &[&str],
    working_glyph: Option<&str>,
) -> (i32, String) {
    let dir = std::env::temp_dir().join(format!(
        "dagr-snap-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("run.json");
    std::fs::write(&path, doc).unwrap();
    let mut args = vec!["view", path.to_str().unwrap(), "--snapshot"];
    args.extend_from_slice(extra);
    let mut command = Command::new(env!("CARGO_BIN_EXE_dagr"));
    command.args(&args).env_remove("DAGR_WORKING_GLYPH");
    if let Some(glyph) = working_glyph {
        command.env("DAGR_WORKING_GLYPH", glyph);
    }
    let out = command.output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn snapshot_renders_empty_doc() {
    let (code, out) = run_snapshot("{}", &[]);
    assert_eq!(code, 0);
    assert!(!out.is_empty());
}

#[test]
fn snapshot_draws_the_purpose_and_one_section_per_phase() {
    let doc = include_str!("../skills/dagr-producer/examples/09-purpose-phases-and-team.json");
    let (code, out) = run_snapshot(doc, &["--width", "72"]);
    assert_eq!(code, 0);
    let lines: Vec<String> = strip_ansi(&out).lines().map(|l| l.trim_end().to_string()).collect();
    assert!(lines[0].contains("example: purpose, phase sentences and team"), "{out}");
    assert_eq!(lines[1], " started 09:00 · running 20m", "{out}");
    let end = lines.iter().position(|l| l.is_empty()).expect("blank after the purpose");
    assert_eq!(
        lines[2..end].iter().map(|l| l.trim()).collect::<Vec<_>>().join(" "),
        "We add saved searches to the app so people find their reports again in one click. \
         The API lands first, then the UI, then one gate ships both.",
        "{out}"
    );
    assert!(lines[end + 1].starts_with(" ▾▾ open all  ▸▸ close all ") && lines[end + 1].ends_with("detail normal [−] [+]"), "{out}");
    assert!(lines[end + 2].starts_with(" ▾ Phase 1: API ") && lines[end + 2].ends_with("1 waiting · 1 unclaimed"), "{out}");
    assert_eq!(lines[end + 3], " │   We store saved searches and serve them to the app.", "{out}");
    let phase2 = lines.iter().position(|l| l.starts_with(" ▸ Phase 2: UI ")).expect("phase 2 starts folded");
    assert!(lines[phase2].ends_with("not started · 1 waiting"), "{out}");
    assert!(lines[phase2 + 1].starts_with("     We show saved searches"), "{out}");
    let spacer = phase2 + lines[phase2..].iter().position(|l| l.is_empty()).expect("spacer");
    for line in &lines[..spacer] {
        assert!(line.chars().count() <= 71, "line overruns 72 columns: {line:?}");
        assert!(!line.contains('…'), "nothing is cut at 72 columns: {line:?}");
    }
}

#[test]
fn snapshot_draws_the_team_from_the_record() {
    let doc = include_str!("../skills/dagr-producer/examples/09-purpose-phases-and-team.json");
    let team = " team  idle: Lead, Writer, Reviewer";
    // cockpit: a section under the trace
    let (code, out) = run_snapshot(doc, &["--width", "72"]);
    assert_eq!(code, 0);
    let lines: Vec<String> = strip_ansi(&out).lines().map(|l| l.trim_end().to_string()).collect();
    let at = lines.iter().position(|l| l == team).unwrap_or_else(|| panic!("no team:\n{out}"));
    assert!(lines[..at].iter().any(|l| l.contains("SHIP")), "the team follows the trace");
    // sidecar: a panel under the attention queue
    let (code, out) = run_snapshot(doc, &["--width", "160"]);
    assert_eq!(code, 0);
    let lines: Vec<String> = strip_ansi(&out).lines().map(|l| l.trim_end().to_string()).collect();
    let line = lines.iter().find(|l| l.ends_with(team)).unwrap_or_else(|| panic!("no team:\n{out}"));
    assert!(line.chars().count() <= 159, "line overruns 160 columns: {line:?}");
}

#[test]
fn snapshot_survives_tiny_and_huge_widths() {
    let doc = base().to_string();
    for w in ["1", "20", "40", "300"] {
        let (code, _) = run_snapshot(&doc, &["--width", w]);
        assert_eq!(code, 0, "width {w} must not crash");
    }
}

#[test]
fn compact_snapshot_matches_the_interactive_browse_inspector() {
    let (full_code, full) = run_snapshot(STATES, &["--width", "72", "--select", "G1"]);
    let (compact_code, compact) =
        run_snapshot(STATES, &["--compact", "--width", "72", "--select", "G1"]);
    assert_eq!(full_code, 0);
    assert_eq!(compact_code, 0);

    let full = strip_ansi(&full);
    let compact = strip_ansi(&compact);
    assert!(
        full.contains("┌─ G1 · waiting"),
        "legacy full snapshot changed:\n{full}"
    );
    assert!(
        compact.lines().any(|line| line.starts_with("── G1")),
        "compact snapshot did not use the browse dock:\n{compact}"
    );
    assert!(
        !compact.contains("┌─ G1 · WAITING"),
        "compact capture must not fall back to the full detail card:\n{compact}"
    );
}

// ── the state-matrix fixture: the whole state machine as data ──────────
// samples/states.json carries every task state, every attempt state, and
// every evidence tier; these tests hold the renderer to it.

const STATES: &str = include_str!("../samples/states.json");

fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for d in chars.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[test]
fn state_matrix_fixture_is_clean() {
    let (code, findings) = run_check(STATES);
    assert_eq!(code, 0, "states.json must stay warning-free: {findings:?}");
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn state_matrix_renders_inside_every_width() {
    for w in [40usize, 70, 100, 120, 150, 200] {
        let (code, out) = run_snapshot(STATES, &["--width", &w.to_string()]);
        assert_eq!(code, 0, "width {w}");
        for line in strip_ansi(&out).lines() {
            // every glyph in the grammar is single-column, so chars ≈ columns
            assert!(
                line.chars().count() <= w,
                "width {w} overflowed: {:?} ({} cols)",
                line,
                line.chars().count()
            );
        }
    }
}

#[test]
fn working_glyph_is_the_star_with_an_explicit_ascii_fallback() {
    let (_, normal) = run_snapshot(STATES, &["--width", "200"]);
    let (_, ascii) =
        run_snapshot_with_working_glyph(STATES, &["--width", "200"], Some("*"));
    assert!(strip_ansi(&normal).contains("✻ T2"), "default working glyph is ✻");
    assert!(strip_ansi(&ascii).contains("* T2"), "explicit fallback is ASCII *");
}

#[test]
fn blocked_and_review_outrank_working_attempts() {
    let (_, out) = run_snapshot(STATES, &["--width", "200"]);
    let plain = strip_ansi(&out);
    let row = |mark: &str| plain.lines().find(|l| l.trim_start_matches(['▍', ' ']).starts_with(mark));
    let t4 = row("■ T4 ").expect("T4 row");
    assert!(t4.contains('■') && t4.contains("blocked"), "task blocked must outrank attempt working: {t4:?}");
    let t3 = row("○ T3 ").expect("T3 row");
    assert!(t3.contains("waits review"), "task review must outrank attempt working: {t3:?}");

    let (_, selected) = run_snapshot(STATES, &["--width", "150", "--select", "T4"]);
    assert!(
        strip_ansi(&selected).contains("T4·a1 · attempt 1 · blocked"),
        "focus card must use the same effective state as the row:\n{selected}"
    );
}

#[test]
fn canceled_renders_as_terminal_task_truth() {
    let (_, out) = run_snapshot(STATES, &["--width", "200", "--select", "T11"]);
    let plain = strip_ansi(&out);
    let row = plain.lines().find(|l| l.contains("× T11")).expect("canceled row");
    assert!(row.contains("canceled"), "{row:?}");
    assert!(plain.contains("T11 · canceled"), "focus card agrees with row:\n{plain}");
}

#[test]
fn stubs_are_earned_not_ambient() {
    let (_, out) = run_snapshot(STATES, &["--width", "200"]);
    let plain = strip_ansi(&out);
    assert!(plain.contains("rescope after block"), "blocked task with working attempt earns its future");
    assert!(!plain.contains("» T5"), "a link to another task is not a row under this one");
    assert!(!plain.contains("phantom future"), "queued task must not speculate");
}

#[test]
fn gates_show_their_own_state_like_any_task() {
    let (_, out) = run_snapshot(STATES, &["--width", "200"]);
    let plain = strip_ansi(&out);
    for gate in ["G1", "G2"] {
        let row = plain.lines().find(|l| l.contains(&format!(" {gate} "))).expect("gate row");
        assert!(!row.contains('◎') && !row.contains("●→"), "no join strip:\n{row}");
    }
    assert!(plain.contains("waits T2"), "unmet gate names its blocker");
}

fn seven_lane_join_doc_at_depth(root_depth: usize, gate_id: &str) -> String {
    let mut tasks = Vec::new();
    for depth in 0..root_depth {
        let id = format!("R{depth}");
        let deps = if depth == 0 { vec![] } else { vec![format!("R{}", depth - 1)] };
        tasks.push(serde_json::json!({
            "id": id,
            "title": "root",
            "kind": "impl",
            "state": "queued",
            "deps": deps,
            "attempts": []
        }));
    }
    let lane_parent = format!("R{}", root_depth - 1);
    for lane in 1..=7 {
        let id = format!("STREAM{lane}");
        tasks.push(serde_json::json!({
            "id": id,
            "title": "lane",
            "kind": "impl",
            "state": "queued",
            "deps": [lane_parent],
            "attempts": []
        }));
    }
    tasks.push(serde_json::json!({
        "id": gate_id,
        "title": "join seven lanes",
        "kind": "gate",
        "state": "queued",
        "deps": ["STREAM1", "STREAM2", "STREAM3", "STREAM4", "STREAM5", "STREAM6", "STREAM7"],
        "attempts": []
    }));
    serde_json::json!({
        "dagr": 1,
        "run": {"id": "join", "title": "join"},
        "generated_at": "2026-08-17T12:00:00Z",
        "tasks": tasks,
        "events": []
    })
    .to_string()
}

fn in_nested_project(doc: &str, depth: usize) -> String {
    let mut value: serde_json::Value = serde_json::from_str(doc).unwrap();
    value["dagr"] = serde_json::json!(2);
    value["projects"] = serde_json::Value::Array(
        (0..depth)
            .map(|i| {
                let mut project = serde_json::json!({"id": format!("P{i}"), "title": format!("Level {i}")});
                if i > 0 {
                    project["parent"] = serde_json::json!(format!("P{}", i - 1));
                }
                project
            })
            .collect(),
    );
    let home = format!("P{}", depth - 1);
    for task in value["tasks"].as_array_mut().unwrap() {
        task["project"] = serde_json::json!(home);
    }
    value.to_string()
}

#[test]
fn a_wide_fan_in_names_every_input_it_waits_for_at_any_width_and_depth() {
    for (depth, widths) in [(4, [20usize, 68, 96]), (12, [20, 96, 200])] {
        let doc = in_nested_project(&seven_lane_join_doc_at_depth(1, "GATE-LONG"), depth);
        for width in widths {
            let (code, output) = run_snapshot(&doc, &["--width", &width.to_string()]);
            assert_eq!(code, 0, "width={width}");
            let plain = strip_ansi(&output);
            assert!(plain.contains("○ GATE"), "width={width}:\n{plain}");
            let flowing: String = plain.chars().filter(|c| !" \n│├╰▍".contains(*c)).collect();
            for lane in 1..=7 {
                assert!(flowing.contains(&format!("STREAM{lane}")), "width={width}:\n{plain}");
            }
            assert!(
                flowing.contains(&format!("Level{}", depth - 1)),
                "deep project identity missing at width={width}:\n{plain}"
            );
        }
    }
}

#[test]
fn snapshot_escapes_terminal_controls_and_rejects_oversized_geometry() {
    let hostile = serde_json::json!({
        "dagr": 2,
        "run": {"id": "escape", "title": "head\n\u{1b}[31mPWN\u{202e}"},
        "tasks": [{
            "id": "T", "title": "body\t\u{1b}]8;;bad\u{7}link\u{202e}",
            "kind": "impl", "state": "queued", "deps": [], "attempts": []
        }]
    })
    .to_string();
    let (code, output) = run_snapshot(&hostile, &["--width", "96"]);
    assert_eq!(code, 0);
    let plain = strip_ansi(&output);
    assert!(plain.contains("head\\n\\x1b[31mPWN\\u{202e}"), "{plain}");
    assert!(plain.contains("body\\t\\x1b]8;;bad\\x07link\\u{202e}"), "{plain}");

    let (code, _) = run_snapshot(&base().to_string(), &["--width", "4097"]);
    assert_eq!(code, 2, "absurd frame widths fail closed before allocation");

    let tasks: Vec<_> = (0..=4096)
        .map(|i| serde_json::json!({"id": format!("T{i}"), "attempts": []}))
        .collect();
    let too_many = serde_json::json!({"dagr": 2, "run": {"id": "many"}, "tasks": tasks});
    let (code, _) = run_snapshot(&too_many.to_string(), &["--width", "80"]);
    assert_eq!(code, 1, "oversized documents fail before graph traversal");
}

#[test]
fn links_are_a_status_not_a_place_in_the_tree() {
    let (_, out) = run_snapshot(STATES, &["--width", "200"]);
    let plain = strip_ansi(&out);
    assert!(!plain.contains("⇠ T3") && !plain.contains("⇠ T7"), "no extra-dep chips:\n{plain}");
    assert!(!plain.contains("resync@G1"), "a note is not a row:\n{plain}");
    let (_, out) = run_snapshot(STATES, &["--width", "200", "--select", "T10"]);
    assert!(strip_ansi(&out).contains("note resync@G1"), "the note is in the details");
}

#[test]
fn a_selected_gate_adds_no_rows() {
    let (_, out) = run_snapshot(STATES, &["--width", "200", "--select", "G1"]);
    let plain = strip_ansi(&out);
    assert!(!plain.contains("holds"), "inputs are lit and listed, not unrolled:\n{plain}");
}

#[test]
fn snapshot_survives_absurd_streak() {
    let mut d = base();
    d["tasks"][0]["state"] = serde_json::json!("working");
    d["tasks"][0]["attempts"][0]["state"] = serde_json::json!("working");
    d["tasks"][0]["attempts"][0]["outcome"] = serde_json::Value::Null;
    d["tasks"][0]["attempts"][0]["ended_at"] = serde_json::Value::Null;
    d["tasks"][0]["policy"] = serde_json::json!({
        "futures": [{"on": "fail", "streak": 18446744073709551615u64,
                     "node": {"id": "X", "title": "x"}}]
    });
    let (code, _) = run_snapshot(&d.to_string(), &["--select", "A·a1"]);
    assert_eq!(code, 0, "huge streak must not panic");
}

// ── run purpose, phase and task descriptions, team ──────────────────

/// `base()` plus every descriptive field, used correctly.
fn described() -> serde_json::Value {
    let mut d = base();
    d["dagr"] = serde_json::json!(3);
    d["run"]["purpose"] = serde_json::json!("We ship task A so the owner can try it.\nThen we stop.");
    d["projects"] = serde_json::json!([
        {"id": "P1", "title": "Phase 1", "description": "We build and verify task A."}
    ]);
    d["tasks"][0]["project"] = serde_json::json!("P1");
    d["tasks"][0]["description"] = serde_json::json!("We write task A and prove it with a test.");
    d["team"] = serde_json::json!([
        {"role": "Lead", "agent": "lead-1", "pane": "w2:p1",
         "goal": "Coordinate the run.", "doing": "Reading reports",
         "worktree": "/work/app", "branch": "main"},
        {"role": "Writer", "agent": "dev", "pane": "w2:p2", "task": "A",
         "goal": "Build task A.", "doing": "Done, waiting for review",
         "worktree": "/work/app-a", "branch": "feat/a"},
        {"role": "Reviewer", "agent": "rev"}
    ]);
    d
}

fn codes(findings: &[(String, String)]) -> Vec<&str> {
    findings.iter().map(|(_, c)| c.as_str()).collect()
}

#[test]
fn purpose_descriptions_and_team_are_clean_when_used_correctly() {
    let (code, findings) = run_check(&described().to_string());
    assert_eq!(code, 0, "findings: {findings:?}");
    assert!(findings.is_empty(), "a correct doc has no findings, not even warnings: {findings:?}");
}

#[test]
fn a_team_that_is_not_an_array_is_e190_not_e001() {
    let mut d = described();
    d["team"] = serde_json::json!({});
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 1);
    assert_eq!(codes(&findings), ["E190"], "only the team shape is wrong: {findings:?}");
}

#[test]
fn a_team_member_that_is_not_an_object_is_e191() {
    let mut d = described();
    d["team"][1] = serde_json::json!(5);
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 1);
    assert_eq!(codes(&findings), ["E191"], "{findings:?}");
}

#[test]
fn a_team_member_without_a_role_is_e192() {
    for role in [serde_json::Value::Null, serde_json::json!(""), serde_json::json!("   ")] {
        let mut d = described();
        d["team"][2]["role"] = role.clone();
        let (code, findings) = run_check(&d.to_string());
        assert_eq!(code, 1, "role {role}: {findings:?}");
        assert_eq!(codes(&findings), ["E192"], "role {role}: {findings:?}");
    }
    let mut d = described();
    d["team"][2].as_object_mut().unwrap().remove("role");
    let (_, findings) = run_check(&d.to_string());
    assert_eq!(codes(&findings), ["E192"], "missing role: {findings:?}");
}

#[test]
fn a_team_task_must_name_a_known_task_e193() {
    let mut d = described();
    d["team"][1]["task"] = serde_json::json!("NOPE");
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 1);
    assert_eq!(codes(&findings), ["E193"], "{findings:?}");
}

#[test]
fn non_string_descriptive_fields_are_e194_not_e001() {
    let mut d = described();
    d["run"]["purpose"] = serde_json::json!(5);
    d["projects"][0]["description"] = serde_json::json!(["a"]);
    d["tasks"][0]["description"] = serde_json::json!(true);
    d["team"][0]["goal"] = serde_json::json!(3);
    d["team"][1]["pane"] = serde_json::json!(2);
    d["team"][1]["task"] = serde_json::json!({"id": "A"});
    d["team"][2]["role"] = serde_json::json!(7);
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 1);
    assert!(!has(&findings, "E001"), "the document still parses: {findings:?}");
    assert_eq!(codes(&findings), ["E194"; 7], "one E194 per wrong field, no E192 for a typed role: {findings:?}");
}

#[test]
fn a_blank_or_unsafe_team_pane_is_e195() {
    for pane in ["", "w2:\u{1b}[2Jp1"] {
        let mut d = described();
        d["team"][1]["pane"] = serde_json::json!(pane);
        let (code, findings) = run_check(&d.to_string());
        assert_eq!(code, 1);
        assert_eq!(codes(&findings), ["E195"], "pane {pane:?}: {findings:?}");
    }
}

#[test]
fn an_overlong_purpose_is_w101() {
    let mut d = described();
    d["run"]["purpose"] = serde_json::json!("one\ntwo\nthree");
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 0, "a warning alone does not fail without --strict");
    assert_eq!(codes(&findings), ["W101"], "three lines: {findings:?}");

    d["run"]["purpose"] = serde_json::json!("x".repeat(281));
    let (_, findings) = run_check(&d.to_string());
    assert_eq!(codes(&findings), ["W101"], "281 characters: {findings:?}");

    // the limit counts characters, not bytes, and a trailing newline is not a line
    d["run"]["purpose"] = serde_json::json!(format!("{}\n", "é".repeat(280)));
    let (_, findings) = run_check(&d.to_string());
    assert!(findings.is_empty(), "280 characters and one line: {findings:?}");
}

#[test]
fn a_windows_line_break_in_the_purpose_is_a_line_break() {
    let mut d = described();
    d["run"]["purpose"] = serde_json::json!(format!("{}\r\n{}\r\n", "a".repeat(140), "b".repeat(140)));
    let (_, findings) = run_check(&d.to_string());
    assert!(findings.is_empty(), "two CRLF lines of 280 characters: {findings:?}");

    d["run"]["purpose"] = serde_json::json!("one\r\ntwo\r\nthree");
    let (_, findings) = run_check(&d.to_string());
    assert_eq!(codes(&findings), ["W101"], "three CRLF lines: {findings:?}");

    d["run"]["purpose"] = serde_json::json!("one\rtwo");
    let (_, findings) = run_check(&d.to_string());
    assert_eq!(codes(&findings), ["W103"], "a lone carriage return is still flagged: {findings:?}");
}

#[test]
fn a_shared_team_pane_is_w102() {
    let mut d = described();
    d["team"][2]["pane"] = serde_json::json!("w2:p1");
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 0);
    assert_eq!(codes(&findings), ["W102"], "{findings:?}");
}

#[test]
fn control_or_bidi_characters_in_descriptive_text_are_w103() {
    let mut d = described();
    d["run"]["purpose"] = serde_json::json!("We ship\u{1b}[2J it.");
    d["projects"][0]["description"] = serde_json::json!("line one\nline two");
    d["tasks"][0]["description"] = serde_json::json!("abc\u{202e}def");
    d["team"][0]["role"] = serde_json::json!("Lead\u{7}");
    d["team"][0]["doing"] = serde_json::json!("tab\there");
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 0, "escaped at display like titles, so a warning: {findings:?}");
    assert_eq!(codes(&findings), ["W103"; 5], "{findings:?}");
}

#[test]
fn an_oversized_team_is_rejected_at_admission() {
    let mut d = described();
    d["team"] = serde_json::Value::Array(vec![serde_json::json!({"role": "Writer"}); 257]);
    let (code, findings) = run_check(&d.to_string());
    assert_eq!(code, 1);
    assert_eq!(codes(&findings), ["E002"], "{findings:?}");
}

#[test]
fn the_view_renders_documents_with_descriptive_fields() {
    let (code, _) = run_snapshot(&described().to_string(), &["--width", "120"]);
    assert_eq!(code, 0, "new fields do not break the view");
    let mut d = described();
    d["team"] = serde_json::json!({});
    d["run"]["purpose"] = serde_json::json!(5);
    let (code, _) = run_snapshot(&d.to_string(), &["--width", "120"]);
    assert_eq!(code, 0, "wrong descriptive types do not break the view");
}

#[test]
fn a_delivery_with_its_proof_is_clean_and_every_part_is_optional() {
    for delivery in [
        serde_json::json!({}),
        serde_json::json!({"needs": "approval"}),
        serde_json::json!({"needs": "merge"}),
        serde_json::json!({"needs": "install", "merged": "PR #1"}),
        serde_json::json!({"merged": "abc1234", "installed": "1.2.0"}),
        serde_json::Value::Null,
    ] {
        let mut d = base();
        d["tasks"][0]["delivery"] = delivery.clone();
        let (code, findings) = run_check(&d.to_string());
        assert_eq!((code, findings.len()), (0, 0), "{delivery}: {findings:?}");
    }
}

#[test]
fn a_malformed_delivery_is_e196() {
    for delivery in [
        serde_json::json!("merged"),
        serde_json::json!({"needs": "review"}),
        serde_json::json!({"merged": 401}),
        serde_json::json!({"installed": " "}),
    ] {
        let mut d = base();
        d["tasks"][0]["delivery"] = delivery.clone();
        let (code, findings) = run_check(&d.to_string());
        assert_eq!(code, 1, "{delivery}");
        assert_eq!(codes(&findings), ["E196"], "{delivery}: {findings:?}");
    }
}

#[test]
fn a_delivery_that_contradicts_itself_is_w211() {
    for (state, delivery) in [
        ("done", serde_json::json!({"needs": "merge", "merged": "PR #1"})),
        ("done", serde_json::json!({"needs": "install"})),
        ("done", serde_json::json!({"needs": "install", "merged": "PR #1", "installed": "1.0"})),
        ("working", serde_json::json!({"merged": "PR #1"})),
    ] {
        let mut d = base();
        if state == "working" {
            d["tasks"][0]["state"] = serde_json::json!("working");
            d["tasks"][0]["attempts"][0] = serde_json::json!({"id": "A·a1", "n": 1, "state": "working",
                "locator": {"pane": "w1:p1"}, "liveness": {"prompt_acknowledged": true}});
        }
        d["tasks"][0]["delivery"] = delivery.clone();
        let (code, findings) = run_check(&d.to_string());
        assert_eq!(code, 0, "{delivery}: {findings:?}");
        assert_eq!(codes(&findings), ["W211"], "{delivery}: {findings:?}");
    }
}

#[test]
fn an_open_pr_as_a_number_or_a_link_is_clean() {
    for pr in [
        serde_json::json!("#42"),
        serde_json::json!("https://git.example.com/acme/demo/pull/42"),
        serde_json::json!("https://git.example.com/acme/demo/merge_requests/7"),
        serde_json::Value::Null,
    ] {
        let mut d = base();
        d["tasks"][0]["pr"] = pr.clone();
        let (code, findings) = run_check(&d.to_string());
        assert_eq!((code, findings.len()), (0, 0), "{pr}: {findings:?}");
    }
}

#[test]
fn a_pr_that_is_not_a_nonblank_string_is_e197() {
    for pr in [
        serde_json::json!(""),
        serde_json::json!("  "),
        serde_json::json!(42),
        serde_json::json!(["#42"]),
        serde_json::json!({"number": 42}),
    ] {
        let mut d = base();
        d["tasks"][0]["pr"] = pr.clone();
        let (code, findings) = run_check(&d.to_string());
        assert_eq!(code, 1, "{pr}");
        assert_eq!(codes(&findings), ["E197"], "{pr}: {findings:?}");
    }
}

#[test]
fn a_pr_of_another_shape_is_w212() {
    for pr in ["42", "PR 42", "#4a", "http://git.example.com/acme/demo/pull/42"] {
        let mut d = base();
        d["tasks"][0]["pr"] = serde_json::json!(pr);
        let (code, findings) = run_check(&d.to_string());
        assert_eq!(code, 0, "{pr}: a warning alone does not fail");
        assert_eq!(codes(&findings), ["W212"], "{pr}: {findings:?}");
    }
}

#[test]
fn the_sample_run_passes_strict_check() {
    let out = Command::new(env!("CARGO_BIN_EXE_dagr"))
        .args(["check", concat!(env!("CARGO_MANIFEST_DIR"), "/samples/run.json"), "--strict", "--json"])
        .output()
        .expect("dagr runs");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stdout));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "[]");
}

#[test]
fn a_pr_is_read_without_its_spaces_and_pr_0_is_w212() {
    let mut d = base();
    d["tasks"][0]["pr"] = serde_json::json!(" #42 ");
    let (code, findings) = run_check(&d.to_string());
    assert_eq!((code, findings.len()), (0, 0), "{findings:?}");
    for pr in ["#0", "#000", "https://"] {
        d["tasks"][0]["pr"] = serde_json::json!(pr);
        let (code, findings) = run_check(&d.to_string());
        assert_eq!((code, codes(&findings)), (0, vec!["W212"]), "{pr}: {findings:?}");
    }
}
