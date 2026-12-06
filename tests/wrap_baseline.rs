//! Temporary: capture the pre-wrap renderer's snapshot hashes in CI.

use std::process::Command;

const RECORDS: &[(&str, &str)] = &[
    ("01", include_str!("../skills/dagr-producer/examples/01-init.json")),
    ("02", include_str!("../skills/dagr-producer/examples/02-first-attempt.json")),
    ("03", include_str!("../skills/dagr-producer/examples/03-send-back.json")),
    ("04", include_str!("../skills/dagr-producer/examples/04-gate-promotion.json")),
    ("05a", include_str!("../skills/dagr-producer/examples/05a-policy-declared.json")),
    ("05b", include_str!("../skills/dagr-producer/examples/05b-policy-materialized.json")),
    ("06", include_str!("../skills/dagr-producer/examples/06-evidence-tiers.json")),
    ("07", include_str!("../skills/dagr-producer/examples/07-answer-question.json")),
    ("08", include_str!("../skills/dagr-producer/examples/08-project-scopes-and-message.json")),
    ("09", include_str!("../skills/dagr-producer/examples/09-purpose-phases-and-team.json")),
    ("run", include_str!("../samples/run.json")),
    ("states", include_str!("../samples/states.json")),
];

fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn snapshot(doc: &str, width: usize) -> Vec<u8> {
    let dir = std::env::temp_dir().join(format!("dagr-base-{}-{width}-{}", std::process::id(), fnv(doc.as_bytes())));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("run.json");
    std::fs::write(&path, doc).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_dagr"))
        .args(["view", path.to_str().unwrap(), "--snapshot", "--width", &width.to_string()])
        .env_remove("DAGR_WORKING_GLYPH")
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    out.stdout
}

#[test]
fn capture_baseline() {
    let mut report = String::new();
    for (name, doc) in RECORDS {
        for width in [100usize, 120, 146, 160, 200] {
            let out = snapshot(doc, width);
            let text = String::from_utf8_lossy(&out);
            report.push_str(&format!(
                "BASE {name} {width} {:016x} ellipsis={}\n",
                fnv(&out),
                text.contains('…')
            ));
        }
    }
    panic!("baseline capture\n{report}");
}
