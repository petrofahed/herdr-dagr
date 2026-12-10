//! Frames where everything fits are pinned, so a change to them is always
//! deliberate: every record × width (100, 120, 146, 160, 200) whose v0.4.0
//! frame had no `…`: 32 frames. Example 09 is left out (its team widens the
//! sidecar by design), and so is `samples/states.json` (every one of its old
//! frames cut something).
//!
//! The hashes are FNV-1a of the whole `dagr view --snapshot --width N` output,
//! colour codes included. Re-pinned for the readable greys, and again for the
//! piece rows (state and model in two right columns, no session name). `run`
//! at 120 re-pinned once more when the sample's L5d gained `pr` (`done · PR #42`).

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
    ("run", include_str!("../samples/run.json")),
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

/// (record, width, FNV-1a of the snapshot)
const IDENTICAL: &[(&str, usize, u64)] = &[
    ("01", 100, 0x8afba3dca7c5875f),
    ("01", 120, 0xde369a2ca65ea1c4),
    ("01", 146, 0x40815917d96681da),
    ("01", 160, 0x73ab903e12dfcc8a),
    ("01", 200, 0x74eb9fdc3e6f6dca),
    ("02", 100, 0x10f5dc25f107e2b1),
    ("02", 120, 0x063bbb54e4c15716),
    ("02", 146, 0xf0bd0e0a5c8f9bf5),
    ("02", 160, 0x8d7a3955653ad571),
    ("02", 200, 0x0bebd76764316761),
    ("03", 120, 0xaccb4aeadc1eb0a4),
    ("03", 146, 0x14f75f9e3b427ded),
    ("03", 160, 0xfa6b41f619910211),
    ("03", 200, 0x60cf3b3fb8129f21),
    ("04", 120, 0x8c77b01ad70f5cc2),
    ("04", 146, 0x3fc3a4ce2ded1f5d),
    ("04", 160, 0x0e4904f129447589),
    ("04", 200, 0x5e095c08f40d6df9),
    ("05a", 120, 0xb0b00de2b72ac21e),
    ("05a", 146, 0xe5be0a294fe60044),
    ("05a", 160, 0xf75ff59f7059f99c),
    ("05a", 200, 0x124d9ab1b439713c),
    ("05b", 146, 0x8af54069d749af1d),
    ("05b", 160, 0xb26d8c91c6d37171),
    ("05b", 200, 0xbf929259e9ee3a81),
    ("06", 120, 0x5fcf8ab166da9c37),
    ("07", 146, 0x83213cd72b5c73da),
    ("07", 160, 0xd0a010365816bf8a),
    ("07", 200, 0x1ecbdb4ceeebf98a),
    ("08", 120, 0xd97a7eaddb964898),
    ("08", 200, 0xcc09b24276ed5c7e),
    ("run", 120, 0x3e26243c56374d4d),
];

#[test]
fn frames_that_fit_render_byte_identical_to_the_baseline() {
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
