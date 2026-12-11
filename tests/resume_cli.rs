use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};

const CODEX: &str = "7d1f7d3e-049a-4bff-91d4-9a900027e365";
const CLAUDE: &str = "e89b7b5d-18b6-4b85-bbc4-9dd29ebc897b";

struct RunDir(PathBuf);

impl RunDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "dagr-resume-{}-{:?}", std::process::id(), std::thread::current().id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, doc: &Value) {
        fs::write(self.0.join(name), serde_json::to_vec(doc).unwrap()).unwrap();
    }

    fn sidecar(&self) -> String {
        fs::read_to_string(self.0.join("RESUME.txt")).unwrap()
    }

    fn command(&self, subcommand: &str, name: &str, flags: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_dagr"))
            .current_dir(&self.0)
            .args([subcommand, name])
            .args(flags)
            .output()
            .unwrap()
    }

    fn spawn_resume(&self, name: &str) -> Child {
        Command::new(env!("CARGO_BIN_EXE_dagr"))
            .current_dir(&self.0)
            .args(["resume", name])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn resume(&self, result: i32, doc: &Value) -> String {
        self.write("run.json", doc);
        let out = self.command("resume", "run.json", &[]);
        assert_eq!(out.status.code(), Some(result), "{out:?}");
        self.sidecar()
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn record() -> Value {
    json!({
        "dagr": 3,
        "run": {
            "id": "recovery", "title": "Files", "purpose": "To verify independent recovery.",
            "herdr_session": "manual-team",
            "orchestrator": {"agent": "lead", "pane": "w1:p2"}
        },
        "generated_at": "2026-12-11T12:00:00Z",
        "team": [{
            "role": "Lead", "agent": "lead", "pane": "w1:p2",
            "provider": "codex", "session_id": CODEX,
            "worktree": "/tmp/team's work; $notes"
        }],
        "tasks": []
    })
}

#[test]
fn renders_the_commands_from_a_record_without_running_them() {
    let dir = RunDir::new();
    let doc = record();
    dir.write("run.json", &doc);

    let check = dir.command("check", "run.json", &["--strict", "--json"]);
    assert!(check.status.success(), "{check:?}");
    assert_eq!(check.stdout, b"[]\n");

    let wide = dir.command("view", "run.json", &["--snapshot", "--width", "120"]);
    assert!(wide.status.success(), "{wide:?}");
    let wide = String::from_utf8(wide.stdout).unwrap();
    assert!(wide.find("To verify independent recovery.").unwrap() < wide.find("Resume").unwrap(), "{wide}");
    assert!(wide.contains("herdr session attach manual-team"), "{wide}");
    assert!(wide.contains(&format!("codex resume {CODEX}")), "{wide}");

    let narrow = dir.command("view", "run.json", &["--snapshot", "--compact", "--width", "20"]);
    assert!(narrow.status.success(), "{narrow:?}");
    let narrow = String::from_utf8(narrow.stdout).unwrap();
    for text in ["Resume", "herdr session", "manual-team", "codex resume", "7d1f7d3e"] {
        assert!(narrow.contains(text), "missing {text:?}: {narrow}");
    }
    assert!(!dir.0.join("RESUME.txt").exists(), "check and snapshots are read-only");
    assert!(!dir.0.join(".dagr-resume.lock").exists(), "readers do not create a lock");

    let guide = dir.resume(0, &doc);
    assert!(guide.contains("Go to Lead pane w1:p2."));
    assert!(guide.contains("If the Lead is running or you are unsure, stop here."));
    assert!(guide.contains(r"cd -- '/tmp/team'\''s work; $notes'"));
    assert!(guide.contains(&format!("codex resume {CODEX}")));
    assert!(guide.find("herdr session attach").unwrap() < guide.find("codex resume").unwrap());
}

#[test]
fn handover_invalidates_old_commands_and_external_resume_has_the_right_target() {
    let dir = RunDir::new();
    let mut doc = record();
    dir.resume(0, &doc);

    doc["run"]["orchestrator"] = json!({"agent": "next", "pane": "w1:p2"});
    doc["team"] = json!([
        {"role": "Former Lead", "agent": "lead"},
        {"role": "Lead", "agent": "next", "pane": "w1:p2", "external": true}
    ]);
    let guide = dir.resume(1, &doc);
    assert!(guide.contains("herdr session attach manual-team"));
    assert!(guide.contains("Native resume unavailable"));
    assert!(!guide.contains(CODEX));
    assert!(!guide.contains("codex resume"));

    doc["team"][1]["provider"] = json!("claude");
    doc["team"][1]["session_id"] = json!(CLAUDE);
    doc["team"][1]["worktree"] = json!(r"F:\Work Area\lead's tree; $notes");
    let guide = dir.resume(0, &doc);
    assert!(guide.contains("Herdr pane w1:p2 shows status only. Check the external Lead directly."));
    assert!(guide.contains("in an external terminal"));
    assert!(guide.contains(r"Set-Location -LiteralPath 'F:\Work Area\lead''s tree; $notes' -ErrorAction Stop"));
    assert!(guide.contains(&format!("claude --resume {CLAUDE}")));
    assert!(!guide.contains(CODEX));

    doc["team"][0]["pane"] = json!("w1:p2");
    assert!(!dir.resume(1, &doc).contains(CLAUDE));

    doc["run"].as_object_mut().unwrap().remove("herdr_session");
    let guide = dir.resume(1, &doc);
    assert!(!guide.contains("herdr session attach"));
    assert!(!guide.contains(CLAUDE));
}

#[test]
fn rejects_unsafe_or_unverified_metadata_and_preserves_legacy_strict_check() {
    let dir = RunDir::new();
    let mut doc = record();
    doc["run"].as_object_mut().unwrap().remove("herdr_session");
    dir.write("run.json", &doc);
    let check = dir.command("check", "run.json", &["--strict", "--json"]);
    assert!(check.status.success(), "{check:?}");
    let advisory = dir.command("check", "run.json", &[]);
    assert!(String::from_utf8(advisory.stderr).unwrap().contains("W214"));

    for (field, value) in [("herdr_session", json!(null)), ("herdr_session", json!("--help")), ("herdr_session", json!("team; exit"))] {
        doc["run"][field] = value;
        assert!(!dir.resume(1, &doc).contains("herdr session attach"));
        let check = dir.command("check", "run.json", &["--strict", "--json"]);
        assert_eq!(check.status.code(), Some(1), "{check:?}");
        assert!(String::from_utf8(check.stdout).unwrap().contains("W213"));
    }

    for (field, value) in [
        ("session_id", json!("00000000-0000-0000-0000-000000000000")),
        ("session_id", json!("latest")),
        ("provider", json!("other")),
        ("worktree", json!(r"F:relative")),
        ("worktree", json!("/tmp/one\nanother")),
        ("external", json!("true")),
    ] {
        let mut doc = record();
        doc["team"][0][field] = value;
        let guide = dir.resume(1, &doc);
        assert!(guide.contains("herdr session attach manual-team"));
        assert!(!guide.contains("codex resume"));
    }
}

#[test]
fn preserves_a_sidecar_for_another_record_and_invalidates_an_unreadable_source() {
    let dir = RunDir::new();
    let doc = record();
    let original = dir.resume(0, &doc);
    dir.write("other.json", &doc);
    let out = dir.command("resume", "other.json", &[]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert_eq!(dir.sidecar(), original);

    fs::write(dir.0.join("run.json"), "{broken").unwrap();
    let out = dir.command("resume", "run.json", &[]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(dir.sidecar().contains("The run record is unavailable or invalid."));
    assert!(!dir.sidecar().contains(CODEX));

    dir.resume(0, &doc);
    fs::remove_file(dir.0.join("run.json")).unwrap();
    let out = dir.command("resume", "run.json", &[]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(!dir.sidecar().contains("herdr session attach"));
}

#[test]
fn blocked_writer_reads_the_handover_after_acquiring_the_lock() {
    let dir = RunDir::new();
    let mut doc = record();
    dir.resume(0, &doc);
    let lock = publication_lock(&dir);

    let mut pending = dir.spawn_resume("run.json");
    std::thread::sleep(std::time::Duration::from_millis(250));
    assert!(pending.try_wait().unwrap().is_none(), "writer ignored the publication lock");

    doc["team"][0].as_object_mut().unwrap().remove("session_id");
    dir.write("run.json", &doc);
    drop(lock);

    let out = pending.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let guide = dir.sidecar();
    assert!(guide.contains("herdr session attach manual-team"));
    assert!(guide.contains("Native resume unavailable"));
    assert!(!guide.contains(CODEX));
}

#[test]
fn simultaneous_first_writers_preserve_the_winning_records_copy() {
    let dir = RunDir::new();
    let mut first = record();
    dir.write("first.json", &first);
    first["run"]["herdr_session"] = json!("other-team");
    dir.write("second.json", &first);
    let lock = publication_lock(&dir);

    let a = dir.spawn_resume("first.json");
    let b = dir.spawn_resume("second.json");
    drop(lock);

    let a = a.wait_with_output().unwrap();
    let b = b.wait_with_output().unwrap();
    let guide = dir.sidecar();
    match (a.status.code(), b.status.code()) {
        (Some(0), Some(2)) => {
            assert!(guide.contains("first.json"));
            assert!(guide.contains("herdr session attach manual-team"));
        }
        (Some(2), Some(0)) => {
            assert!(guide.contains("second.json"));
            assert!(guide.contains("herdr session attach other-team"));
        }
        _ => panic!("expected one owner and one refusal: {a:?} {b:?}"),
    }
}

fn publication_lock(dir: &RunDir) -> fs::File {
    let lock = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .open(dir.0.join(".dagr-resume.lock")).unwrap();
    lock.lock().unwrap();
    lock
}
