//! Palette, glyphs, and the styled line buffer — one palette for every
//! surface, keyed by state.

#[derive(Clone, Copy, PartialEq, Default)]
pub struct Style {
    pub fg: Option<u8>,
    pub bold: bool,
    pub dim: bool,
    /// A line through the text: canceled or retired work.
    pub strike: bool,
}

impl Style {
    pub const fn fg(c: u8) -> Self {
        Style { fg: Some(c), bold: false, dim: false, strike: false }
    }
    pub const fn bold(c: u8) -> Self {
        Style { fg: Some(c), bold: true, dim: false, strike: false }
    }
    pub const fn dim(c: u8) -> Self {
        Style { fg: Some(c), bold: false, dim: true, strike: false }
    }
    pub const fn plain() -> Self {
        Style { fg: None, bold: false, dim: false, strike: false }
    }
    pub const fn plain_dim() -> Self {
        Style { fg: None, bold: false, dim: true, strike: false }
    }
    /// The same ink, struck through when `on`.
    pub const fn struck(self, on: bool) -> Self {
        Style { strike: on, ..self }
    }

    /// The SGR codes that switch this style on. Terminal faint on a grey is
    /// unreadable on a dark background, so a dim grey is only its grey, and
    /// dim default-colour text takes `MUTED`. Hues keep the faint step.
    fn sgr(self, out: &mut String) {
        let fg = self.fg.or(self.dim.then_some(MUTED));
        if self.bold {
            out.push_str("\x1b[1m");
        }
        if self.dim && fg.is_some_and(|c| c < GREY_RAMP) {
            out.push_str("\x1b[2m");
        }
        if self.strike {
            out.push_str("\x1b[9m");
        }
        if let Some(c) = fg {
            out.push_str(&format!("\x1b[38;5;{c}m"));
        }
    }
}

// ── palette (256-color), one hue vocabulary for the whole surface ────
pub const DONE: u8 = 114;
pub const WORKING: u8 = 81;
pub const BLOCKED: u8 = 203;
pub const REVIEW: u8 = 221;
pub const QUEUED: u8 = 249;
pub const FAILED: u8 = 167;
pub const REJECTED: u8 = 209; // orange — a human/review sent it back
pub const EDGE: u8 = 240;
pub const TEXT: u8 = 255;
pub const MUTED: u8 = 249; // secondary text: readable, still below TEXT
pub const ACCENT: u8 = 141; // all relational ink: » ← ▍ tags
pub const RULE: u8 = 238;
pub const GHOST: u8 = 247; // dotted-future rows
pub const EV_REPORTED: u8 = 110;
pub const EV_HEURISTIC: u8 = 180;
pub const SEL_BG: u8 = 236;
/// First index of the 256-colour grey ramp.
const GREY_RAMP: u8 = 232;

pub fn state_color(state: &str) -> u8 {
    match state {
        "done" | "merged" | "live" => DONE,
        "working" => WORKING,
        "blocked" => BLOCKED,
        "review" => REVIEW,
        "queued" | "waiting" | "unclaimed" | "waits_reply" => QUEUED,
        "failed" => FAILED,
        "rejected" => REJECTED,
        "canceled" => MUTED,
        "settled_unverified" => EV_HEURISTIC,
        "lost" => BLOCKED,
        "needs_answer" => REVIEW,
        _ => MUTED,
    }
}

pub fn state_glyph(state: &str) -> char {
    match state {
        "done" | "merged" | "live" => '●',
        // Some terminal/font stacks fall back to a mismatched face for the
        // star. An explicit `*` is the portable escape hatch, and keeps the
        // mark still (auto-detecting visual font metrics is not possible
        // through a terminal protocol).
        "working" if std::env::var("DAGR_WORKING_GLYPH").as_deref() == Ok("*") => '*',
        "working" => '✻',
        "blocked" => '■',
        "queued" | "waiting" | "unclaimed" | "waits_reply" | "review" | "needs_answer" => '○',
        "settled_unverified" => '○',
        "failed" | "rejected" => '✗',
        "canceled" => '×',
        "lost" => '?',
        _ => '·',
    }
}

/// Characters that can change terminal state or reorder visible text. This is
/// intentionally a small terminal-safety set, not a generated Unicode policy.
pub fn terminal_active(c: char) -> bool {
    matches!(c as u32, 0x00..=0x1f | 0x7f..=0x9f | 0x061c | 0x200e..=0x200f | 0x2028..=0x202e | 0x2066..=0x2069)
}

/// Terminal columns of one grapheme cluster, as a terminal that joins
/// emoji sequences draws it: 👨‍👩‍👧, ❤️, 👋🏽, 🇫🇷 and 1️⃣ are two each.
/// Never narrower than the cluster's first character, so a terminal that
/// ignores a text-presentation selector cannot overflow the line.
pub fn cluster_width(g: &str) -> usize {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let first = g.chars().next().and_then(|c| c.width()).unwrap_or(0);
    g.width().max(first)
}

/// Terminal columns of a string, grapheme cluster by cluster.
pub fn text_width(s: &str) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    s.graphemes(true).map(cluster_width).sum()
}

/// Escape producer text at the display boundary. Backslashes are left alone,
/// making repeated boundary calls idempotent while the source document remains
/// untouched.
pub fn terminal_safe(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) <= 0xff && terminal_active(c) => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c if terminal_active(c) => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Evidence tier → (glyph, color). The "how do we know" primitive.
pub fn evidence(tier: &str) -> (char, u8) {
    match tier {
        "verified" => ('◆', DONE),
        "reported" => ('◇', EV_REPORTED),
        "heuristic" => ('≈', EV_HEURISTIC),
        _ => ('!', BLOCKED), // asserted — or absent, which renders the same
    }
}

// ── styled line buffer: build one row as (text, style) spans ────────
pub struct Line {
    w: usize,
    ch: Vec<char>,
    /// The rest of a grapheme cluster whose first character is in `ch`
    /// (a ZWJ sequence, a skin tone, a flag's second letter).
    ext: Vec<Option<Box<str>>>,
    st: Vec<Style>,
}

impl Line {
    pub fn new(w: usize) -> Self {
        Line { w, ch: vec![' '; w], ext: vec![None; w], st: vec![Style::plain(); w] }
    }

    /// Place `s` starting at visible column `x`; clips at the buffer edge.
    /// Place text at column x; returns the next free column. Cells are
    /// terminal columns and hold whole grapheme clusters: a wide one claims
    /// two (the second holds a '\0' continuation the renderer skips), a
    /// cluster of no width is dropped — producer text can be anything,
    /// geometry must survive it.
    pub fn put(&mut self, x: usize, s: &str, style: Style) -> usize {
        use unicode_segmentation::UnicodeSegmentation;
        let mut xi = x;
        for g in terminal_safe(s).graphemes(true) {
            let cw = cluster_width(g);
            if cw == 0 {
                continue;
            }
            if xi + cw > self.w {
                break;
            }
            let mut chars = g.chars();
            self.ch[xi] = chars.next().unwrap_or(' ');
            self.ext[xi] = Some(chars.as_str()).filter(|rest| !rest.is_empty()).map(Box::from);
            self.st[xi] = style;
            for k in xi + 1..xi + cw {
                self.ch[k] = '\0';
                self.ext[k] = None;
                self.st[k] = style;
            }
            xi += cw;
        }
        xi
    }

    /// Whether cell `i` carries the strike. It runs through words and the
    /// single space between them, never through padding or wider gaps.
    fn struck_at(&self, i: usize) -> bool {
        let ink = |j: usize| j < self.w && self.st[j].strike && self.ch[j] != ' ';
        self.st[i].strike && (self.ch[i] != ' ' || (i > 0 && ink(i - 1) && ink(i + 1)))
    }

    /// Emit the row as ANSI. `bg` lays a selection background under the
    /// full width; `pad` keeps trailing blank cells (for side-by-side
    /// panel joins) instead of trimming them.
    pub fn render(&self, bg: Option<u8>, pad: bool) -> String {
        let end = if bg.is_some() || pad {
            self.w
        } else {
            self.ch.iter().rposition(|c| *c != ' ').map_or(0, |p| p + 1)
        };
        let mut out = String::new();
        if let Some(b) = bg {
            out.push_str(&format!("\x1b[48;5;{b}m"));
        }
        let mut cur: Option<Style> = None;
        for i in 0..end {
            let sty = self.st[i].struck(self.struck_at(i));
            if cur != Some(sty) {
                out.push_str("\x1b[39m\x1b[22m");
                if cur.is_some_and(|c| c.strike) {
                    out.push_str("\x1b[29m");
                }
                sty.sgr(&mut out);
                cur = Some(sty);
            }
            if self.ch[i] != '\0' {
                out.push(self.ch[i]);
                if let Some(rest) = &self.ext[i] {
                    out.push_str(rest);
                }
            }
        }
        out.push_str("\x1b[0m");
        out
    }
}

pub fn paint(s: &str, style: Style) -> String {
    let mut out = String::new();
    style.sgr(&mut out);
    out.push_str(&terminal_safe(s));
    out.push_str("\x1b[0m");
    out
}

/// Truncate to n terminal COLUMNS (not chars): wide glyphs count double,
/// combining marks count zero, and a grapheme cluster is never split.
pub fn trunc(s: &str, n: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    let safe = terminal_safe(s);
    let s = safe.as_str();
    let total = text_width(s);
    if total <= n {
        return s.to_string();
    }
    if n == 0 {
        return String::new();
    }
    let mut t = String::new();
    let mut used = 0;
    for g in s.graphemes(true) {
        let cw = cluster_width(g);
        if used + cw > n - 1 {
            break;
        }
        t.push_str(g);
        used += cw;
    }
    t.push('…');
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_controls_become_visible_text_only_at_paint_boundaries() {
        let source = "title\n\x1b[31m\u{202e}tail".to_string();
        assert_eq!(
            terminal_safe(&source),
            "title\\n\\x1b[31m\\u{202e}tail"
        );
        assert_eq!(source.as_bytes()[5], b'\n', "source stays byte-for-byte unchanged");

        let mut line = Line::new(80);
        line.put(0, &source, Style::plain());
        let rendered = line.render(None, false);
        assert!(!rendered.contains("\x1b[31m"));
        assert!(rendered.contains("\\x1b[31m\\u{202e}"), "{rendered:?}");
    }

    #[test]
    fn greys_are_never_faint_and_sit_clearly_below_primary_text() {
        let [muted, queued, ghost, text] = std::hint::black_box([MUTED, QUEUED, GHOST, TEXT]);
        assert!(muted >= 248 && queued >= 248 && ghost >= 246 && text >= muted + 4);
        for style in [Style::dim(MUTED), Style::dim(GHOST), Style::dim(RULE), Style::plain_dim()] {
            let mut line = Line::new(4);
            line.put(0, "x", style);
            for out in [line.render(None, false), paint("x", style)] {
                assert!(!out.contains("\x1b[2m"), "{out:?}");
            }
        }
        // default-colour dim text takes the muted grey instead of faint
        assert!(paint("x", Style::plain_dim()).contains(&format!("\x1b[38;5;{MUTED}m")));
        // hues keep their faint step: it is what ranks them below live ones
        assert!(paint("x", Style::dim(DONE)).contains("\x1b[2m"));
    }
}
