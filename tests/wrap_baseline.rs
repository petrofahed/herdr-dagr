//! Wrapping must not touch a frame where everything already fits: these
//! records render byte-identical to v0.4.0 (b4f5cfd) at wide widths. The
//! hashes are FNV-1a of `dagr view --snapshot --width N` output captured
//! from b4f5cfd in CI, for every record × width whose old frame had no `…`
//! (example 09 is left out: its team widens the sidecar by design).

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

/// (record, width, FNV-1a of the v0.4.0 snapshot)
const IDENTICAL: &[(&str, usize, u64)] = &[
    ("01", 100, 0xf180f6b0e91e08bd),
    ("01", 120, 0x875e1b0731f56af4),
    ("01", 146, 0x85b18c676497eb34),
    ("01", 160, 0xb0b16e95cd6fbba0),
    ("01", 200, 0x3cc06c258383fd30),
    ("02", 100, 0x23d331ecb8c181f2),
    ("02", 120, 0x81db2a0cda879c7b),
    ("02", 146, 0xf0147d66894398ef),
    ("02", 160, 0x98b6f72494131ae7),
    ("02", 200, 0xcefab15c8b3ece87),
    ("03", 120, 0x662865fc7514ee83),
    ("03", 146, 0x68362fbbe0a822c9),
    ("03", 160, 0xd643714f74d29c51),
    ("03", 200, 0x0e336cda186bd7f1),
    ("04", 120, 0xbe299decde69ede0),
    ("04", 146, 0x37e6911c84677e10),
    ("04", 160, 0x256f69a86af04edc),
    ("04", 200, 0xe5c8c5db617911ec),
    ("05a", 120, 0x467605400b0fd24a),
    ("05a", 146, 0x598ab7bf2a3948eb),
    ("05a", 160, 0xec5e15c307e8367f),
    ("05a", 200, 0x1079b0076d301b4f),
    ("05b", 146, 0x371a5e63d27f930b),
    ("05b", 160, 0x51c9b2171d33be0f),
    ("05b", 200, 0x63f517a216ce911f),
    ("06", 120, 0x5047627169194ed6),
    ("07", 146, 0x27aaf43e08fb6f2e),
    ("07", 160, 0x13c00aed83c4554a),
    ("07", 200, 0xa0bbec3a92ac3d9a),
    ("08", 120, 0xc0e6c24b2d4be870),
    ("08", 200, 0x06957b34168f3724),
    ("run", 120, 0xedf8d2263ca7cb90),
];

#[test]
fn frames_that_fit_render_byte_identical_to_v040() {
    let mut changed = Vec::new();
    for (name, width, want) in IDENTICAL {
        let doc = RECORDS.iter().find(|(n, _)| n == name).expect("record").1;
        let out = snapshot(doc, *width);
        if fnv(&out) != *want {
            changed.push(format!("{name}@{width}:\n{}", String::from_utf8_lossy(&out)));
        }
    }
    assert!(changed.is_empty(), "frames changed although everything fits:\n{}", changed.join("\n"));
}
