//! Rows → ANSI frames. Two layouts, both established terminal grammars:
//! `sidecar` (≥ ~146 cols: trace left, attention queue right) folding to
//! `cockpit` (full-width trace). Interactive browsing uses a stable
//! four-row inspector; an explicit detail mode swaps the trace for a
//! focus-plus-context lens above the full card. Renderers are pure functions
//! of (state, width, presentation mode).

use crate::contract::{Attempt, Doc, Task};
use crate::model::{parse_min, GateJoin, PhaseState, PhaseSummary, Row, Scene, Seg};
use crate::style::{self, paint, trunc, Line, Style};
use crate::team::{MemberView, TeamView};
use unicode_width::UnicodeWidthStr;

/// Sidecar needs its left panel to keep the full column grammar (≥96
/// cols beside the 48-col attention rail + gutter); folding earlier put the trace
/// through compact rows while a full-width cockpit would have been richer
/// (F5's inversion band). 146 = 96 + QUEUE_W + 2.
pub const FOLD_WIDTH: usize = 146;
const QUEUE_W: usize = 48;

/// Put segments left-to-right, hard-stopped at `limit` columns so a long
/// tail can never bleed into the next column (F4).
fn seg_put(line: &mut Line, mut x: usize, segs: &[Seg], limit: usize) -> usize {
    for Seg(s, st) in segs {
        if x >= limit {
            break;
        }
        x = line.put(x, &trunc(s, limit - x), *st);
    }
    x
}

fn seg_width(segs: &[Seg]) -> usize {
    segs.iter().map(|Seg(s, _)| style::text_width(s)).sum()
}

// ── wrapping ────────────────────────────────────────────────────────

/// One styled cell of text: a grapheme cluster after `terminal_safe`, so a
/// ZWJ sequence, a skin tone or a flag is one cell and never split.
type Cell<'a> = (&'a str, Style);

fn cells_width(cells: &[Cell]) -> usize {
    cells.iter().map(|(g, _)| style::cluster_width(g)).sum()
}

/// Segments as terminal-safe text, ready to be cut into cells.
fn safe_segs(segs: &[Seg]) -> Vec<(String, Style)> {
    segs.iter().map(|Seg(s, st)| (style::terminal_safe(s), *st)).collect()
}

/// The grapheme-cluster cells of terminal-safe segments.
fn cells_of(safe: &[(String, Style)]) -> Vec<Cell<'_>> {
    use unicode_segmentation::UnicodeSegmentation;
    safe.iter().flat_map(|(s, st)| s.graphemes(true).map(move |g| (g, *st))).collect()
}

/// Group consecutive cells of one style back into segments.
fn cells_to_segs(cells: &[Cell]) -> Vec<Seg> {
    let mut out: Vec<Seg> = Vec::new();
    for &(g, st) in cells {
        match out.last_mut() {
            Some(Seg(s, last)) if *last == st => s.push_str(g),
            _ => out.push(Seg(g.to_string(), st)),
        }
    }
    out
}

/// A lone symbol (`⚠`, `⇠`, `·`, `—`, `+3`'s `+` …) never ends a line on its
/// own: it stays with the word after it.
fn is_glue(word: &[Cell]) -> bool {
    word.len() == 1 && !word[0].0.chars().next().is_some_and(char::is_alphanumeric)
}

/// Word-wrap styled segments: the first line gets `first` columns, the
/// others `rest`. Lines break at spaces; only a word wider than a whole line
/// is broken, between grapheme clusters (never inside a wide glyph or an
/// emoji sequence). Spaces at a break are dropped; leading spaces of the
/// first line are kept, so a line that fits comes back exactly as given.
pub(crate) fn wrap_segs(segs: &[Seg], first: usize, rest: usize) -> Vec<Vec<Seg>> {
    let first = first.max(1);
    let rest = rest.max(1);
    let safe = safe_segs(segs);
    let cells = cells_of(&safe);
    // tokens: (leading spaces, word); a glue symbol takes the next word along
    let mut tokens: Vec<(Vec<Cell>, Vec<Cell>)> = Vec::new();
    let mut i = 0;
    while i < cells.len() {
        let mut spaces = Vec::new();
        while i < cells.len() && cells[i].0 == " " {
            spaces.push(cells[i]);
            i += 1;
        }
        let mut word = Vec::new();
        while i < cells.len() && cells[i].0 != " " {
            word.push(cells[i]);
            i += 1;
        }
        let glue_prev = tokens.last().is_some_and(|(_, w)| is_glue(w)) && !word.is_empty();
        if glue_prev {
            let (_, prev) = tokens.last_mut().expect("checked");
            prev.extend(spaces);
            prev.extend(word);
        } else {
            tokens.push((spaces, word));
        }
    }

    let mut lines: Vec<Vec<Cell>> = Vec::new();
    let mut cur: Vec<Cell> = Vec::new();
    let mut cur_w = 0usize;
    let mut limit = first;
    let has_text = |cur: &[Cell]| cur.iter().any(|(g, _)| *g != " ");
    for (spaces, word) in tokens {
        let at_start = lines.is_empty() && !has_text(&cur);
        let sp_w = cells_width(&spaces);
        let word_w = cells_width(&word);
        if at_start {
            // leading spaces of the first line are part of the layout
            cur.extend(spaces.iter().copied());
            cur_w += sp_w;
        } else if cur_w + sp_w + word_w <= limit {
            cur.extend(spaces.iter().copied());
            cur_w += sp_w;
        } else if has_text(&cur) {
            lines.push(std::mem::take(&mut cur));
            cur_w = 0;
            limit = rest;
        }
        if cur_w + word_w <= limit {
            cur.extend(word.iter().copied());
            cur_w += word_w;
            continue;
        }
        // hard break: the word alone is wider than the line
        for cell in word {
            let cw = style::cluster_width(cell.0);
            if cur_w + cw > limit && has_text(&cur) {
                lines.push(std::mem::take(&mut cur));
                cur_w = 0;
                limit = rest;
            }
            if cell.0 == " " && !has_text(&cur) && !lines.is_empty() {
                continue; // a glued word's space never starts a line
            }
            cur.push(cell);
            cur_w += cw;
        }
    }
    if has_text(&cur) || lines.is_empty() {
        lines.push(cur);
    }
    lines
        .into_iter()
        .map(|mut line| {
            while line.last().is_some_and(|(g, _)| *g == " ") {
                line.pop();
            }
            cells_to_segs(&line)
        })
        .collect()
}

/// End a line with `…` inside `width` columns: the block it belongs to ran
/// out of rows.
fn ellipsize(line: &[Seg], width: usize) -> Vec<Seg> {
    if width == 0 {
        return Vec::new();
    }
    let safe = safe_segs(line);
    let mut cells = cells_of(&safe);
    let st = cells.last().map(|(_, st)| *st).unwrap_or_else(|| Style::dim(style::MUTED));
    while !cells.is_empty() && cells_width(&cells) + 1 > width {
        cells.pop();
    }
    while cells.last().is_some_and(|(g, _)| *g == " ") {
        cells.pop();
    }
    cells.push(("…", st));
    cells_to_segs(&cells)
}

/// Wrap and keep at most `max` lines; the last kept line ends with `…` when
/// text was left over.
fn wrap_capped(segs: &[Seg], first: usize, rest: usize, max: usize) -> Vec<Vec<Seg>> {
    let mut lines = wrap_segs(segs, first, rest);
    if max > 0 && lines.len() > max {
        lines.truncate(max);
        let width = if max == 1 { first } else { rest };
        let last = lines.pop().expect("max > 0");
        lines.push(ellipsize(&last, width));
    }
    lines
}

/// The column continuation lines start at: the field's own start, unless
/// that is past half the pane, then `base`; and never so deep that fewer
/// than `MIN_WRAP` columns are left (a deep rail then yields to the text).
fn cap_indent(indent: usize, base: usize, w: usize) -> usize {
    let indent = if indent > w / 2 { base.min(indent) } else { indent };
    indent.min(w.saturating_sub(1 + MIN_WRAP)).max(1.min(indent))
}

const MIN_WRAP: usize = 12;

/// Draw wrapped lines: the first at `x0`, the rest at `indent`, each kept
/// left of `limit` (so the terminal's last cell stays empty).
fn draw_wrapped(lines: &[Vec<Seg>], x0: usize, indent: usize, w: usize, limit: usize) -> Vec<String> {
    lines
        .iter()
        .enumerate()
        .map(|(i, segs)| {
            let mut l = Line::new(w);
            seg_put(&mut l, if i == 0 { x0 } else { indent }, segs, limit);
            l.render(None, false)
        })
        .collect()
}

/// A text block that starts at `x0` and continues at `indent`, at most
/// `max` lines, never touching the terminal's last cell.
fn text_block(segs: &[Seg], x0: usize, indent: usize, w: usize, max: usize) -> Vec<String> {
    let limit = w.saturating_sub(1);
    let indent = cap_indent(indent, x0, w);
    let first = limit.saturating_sub(x0);
    let rest = limit.saturating_sub(indent);
    if first == 0 || rest == 0 {
        let mut l = Line::new(w);
        seg_put(&mut l, x0, segs, limit);
        return vec![l.render(None, false)];
    }
    draw_wrapped(&wrap_capped(segs, first, rest, max), x0, indent, w, limit)
}

/// The rail under a row: verticals that continue below it stay, branch
/// ends and leads turn to spaces.
fn rail_continuation(rail: &str) -> String {
    rail.chars()
        .map(|c| match c {
            '│' | '├' | '┼' => '│',
            _ => ' ',
        })
        .collect()
}

/// Continuation lines of a multi-line trace row: the lit bar, the rail
/// carried down, and the child stem under the node when its children
/// follow. `pieces` are (column, text, limit) for each wrapped field.
fn continuation_line(
    row: &Row,
    rail: &str,
    stem: Option<usize>,
    pieces: &[(usize, &[Seg], usize)],
    w: usize,
    selected: bool,
) -> String {
    let mut l = Line::new(w);
    if row.lit {
        l.put(0, "▍", Style::bold(style::ACCENT));
    }
    let rail_style = if row.dotted { Style::fg(style::GHOST) } else { Style::fg(style::EDGE) };
    // text that had to start inside a deep rail wins over the verticals
    let text_x = pieces.iter().map(|(x, _, _)| *x).min().unwrap_or(w);
    let carried: String = rail_continuation(rail).chars().take(text_x.saturating_sub(1)).collect();
    l.put(1, &carried, rail_style);
    if let Some(x) = stem {
        if x < text_x {
            l.put(x, "│", Style::fg(style::EDGE));
        }
    }
    for (x, segs, limit) in pieces {
        seg_put(&mut l, *x, segs, *limit);
    }
    l.render(if selected { Some(style::SEL_BG) } else { None }, true)
}

/// The column a row's visible children hang from, when they follow it.
fn child_stem(row: &Row, drawn_rail: &str) -> Option<usize> {
    if !row.has_kids || row.fold.is_some() {
        return None;
    }
    if row.project {
        return Some(1 + drawn_rail.width() + 2);
    }
    if row.rail == " " {
        Some(1)
    } else {
        Some(1 + drawn_rail.width())
    }
}

fn join_mark_style(state: &str) -> Style {
    Style {
        fg: Some(style::state_color(state)),
        bold: matches!(state, "working" | "blocked" | "failed" | "lost"),
        dim: false,
    }
}

/// The join carries the same information at three densities. Prefer the
/// per-input strip; collapse to state counts, then to N→1 when the rail or
/// terminal leaves less room. The selected gate still unrolls exact ids.
fn join_candidates(join: &GateJoin) -> [Vec<Seg>; 3] {
    let mut full: Vec<Seg> = join
        .states
        .iter()
        .map(|state| {
            Seg(
                style::state_glyph(state).to_string(),
                join_mark_style(state),
            )
        })
        .collect();
    full.push(Seg("→".into(), Style::fg(style::ACCENT)));

    let mut counts = Vec::new();
    let mut emitted = 0usize;
    for state in [
        "done",
        "working",
        "review",
        "needs_answer",
        "blocked",
        "ready",
        "waiting",
        "unassigned",
        "queued",
        "failed",
        "rejected",
        "canceled",
        "settled_unverified",
        "lost",
    ] {
        let count = join.states.iter().filter(|s| s.as_str() == state).count();
        if count == 0 {
            continue;
        }
        if emitted > 0 {
            counts.push(Seg(" ".into(), Style::plain()));
        }
        counts.push(Seg(
            format!("{}{count}", style::state_glyph(state)),
            join_mark_style(state),
        ));
        emitted += count;
    }
    let unknown = join.states.len().saturating_sub(emitted);
    if unknown > 0 {
        if emitted > 0 {
            counts.push(Seg(" ".into(), Style::plain()));
        }
        counts.push(Seg(format!("·{unknown}"), Style::fg(style::MUTED)));
    }
    counts.push(Seg("→".into(), Style::fg(style::ACCENT)));

    let total = vec![Seg(
        format!("{}→1 ", join.states.len()),
        Style::bold(style::ACCENT),
    )];
    [full, counts, total]
}

/// Draw the optional join prefix, row glyph, and id while reserving enough
/// room for a recognizable id. Returns the first column after the id.
fn row_head(
    line: &mut Line,
    row: &Row,
    mut x: usize,
    limit: usize,
    force_tiny_join: bool,
    name_prefix: usize,
) -> usize {
    if let Some(join) = &row.join {
        let reserve_name = row.name.width().min(name_prefix) + 2; // glyph + gap + useful id
        let room = limit.saturating_sub(x + reserve_name);
        let candidates = join_candidates(join);
        let picked = if force_tiny_join {
            candidates.get(2).filter(|segs| seg_width(segs) <= room)
        } else {
            candidates.iter().find(|segs| seg_width(segs) <= room)
        };
        if let Some(segs) = picked {
            x = seg_put(line, x, segs, limit);
        }
    }
    x = line.put(
        x,
        &row.glyph.to_string(),
        Style { fg: Some(row.glyph_color), bold: row.hot, dim: false },
    );
    let name_style = if row.dotted && row.glyph != '»' {
        Style::fg(style::GHOST)
    } else if row.glyph == '»' {
        Style::fg(style::ACCENT)
    } else {
        Style { fg: Some(row.glyph_color), bold: row.hot, dim: false }
    };
    line.put(x, &format!(" {}", row.name), name_style)
}

/// Preserve the row's local branch ending while eliding ancestry that cannot
/// fit beside the minimum useful head. This is only used after status has
/// already yielded its space, so normal-width tree geometry is unchanged.
fn fit_rail(rail: &str, max_width: usize) -> String {
    if rail.width() <= max_width {
        return rail.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".into();
    }
    use unicode_width::UnicodeWidthChar;
    let mut used = 0usize;
    let mut tail = Vec::new();
    for c in rail.chars().rev() {
        let cw = c.width().unwrap_or(0);
        if used + cw > max_width - 1 {
            break;
        }
        used += cw;
        tail.push(c);
    }
    tail.reverse();
    format!("…{}", tail.into_iter().collect::<String>())
}

fn head_min_width(row: &Row, name_prefix: usize) -> usize {
    let name = row.name.width().min(name_prefix);
    let base = 1 + usize::from(name > 0) + name; // glyph, gap, recognizable id
    row.join
        .as_ref()
        .map(|join| seg_width(&join_candidates(join)[2]))
        .unwrap_or(0)
        + base
}

/// Lines a stacked trace row may take: title, notes and the state line
/// each get a few; past that the block ends with `…`.
const ROW_TITLE_LINES: usize = 3;

/// Lines a note block (the `⇠` notes) or a criteria block (`✓`) may take
/// at `width` columns: enough for about 320 characters, at least six, so
/// a normal ProjectLoop note or criteria line wraps in full even in a
/// 37-column pane. Only a genuinely huge field ends with `…`.
fn note_lines(width: usize) -> usize {
    (320 / width.max(1)).max(6)
}

/// The row's annotations as wrapped blocks: the `⇠` notes (extra deps and
/// the task note) and the `✓` criteria, each with its own cap.
fn chip_blocks(chips: &[Seg], width: usize) -> Vec<Vec<Seg>> {
    let (criteria, notes): (Vec<Seg>, Vec<Seg>) =
        chips.iter().cloned().partition(|Seg(s, _)| s.trim_start().starts_with('✓'));
    let mut out = Vec::new();
    for block in [notes, criteria] {
        if !block.is_empty() {
            out.extend(wrap_capped(&block, width, width, note_lines(width)));
        }
    }
    out
}
const ROW_META_LINES: usize = 4;

/// Recursive projects are structural scope nodes, not task records. Keep the
/// fold caret outside the graph; the aggregate-state node then occupies the
/// exact column from which the project's direct child rails descend.
/// When the one-line form would cut something, the row stacks instead.
fn project_line(row: &Row, w: usize, selected: bool) -> (Vec<String>, Option<(usize, usize)>) {
    let mut l = Line::new(w);
    let status_full = seg_width(&row.status);
    let status_w = status_full.min(30);
    let min_head = 4 + row.name.width().min(8); // ▾ + gap + state node + gap + useful id
    let show_status =
        status_w > 0 && w > 1 + row.rail.width() + min_head + 2 + status_w;
    let status_x = if show_status { w.saturating_sub(status_w + 1) } else { w };
    let max_rail = status_x.saturating_sub(2).saturating_sub(min_head);
    let rail = fit_rail(&row.rail, max_rail);
    let mut fits = rail == row.rail && status_full == status_w && (show_status || status_w == 0);
    let mut x = l.put(1, &rail, Style::fg(style::EDGE));
    let fold_x = x;
    x = l.put(x, &format!("{} ", row.glyph), Style::bold(row.glyph_color));
    x = l.put(
        x,
        &format!("{} ", style::state_glyph(&row.state)),
        Style::bold(style::state_color(&row.state)),
    );
    fits &= row.name.width() <= status_x.saturating_sub(x);
    x = l.put(
        x,
        &trunc(&row.name, status_x.saturating_sub(x)),
        Style::bold(style::TEXT),
    );
    if !row.title.is_empty() {
        let text = format!(" · {}", row.title);
        fits &= x + 3 < status_x && text.width() <= status_x.saturating_sub(x + 1);
    }
    if !row.title.is_empty() && x + 3 < status_x {
        x = l.put(
            x,
            &trunc(
                &format!(" · {}", row.title),
                status_x.saturating_sub(x + 1),
            ),
            Style::fg(style::TEXT),
        );
    }
    if !row.chips.is_empty() {
        fits &= x + 2 + seg_width(&row.chips) <= status_x.saturating_sub(1);
    }
    if !row.chips.is_empty() && x + 2 < status_x {
        x = seg_put(&mut l, x + 2, &row.chips, status_x.saturating_sub(1));
    }
    if show_status && x + 2 < status_x {
        l.put(
            x + 1,
            &"─".repeat(status_x.saturating_sub(x + 2)),
            Style::dim(style::RULE),
        );
    }
    fits &= !show_status || status_x > x + 1;
    if show_status && status_x > x + 1 {
        seg_put(&mut l, status_x, &row.status, w.saturating_sub(1));
    }
    if !fits && w >= 8 {
        return project_stacked(row, w, selected);
    }
    (
        vec![l.render(if selected { Some(style::SEL_BG) } else { None }, true)],
        row.fold.as_ref().map(|_| (fold_x, fold_x + 1)),
    )
}

/// A project row on several lines: caret, state node, id and title
/// wrapped under the title, then the notes and the state tally.
fn project_stacked(row: &Row, w: usize, selected: bool) -> (Vec<String>, Option<(usize, usize)>) {
    let limit = w.saturating_sub(1);
    let min_head = 4 + row.name.width().min(8);
    let rail = fit_rail(&row.rail, limit.saturating_sub(1 + min_head + 6));
    let mut l = Line::new(w);
    let mut x = l.put(1, &rail, Style::fg(style::EDGE));
    let fold_x = x;
    x = l.put(x, &format!("{} ", row.glyph), Style::bold(row.glyph_color));
    let node_x = x;
    x = l.put(
        x,
        &format!("{} ", style::state_glyph(&row.state)),
        Style::bold(style::state_color(&row.state)),
    );
    x = l.put(x, &trunc(&row.name, limit.saturating_sub(x)), Style::bold(style::TEXT));
    let indent = cap_indent(node_x + 2, node_x, w);
    let first = limit.saturating_sub(x);
    let rest = limit.saturating_sub(indent);
    let mut title_lines = Vec::new();
    if !row.title.is_empty() && first > 3 && rest > 0 {
        title_lines = wrap_capped(
            &[Seg(format!(" · {}", row.title), Style::fg(style::TEXT))],
            first,
            rest,
            ROW_TITLE_LINES,
        );
    }
    if let Some(segs) = title_lines.first() {
        seg_put(&mut l, x, segs, limit);
    }
    let stem = child_stem(row, &rail);
    let bg = if selected { Some(style::SEL_BG) } else { None };
    let mut out = vec![l.render(bg, true)];
    let mut more: Vec<Vec<Seg>> = title_lines.into_iter().skip(1).collect();
    if rest > 0 {
        if !row.chips.is_empty() {
            more.extend(chip_blocks(&row.chips, rest));
        }
        if !row.status.is_empty() {
            more.extend(wrap_capped(&row.status, rest, rest, ROW_META_LINES));
        }
    }
    for segs in &more {
        out.push(continuation_line(row, &rail, stem, &[(indent, segs, limit)], w, selected));
    }
    (out, row.fold.as_ref().map(|_| (fold_x, fold_x + 1)))
}

/// One full-grammar trace row, responsive: model/status/agent columns
/// hang off the right edge. Also returns the column span of the fold
/// chip when one was drawn, so a click on it can toggle the fold. A title,
/// note, model or agent that does not fit its column wraps inside that
/// column onto continuation lines instead of being cut.
fn full_row(row: &Row, w: usize, selected: bool) -> (Vec<String>, Option<(usize, usize)>) {
    if row.project {
        return project_line(row, w, selected);
    }
    let model_x = w.saturating_sub(44);
    let st_x = w.saturating_sub(31);
    let ag_x = w
        .saturating_sub(21)
        .max(st_x.saturating_add(seg_width(&row.status).min(13) + 1))
        .min(w.saturating_sub(1));
    let mut l = Line::new(w);
    if row.lit {
        l.put(0, "▍", Style::bold(style::ACCENT));
    }
    let rail_style = if row.dotted { Style::fg(style::GHOST) } else { Style::fg(style::EDGE) };
    let max_rail = model_x.saturating_sub(2).saturating_sub(head_min_width(row, 8));
    let rail = fit_rail(&row.rail, max_rail);
    let mut x = l.put(1, &rail, rail_style);
    if row.reentry && !rail.is_empty() {
        // the branch lead's `─` becomes ↩ — the loop lives in the rail
        l.put(x - 1, "↩", Style::bold(style::REJECTED));
    }
    x = row_head(&mut l, row, x, model_x.saturating_sub(1), false, 8);
    // the fold chip sits BEFORE the title: on a folded row the fold is
    // the fact, and a long title must never push it off the row
    let mut fold_span = None;
    if let Some(f) = &row.fold {
        let fx = x + 2;
        x = seg_put(&mut l, fx, &f.segs, model_x.saturating_sub(1));
        fold_span = Some((fx, x));
    }
    x += 2;
    let title_x = x;
    let title_room = model_x.saturating_sub(x + 1);
    let title_style = if row.dotted {
        Style::dim(style::GHOST)
    } else if row.title_dim {
        Style::plain_dim()
    } else {
        Style::fg(style::TEXT)
    };
    let text_limit = model_x.saturating_sub(1);
    let chips_fit = row.chips.is_empty()
        || title_x + row.title.width().min(title_room) + 2 + seg_width(&row.chips) <= text_limit;
    let model_room = st_x.saturating_sub(model_x + 1).max(1);
    let agent_room = w.saturating_sub(ag_x);
    let fits = row.title.width() <= title_room
        && chips_fit
        && row.model.width() <= 12
        && row.agent.width() <= agent_room;
    if fits || title_room < 4 {
        x = l.put(x, &trunc(&row.title, title_room), title_style);
        if !row.chips.is_empty() {
            x = seg_put(&mut l, x + 2, &row.chips, model_x.saturating_sub(1));
        }
        if row.milestone && x + 2 < model_x {
            l.put(
                x + 1,
                &"─".repeat(model_x.saturating_sub(x + 2)),
                Style::dim(style::ACCENT),
            );
        }
        if let Some(tag) = &row.tag {
            // selection ink stays in the title column — drop it rather than
            // run under the right-hung model/status columns
            if x + 2 + tag.width() < model_x {
                l.put(x + 2, tag, Style::bold(style::ACCENT));
            }
        }
        l.put(model_x, &trunc(&row.model, 12), Style::dim(style::MUTED));
        seg_put(&mut l, st_x, &row.status, ag_x.saturating_sub(1));
        l.put(ag_x, &trunc(&row.agent, w - ag_x), Style::dim(style::MUTED));
        return (vec![l.render(if selected { Some(style::SEL_BG) } else { None }, true)], fold_span);
    }

    // Wrapped: every column keeps its own lane, continuation lines below.
    let mut text = vec![Seg(row.title.clone(), title_style)];
    if !row.chips.is_empty() {
        text.push(Seg("  ".into(), Style::plain()));
        text.extend(row.chips.iter().cloned());
    }
    let text_lines =
        wrap_capped(&text, title_room, title_room, ROW_TITLE_LINES + 2 * note_lines(title_room));
    let model_lines = if row.model.width() <= 12 {
        vec![vec![Seg(row.model.clone(), Style::dim(style::MUTED))]]
    } else {
        wrap_capped(&[Seg(row.model.clone(), Style::dim(style::MUTED))], model_room, model_room, ROW_META_LINES)
    };
    let agent_cell = w.saturating_sub(1).saturating_sub(ag_x).max(1);
    let agent_lines = if row.agent.width() <= agent_room {
        vec![vec![Seg(row.agent.clone(), Style::dim(style::MUTED))]]
    } else {
        wrap_capped(&[Seg(row.agent.clone(), Style::dim(style::MUTED))], agent_cell, agent_cell, ROW_META_LINES)
    };
    if let Some(first) = text_lines.first() {
        x = seg_put(&mut l, title_x, first, text_limit);
    }
    if text_lines.len() == 1 {
        if row.milestone && x + 2 < model_x {
            l.put(x + 1, &"─".repeat(model_x.saturating_sub(x + 2)), Style::dim(style::ACCENT));
        }
        if let Some(tag) = &row.tag {
            if x + 2 + tag.width() < model_x {
                l.put(x + 2, tag, Style::bold(style::ACCENT));
            }
        }
    }
    let model_limit = st_x.saturating_sub(1).max(model_x + 1);
    if let Some(first) = model_lines.first() {
        seg_put(&mut l, model_x, first, model_limit);
    }
    seg_put(&mut l, st_x, &row.status, ag_x.saturating_sub(1));
    if let Some(first) = agent_lines.first() {
        seg_put(&mut l, ag_x, first, w);
    }
    let mut out = vec![l.render(if selected { Some(style::SEL_BG) } else { None }, true)];
    let stem = child_stem(row, &rail);
    let height = text_lines.len().max(model_lines.len()).max(agent_lines.len());
    let empty: Vec<Seg> = Vec::new();
    for i in 1..height {
        let t = text_lines.get(i).unwrap_or(&empty);
        let m = model_lines.get(i).unwrap_or(&empty);
        let a = agent_lines.get(i).unwrap_or(&empty);
        out.push(continuation_line(
            row,
            &rail,
            stem,
            &[
                (title_x, t.as_slice(), text_limit),
                (model_x, m.as_slice(), model_limit),
                (ag_x, a.as_slice(), w.saturating_sub(1)),
            ],
            w,
            selected,
        ));
    }
    (out, fold_span)
}

/// Narrow two-column row for the sidecar's left panel and narrow panes.
/// A row whose title, notes, status and model all fit stays on one line;
/// otherwise it stacks (see [`stacked_row`]) instead of cutting text.
fn compact_row(row: &Row, w: usize, selected: bool) -> (Vec<String>, Option<(usize, usize)>) {
    if row.project {
        return project_line(row, w, selected);
    }
    let (line, fold, fits) = compact_line(row, w, selected);
    if fits || w < 12 {
        return (vec![line], fold);
    }
    stacked_row(row, w, selected)
}

fn compact_line(row: &Row, w: usize, selected: bool) -> (String, Option<(usize, usize)>, bool) {
    // Size the right-aligned status before the join/head. Both are primary
    // signals; title/model text uses only the space that remains.
    let mut tail: Vec<(String, Style)> =
        row.status.iter().map(|Seg(s, st)| (s.clone(), *st)).collect();
    let tw = |t: &[(String, Style)]| t.iter().map(|(s, _)| s.width()).sum::<usize>();
    let status_w = seg_width(&row.status);
    if !tail.is_empty() {
        let avail = w.saturating_sub(2).min(18);
        while tail.len() > 1 && tw(&tail) > avail {
            tail.pop();
        }
        if tw(&tail) > avail {
            if let Some((s0, _)) = tail.first_mut() {
                *s0 = trunc(s0.trim(), avail);
            }
        }
    }
    let mut status_x = w.saturating_sub(tw(&tail) + 1);

    let mut l = Line::new(w);
    if row.lit {
        l.put(0, "▍", Style::bold(style::ACCENT));
    }
    let rail_style = if row.dotted { Style::fg(style::GHOST) } else { Style::fg(style::EDGE) };
    let mut rail = row.rail.clone();
    // A very deep rail can leave less room than the right-anchored status
    // assumed. The row identity and tiny N→1 join outrank a clipped status
    // word; shorten or drop the tail before it can overwrite the head.
    let tail_room = w
        .saturating_sub(2)
        .saturating_sub(1 + rail.width() + head_min_width(row, 4));
    if tw(&tail) > tail_room {
        while tail.len() > 1 && tw(&tail) > tail_room {
            tail.pop();
        }
        if tw(&tail) > tail_room {
            if tail_room < 5 {
                tail.clear();
            } else if let Some((s0, _)) = tail.first_mut() {
                *s0 = trunc(s0.trim(), tail_room);
            }
        }
        status_x = w.saturating_sub(tw(&tail) + 1);
    }
    let mut fits = tw(&tail) == status_w;
    let max_rail = status_x
        .saturating_sub(2)
        .saturating_sub(head_min_width(row, 4));
    rail = fit_rail(&rail, max_rail);
    fits &= rail == row.rail;
    let mut x = l.put(1, &rail, rail_style);
    if row.reentry && !rail.is_empty() {
        l.put(x - 1, "↩", Style::bold(style::REJECTED));
    }
    x = row_head(&mut l, row, x, status_x.saturating_sub(1), w <= 24, 4);
    // The aggregate row already says `▸ N items`; use the compact space for
    // its composition rather than repeating the hidden count.
    let mut fold_span = None;
    if let Some(f) = &row.fold {
        let fx = x + 1;
        x = seg_put(&mut l, fx, &f.segs, status_x.saturating_sub(1));
        fold_span = Some((fx, x));
        fits &= x - fx == seg_width(&f.segs);
    }
    // short title: drop the "kind: " prefix, truncate hard
    let room = status_x.saturating_sub(x + 2);
    // Relational ink is part of the graph, not decoration. When compact
    // rows have enough room, reserve a small lane for cross-project/extra
    // dependency and criteria chips instead of letting the title consume
    // every remaining cell.
    let chip_room = if row.chips.is_empty() || room < 10 {
        0
    } else {
        seg_width(&row.chips).min(18).min(room / 2)
    };
    let title_room = room.saturating_sub(chip_room + usize::from(chip_room > 0));
    let short = row.title.split_once(": ").map(|(_, t)| t).unwrap_or(&row.title);
    fits &= short.width() <= title_room && chip_room >= seg_width(&row.chips);
    let title_style = if row.dotted {
        Style::dim(style::GHOST)
    } else if row.title_dim {
        Style::plain_dim()
    } else {
        Style::fg(style::TEXT)
    };
    let mut left_end = l.put(x + 1, &trunc(short, title_room), title_style);
    if chip_room > 0 {
        left_end = seg_put(
            &mut l,
            left_end + 1,
            &row.chips,
            (left_end + 1 + chip_room).min(status_x.saturating_sub(1)),
        );
    }
    // right-anchored annotations, strictly leftover space — never at the
    // title's expense. The » gate tag (selection ink) outranks the model
    // chip; each appears only with a 2-col gap on both sides, and both
    // drop before touching the left content.
    let mut anchor = status_x;
    if let Some(tag) = &row.tag {
        let px = anchor.saturating_sub(tag.width() + 2);
        if px >= left_end + 2 {
            l.put(px, tag, Style::bold(style::ACCENT));
            anchor = px;
        } else {
            fits = false;
        }
    }
    if !row.model.is_empty() {
        let mx = anchor.saturating_sub(row.model.width() + 2);
        if mx >= left_end + 2 {
            l.put(mx, &row.model, Style::dim(style::MUTED));
            anchor = mx;
        } else {
            fits = false;
        }
    }
    if row.milestone && left_end + 2 < anchor {
        l.put(
            left_end + 1,
            &"─".repeat(anchor.saturating_sub(left_end + 2)),
            Style::dim(style::ACCENT),
        );
    }
    // right edge: the pre-sized status tail, right-aligned — the evidence
    // glyph and waits-target survive compaction (F6).
    if !tail.is_empty() {
        let mut sx = status_x;
        for (s, st) in &tail {
            sx = l.put(sx, s, *st);
        }
    }
    (l.render(if selected { Some(style::SEL_BG) } else { None }, true), fold_span, fits)
}

/// A task row on several lines, for panes too narrow for the one-line
/// grammar: glyph, id and title (wrapped under the title), then the notes
/// (`⇠ …`, `✓ …`), then `state · agent · model`. Nothing is cut until a
/// part runs out of its lines.
fn stacked_row(row: &Row, w: usize, selected: bool) -> (Vec<String>, Option<(usize, usize)>) {
    let limit = w.saturating_sub(1);
    let bg = if selected { Some(style::SEL_BG) } else { None };
    let mut l = Line::new(w);
    if row.lit {
        l.put(0, "▍", Style::bold(style::ACCENT));
    }
    let rail_style = if row.dotted { Style::fg(style::GHOST) } else { Style::fg(style::EDGE) };
    // the rail keeps the compact row's geometry; the title moves down
    // a line when the head leaves it no room
    let max_rail = limit.saturating_sub(2 + head_min_width(row, 4));
    let rail = fit_rail(&row.rail, max_rail);
    let mut x = l.put(1, &rail, rail_style);
    if row.reentry && !rail.is_empty() {
        l.put(x - 1, "↩", Style::bold(style::REJECTED));
    }
    let head_x = x;
    x = row_head(&mut l, row, x, limit, w <= 24, 4);
    let mut fold_span = None;
    if let Some(f) = &row.fold {
        let fx = x + 1;
        x = seg_put(&mut l, fx, &f.segs, limit);
        fold_span = Some((fx, x));
    }
    let title_x = x + 1;
    let indent = cap_indent(title_x, head_x + 2, w);
    let rest = limit.saturating_sub(indent).max(1);
    let title_style = if row.dotted {
        Style::dim(style::GHOST)
    } else if row.title_dim {
        Style::plain_dim()
    } else {
        Style::fg(style::TEXT)
    };
    let short = row.title.split_once(": ").map(|(_, t)| t).unwrap_or(&row.title);
    let mut more: Vec<Vec<Seg>> = Vec::new();
    if !short.is_empty() {
        let first = limit.saturating_sub(title_x);
        let title = [Seg(short.to_string(), title_style)];
        let lines = if first >= 4 {
            wrap_capped(&title, first, rest, ROW_TITLE_LINES)
        } else {
            // no room beside the id: the title starts on the next line
            std::iter::once(Vec::new())
                .chain(wrap_capped(&title, rest, rest, ROW_TITLE_LINES))
                .collect()
        };
        let mut lines = lines.into_iter();
        if let Some(segs) = lines.next() {
            seg_put(&mut l, title_x, &segs, limit);
        }
        more.extend(lines);
    }
    if !row.chips.is_empty() {
        more.extend(chip_blocks(&row.chips, rest));
    }
    let mut meta: Vec<Seg> = Vec::new();
    let sep = |meta: &mut Vec<Seg>| {
        if !meta.is_empty() {
            meta.push(Seg(" · ".into(), Style::dim(style::MUTED)));
        }
    };
    meta.extend(row.status.iter().cloned());
    if let Some(Seg(s, _)) = meta.first_mut() {
        *s = s.trim_start().to_string();
    }
    if !row.agent.is_empty() {
        sep(&mut meta);
        meta.push(Seg(row.agent.clone(), Style::dim(style::MUTED)));
    }
    if !row.model.is_empty() {
        sep(&mut meta);
        meta.push(Seg(row.model.clone(), Style::dim(style::MUTED)));
    }
    if let Some(tag) = &row.tag {
        if !meta.is_empty() {
            meta.push(Seg("  ".into(), Style::plain()));
        }
        meta.push(Seg(tag.clone(), Style::bold(style::ACCENT)));
    }
    if !meta.is_empty() {
        more.extend(wrap_capped(&meta, rest, rest, note_lines(rest)));
    }
    let stem = child_stem(row, &rail);
    let mut out = vec![l.render(bg, true)];
    for segs in &more {
        out.push(continuation_line(row, &rail, stem, &[(indent, segs, limit)], w, selected));
    }
    (out, fold_span)
}

// ── focus card ──────────────────────────────────────────────────────

/// The run document is bounded, but a single producer-controlled field can
/// still be very large. Normal focus detail wraps completely; this ceiling
/// prevents one selected value from expanding into an unbounded frame.
const MAX_FOCUS_BODY_ROWS: usize = 256;

/// Wrap terminal-safe text to visible columns, preferring word boundaries
/// and hard-wrapping only when a token itself is wider than the card.
/// Returns whether the explicit safety limit omitted a remaining tail.
fn wrap_focus_text(text: &str, width: usize, max_lines: usize) -> (Vec<String>, bool) {
    use unicode_segmentation::UnicodeSegmentation;

    let safe = style::terminal_safe(text);
    if width == 0 || max_lines == 0 {
        return (Vec::new(), !safe.is_empty());
    }
    if safe.is_empty() {
        return (vec![String::new()], false);
    }

    let mut rest = safe.as_str();
    let mut lines = Vec::new();
    while !rest.is_empty() && lines.len() < max_lines {
        let mut used = 0usize;
        let mut hard_end = 0usize;
        let mut word_break: Option<(usize, usize)> = None;
        let mut overflow = false;

        for (idx, g) in rest.grapheme_indices(true) {
            let g_width = style::cluster_width(g);
            if used + g_width > width {
                overflow = true;
                break;
            }
            used += g_width;
            hard_end = idx + g.len();
            if g.chars().next().is_some_and(char::is_whitespace) && idx > 0 {
                word_break = Some((idx, hard_end));
            }
        }

        if !overflow {
            lines.push(rest.trim_end().to_string());
            rest = "";
            break;
        }

        let (line_end, next_start) = word_break.unwrap_or_else(|| {
            if hard_end > 0 {
                (hard_end, hard_end)
            } else {
                // Defensive progress for a glyph wider than `width`. Focus
                // cards currently have at least four inner columns.
                let first_end = rest.graphemes(true).next().map(str::len).unwrap_or(0);
                (first_end, first_end)
            }
        });
        lines.push(rest[..line_end].trim_end().to_string());
        rest = rest[next_start..].trim_start();
    }

    let clipped = !rest.is_empty();
    if clipped {
        if let Some(last) = lines.last_mut() {
            *last = trunc(&format!("{last}…"), width);
        }
    }
    (lines, clipped)
}

fn focus_body_row(cw: usize, border_color: u8, text: &str, text_style: Style) -> String {
    let mut line = Line::new(cw);
    line.put(0, "│ ", Style::fg(border_color));
    line.put(2, text, text_style);
    line.put(cw.saturating_sub(2), " │", Style::fg(border_color));
    line.render(None, true)
}

fn focus_body_rows(body: Vec<(String, Style)>, cw: usize, border_color: u8) -> Vec<String> {
    let inner = cw.saturating_sub(4);
    let mut rows = Vec::new();
    let mut limited = false;

    for (text, text_style) in body {
        let remaining = MAX_FOCUS_BODY_ROWS.saturating_sub(rows.len());
        if remaining == 0 {
            limited = true;
            break;
        }
        let (wrapped, clipped) = wrap_focus_text(&text, inner, remaining);
        rows.extend(
            wrapped
                .iter()
                .map(|line| focus_body_row(cw, border_color, line, text_style)),
        );
        if clipped {
            limited = true;
            break;
        }
    }

    if limited {
        rows.push(focus_body_row(
            cw,
            border_color,
            "… additional detail omitted at safety limit",
            Style::dim(style::MUTED),
        ));
    }
    rows
}

fn find_selection<'a>(doc: &'a Doc, key: &str) -> Option<(&'a Task, Option<&'a Attempt>)> {
    if !crate::contract::valid_identity(key) {
        return None;
    }
    if doc
        .projects
        .iter()
        .any(|project| project.id.as_deref().is_some_and(|id| format!("project:{id}") == key))
    {
        return None;
    }
    let tasks = doc.tasks.as_deref()?;
    let mut found = Vec::new();
    for t in tasks {
        for a in &t.attempts {
            if a.id.as_deref() == Some(key) {
                found.push((t, Some(a)));
            }
        }
        if t.id.as_deref() == Some(key) {
            let current = if super::model::needs_current_stub(t) {
                None
            } else {
                t.attempts.iter().max_by_key(|a| a.n.unwrap_or(0))
            };
            found.push((t, current));
        }
    }
    (found.len() == 1).then(|| found[0])
}

/// Preserve the reasoning-effort suffix when a producer supplied the
/// recommended `model·effort` chip and an unusually narrow pane forces a
/// truncation. `very-long-model·max` becoming `very…·max` is more useful than
/// silently dropping the effort from the right edge.
fn compact_model_chip(model: &str, width: usize) -> String {
    let safe = style::terminal_safe(model);
    if safe.width() <= width {
        return safe;
    }
    if let Some((name, effort)) = safe.rsplit_once('·') {
        let suffix = format!("·{effort}");
        if suffix.width() + 2 <= width {
            return format!("{}{}", trunc(name, width - suffix.width()), suffix);
        }
    }
    trunc(&safe, width)
}

fn task_state<'a>(doc: &'a Doc, id: &str) -> &'a str {
    doc.tasks
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .find(|task| task.id.as_deref() == Some(id))
        .and_then(|task| task.state.as_deref())
        .unwrap_or("queued")
}

fn dependency_summary(doc: &Doc, task: &Task) -> Option<String> {
    let ids = task.inputs.as_deref().unwrap_or(&task.deps);
    if ids.is_empty() {
        return None;
    }
    let mut out = if task.kind.as_deref() == Some("gate") {
        String::from("joins ")
    } else {
        String::from("waits ")
    };
    for (index, id) in ids.iter().enumerate() {
        if index > 0 {
            out.push_str(" · ");
        }
        out.push(style::chip_mark(task_state(doc, id)));
        out.push(' ');
        out.push_str(id);
    }
    Some(out)
}

/// The one decision-relevant sentence in the compact inspector. This is a
/// semantic projection, not "the first wrapped focus-card line": attention
/// and failure reasons outrank provenance, while healthy work leads with
/// progress and queued work names what it is waiting for.
fn operational_summary(
    doc: &Doc,
    task: &Task,
    attempt: Option<&Attempt>,
    state: &str,
) -> (String, Style) {
    if matches!(state, "blocked" | "needs_answer") {
        if let Some(unblock) = task.unblock.as_deref().filter(|value| !value.is_empty()) {
            return (format!("needs {unblock}"), Style::bold(style::state_color(state)));
        }
        if let Some(reason) = attempt
            .and_then(|a| a.cause.as_ref())
            .and_then(|cause| cause.reason.as_deref())
            .filter(|value| !value.is_empty())
        {
            return (reason.to_string(), Style::bold(style::state_color(state)));
        }
    }

    if matches!(state, "failed" | "rejected" | "lost") {
        if let Some(reason) = attempt
            .and_then(|a| a.outcome.as_ref())
            .and_then(|outcome| outcome.reason.as_deref())
            .filter(|value| !value.is_empty())
        {
            return (reason.to_string(), Style::bold(style::state_color(state)));
        }
    }

    if state == "working" {
        if let Some(progress) = attempt.and_then(|a| a.progress.as_ref()) {
            let mut text = String::from("progress");
            if let (Some(done), Some(total)) = (progress.done, progress.total) {
                text.push_str(&format!(" {done}/{total}"));
            }
            if let Some(note) = progress.note.as_deref().filter(|value| !value.is_empty()) {
                text.push_str(&format!(" · {note}"));
            }
            return (text, Style::fg(style::WORKING));
        }
        if let Some(live) = attempt.and_then(|a| a.liveness.as_ref()) {
            let mut parts = Vec::new();
            if live.prompt_acknowledged == Some(false) {
                parts.push("prompt not acknowledged".to_string());
            }
            if let (Some(now), Some(last)) = (
                doc.generated_at.as_deref().and_then(parse_min),
                live.last_output_at.as_deref().and_then(parse_min),
            ) {
                parts.push(format!("last output {}m ago", (now - last).max(0)));
            }
            if live.queued_input.unwrap_or(0) > 0 {
                parts.push(format!("{} queued input", live.queued_input.unwrap_or(0)));
            }
            if !parts.is_empty() {
                return (parts.join(" · "), Style::dim(style::WORKING));
            }
        }
    }

    if state == "review" {
        return ("awaiting review".into(), Style::fg(style::REVIEW));
    }
    if matches!(state, "queued" | "waiting" | "ready" | "unassigned") {
        if let Some(summary) = dependency_summary(doc, task) {
            return (summary, Style::dim(style::MUTED));
        }
        return ("ready · no unmet dependencies".into(), Style::fg(style::DONE));
    }
    if state == "done" {
        if let Some(outcome) = attempt.and_then(|a| a.outcome.as_ref()) {
            let (glyph, color) = style::evidence(outcome.evidence.as_deref().unwrap_or("asserted"));
            let mut text = format!("{glyph} {}", outcome.evidence.as_deref().unwrap_or("asserted"));
            if let Some(receipt) = outcome.receipt.as_deref().filter(|value| !value.is_empty()) {
                text.push_str(&format!(" · {receipt}"));
            }
            return (text, Style::fg(color));
        }
    }
    if state == "canceled" {
        return ("canceled · retained as history".into(), Style::dim(style::MUTED));
    }
    if let Some(note) = task.note.as_deref().filter(|value| !value.is_empty()) {
        return (note.to_string(), Style::fg(style::TEXT));
    }
    if let Some(criteria) = task.criteria.as_deref().filter(|value| !value.is_empty()) {
        return (format!("criteria {criteria}"), Style::dim(style::DONE));
    }
    if let Some(summary) = dependency_summary(doc, task) {
        return (summary, Style::dim(style::MUTED));
    }
    ("no additional context".into(), Style::dim(style::MUTED))
}

fn compact_border(width: usize, left: &str, right: &str, rail: &str, color: u8) -> Line {
    let mut line = Line::new(width);
    if width == 0 {
        return line;
    }
    line.put(0, &rail.repeat(width), Style::fg(color));
    line.put(0, left, Style::fg(color));
    if width > 1 {
        line.put(width - 1, right, Style::fg(color));
    }
    line
}

/// Put identity and state in the panel's top rail. The state block is
/// right-anchored; identity spends only the cells left of it. Both anchors
/// are derived from width alone, so changing selections cannot move the
/// panel boundary.
fn compact_header_border(display: &str, state: &str, width: usize) -> String {
    let color = style::state_color(state);
    let mut line = compact_border(width, "╭", "╮", "─", color);
    if width < 3 {
        return line.render(None, true);
    }

    let inner_start = 1usize;
    let inner_end = width - 1; // exclusive: the right corner owns this cell
    let inner_width = inner_end - inner_start;
    let glyph = style::state_glyph(state);
    let full_status = format!(" {glyph} {} ", state.to_uppercase());
    let glyph_status = format!(" {glyph} ");
    let status = if full_status.width() + 4 <= inner_width {
        full_status
    } else if glyph_status.width() + 3 <= inner_width {
        glyph_status
    } else {
        String::new()
    };

    // One rail cell remains between the status and the top-right corner.
    let status_end = inner_end.saturating_sub(1);
    let status_x = status_end.saturating_sub(status.width()).max(inner_start);
    if !status.is_empty() {
        line.put(status_x, &status, Style::bold(color));
    }

    // Match the selected G prototype: corner, rail, identity, then rail.
    let name_x = (inner_start + 1).min(status_x);
    let name_room = status_x.saturating_sub(name_x);
    if name_room >= 3 {
        let name = trunc(display, name_room.saturating_sub(2));
        line.put(name_x, &format!(" {name} "), Style::bold(style::TEXT));
    } else if status_x > inner_start {
        line.put(
            inner_start,
            &trunc(display, status_x - inner_start),
            Style::bold(style::TEXT),
        );
    }
    line.render(None, true)
}

fn compact_body_row(text: &str, text_style: Style, border_color: u8, width: usize) -> String {
    let mut line = Line::new(width);
    if width == 0 {
        return line.render(None, true);
    }
    line.put(0, "│", Style::fg(border_color));
    if width > 1 {
        line.put(width - 1, "│", Style::fg(border_color));
    }
    if width > 4 {
        line.put(2, &trunc(text, width - 4), text_style);
    }
    line.render(None, true)
}

const COMPACT_MODEL_SLOT_WIDTH: usize = 24;
const COMPACT_MIN_ACTOR_SLOT_WIDTH: usize = 6;
const COMPACT_ELAPSED_DIGIT_BUDGET: usize = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CompactElapsed {
    minutes: i64,
    live: bool,
}

/// Content-independent footer geometry. At a given terminal width, actor,
/// elapsed-time unit, model chip, and both corners always occupy the same
/// columns no matter which graph row is selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CompactFooterLayout {
    actor_start: usize,
    actor_end: usize,
    elapsed_unit_x: Option<usize>,
    model_start: usize,
    model_end: usize,
}

impl CompactFooterLayout {
    fn for_width(width: usize) -> Self {
        let inner_start = usize::from(width > 0);
        let inner_end = width.saturating_sub(1);
        // Preserve one visible rail cell immediately before the bottom-right
        // corner. Without it a model chip's trailing space makes `╯` look
        // detached even though the row is geometrically complete.
        let model_end = inner_end.saturating_sub(1).max(inner_start);
        let usable_width = model_end.saturating_sub(inner_start);

        // Keep a useful actor prefix at tiny widths, then grow the model
        // column to its stable 24-cell width. Its left edge—not its content
        // length—is the visual anchor.
        let model_width = COMPACT_MODEL_SLOT_WIDTH.min(
            usable_width.saturating_sub(COMPACT_MIN_ACTOR_SLOT_WIDTH),
        );
        let model_start = model_end.saturating_sub(model_width);

        // The `m` is pinned to the middle column. Reserve a fixed digit lane
        // to its left and room for a live ellipsis to its right. If that
        // complete lane does not fit, omit elapsed time instead of shifting
        // it or colliding with identity.
        let candidate_unit_x = width / 2;
        let elapsed_start = candidate_unit_x
            .saturating_sub(COMPACT_ELAPSED_DIGIT_BUDGET + 1);
        let elapsed_end = candidate_unit_x.saturating_add(3);
        let elapsed_unit_x = (elapsed_start
            >= inner_start.saturating_add(COMPACT_MIN_ACTOR_SLOT_WIDTH)
            && elapsed_end <= model_start)
            .then_some(candidate_unit_x);
        let actor_end = elapsed_unit_x.map_or(model_start, |_| elapsed_start);

        Self {
            actor_start: inner_start,
            actor_end,
            elapsed_unit_x,
            model_start,
            model_end,
        }
    }
}

/// Bound pathological durations without moving the unit anchor or pretending
/// that a clipped number is exact. Normal minute counts pass through intact.
fn compact_elapsed_digits(minutes: i64, budget: usize) -> String {
    let digits = minutes.max(0).to_string();
    if digits.width() <= budget {
        return digits;
    }
    match budget {
        0 => String::new(),
        1 => "…".into(),
        n => format!(">{}", "9".repeat(n - 1)),
    }
}

fn compact_metadata_border(
    actor: &str,
    elapsed: Option<CompactElapsed>,
    model: &str,
    border_color: u8,
    width: usize,
) -> String {
    let mut line = compact_border(width, "╰", "╯", "─", border_color);
    if width < 3 {
        return line.render(None, true);
    }
    let layout = CompactFooterLayout::for_width(width);

    let actor_slot_width = layout.actor_end.saturating_sub(layout.actor_start);
    let safe_actor = style::terminal_safe(actor);
    let decorated_actor = format!(" {safe_actor} ");
    if !safe_actor.is_empty() && decorated_actor.width() < actor_slot_width {
        line.put(
            layout.actor_start + 1,
            &decorated_actor,
            Style::dim(style::MUTED),
        );
    } else if actor_slot_width > 0 {
        line.put(
            layout.actor_start,
            &trunc(&safe_actor, actor_slot_width),
            Style::dim(style::MUTED),
        );
    }

    if let (Some(elapsed), Some(unit_x)) = (elapsed, layout.elapsed_unit_x) {
        let digits = compact_elapsed_digits(elapsed.minutes, COMPACT_ELAPSED_DIGIT_BUDGET);
        let suffix = if elapsed.live { "m… " } else { "m " };
        let block = format!(" {digits}{suffix}");
        let x = unit_x.saturating_sub(digits.width() + 1);
        line.put(x, &block, Style::dim(style::MUTED));
    }

    let model_slot_width = layout.model_end.saturating_sub(layout.model_start);
    if !model.is_empty() && model_slot_width > 0 {
        let safe_model = style::terminal_safe(model);
        let decorated_budget = model_slot_width.saturating_sub(4);
        let decorated_chip = compact_model_chip(&safe_model, decorated_budget);
        let decorated_model = format!(" [{decorated_chip}] ");
        let model_block = if !decorated_chip.is_empty()
            && decorated_model.width() <= model_slot_width
            && safe_model.width() + 4 <= model_slot_width
        {
            decorated_model
        } else {
            compact_model_chip(&safe_model, model_slot_width)
        };
        line.put(
            layout.model_start,
            &model_block,
            Style::bold(style::MUTED),
        );
    }
    line.render(None, true)
}

fn compact_identity<'a>(
    task: &'a Task,
    attempt: Option<&'a Attempt>,
    now: Option<i64>,
) -> (&'a str, Option<CompactElapsed>, &'a str) {
    let actor = attempt
        .and_then(|a| a.actor.as_deref())
        .or(task.owner.as_deref())
        .unwrap_or("");
    let model = attempt.and_then(|a| a.model.as_deref()).unwrap_or("");
    let elapsed = attempt.and_then(|a| {
        let start = a.started_at.as_deref().and_then(parse_min)?;
        match (a.ended_at.as_deref().and_then(parse_min), now) {
            (Some(end), _) if end >= start => Some(CompactElapsed {
                minutes: end - start,
                live: false,
            }),
            (None, Some(current)) if current >= start => Some(CompactElapsed {
                minutes: current - start,
                live: true,
            }),
            _ => None,
        }
    });
    (actor, elapsed, model)
}

struct CompactPanel<'a> {
    display: &'a str,
    title: &'a str,
    state: &'a str,
    summary: &'a str,
    summary_style: Style,
    actor: &'a str,
    elapsed: Option<CompactElapsed>,
    model: &'a str,
}

#[cfg_attr(not(test), allow(dead_code))]
fn render_compact_panel(panel: CompactPanel<'_>, width: usize) -> Vec<String> {
    render_compact_panel_lines(panel, width, 1)
}

/// Body lines the browse inspector gives its title and its summary each,
/// from the frame width: one where a line is roomy, more in narrow panes
/// so the text wraps instead of being cut. Content never changes it.
pub(crate) fn inspector_field_lines(w: usize) -> usize {
    match w {
        64.. => 1,
        40..=63 => 2,
        _ => 3,
    }
}

/// Rows of the browse inspector at frame width `w`.
pub(crate) fn compact_inspector_rows(w: usize) -> usize {
    2 + 2 * inspector_field_lines(w)
}

/// The panel with `field_lines` body lines for the title and as many for
/// the summary (`2 + 2 * field_lines` rows, whatever the text). Text wraps
/// inside the frame; the last line of a field ends with `…` only when the
/// field runs out of lines. A short title lends its spare lines to the
/// summary.
fn render_compact_panel_lines(panel: CompactPanel<'_>, width: usize, field_lines: usize) -> Vec<String> {
    let border_color = style::state_color(panel.state);
    let mut out = vec![compact_header_border(panel.display, panel.state, width)];
    if field_lines <= 1 || width <= 6 {
        out.push(compact_body_row(panel.title, Style::fg(style::TEXT), border_color, width));
        out.push(compact_body_row(panel.summary, panel.summary_style, border_color, width));
        for _ in 1..field_lines.max(1) {
            out.push(compact_body_row("", Style::plain(), border_color, width));
            out.push(compact_body_row("", Style::plain(), border_color, width));
        }
    } else {
        let inner = width - 4;
        let total = 2 * field_lines;
        let title = wrap_segs(&[Seg(panel.title.to_string(), Style::fg(style::TEXT))], inner, inner);
        let summary = wrap_segs(&[Seg(panel.summary.to_string(), panel.summary_style)], inner, inner);
        let t = title.len().min(field_lines.max(total.saturating_sub(summary.len())).min(total - 1));
        let s = summary.len().min(total - t);
        let mut body: Vec<Vec<Seg>> = Vec::new();
        let clip = |lines: &[Vec<Seg>], n: usize| -> Vec<Vec<Seg>> {
            let mut kept = lines[..n.min(lines.len())].to_vec();
            if lines.len() > n {
                if let Some(last) = kept.pop() {
                    kept.push(ellipsize(&last, inner));
                }
            }
            kept
        };
        body.extend(clip(&title, t));
        body.extend(clip(&summary, s));
        for segs in &body {
            let mut line = Line::new(width);
            line.put(0, "│", Style::fg(border_color));
            line.put(width - 1, "│", Style::fg(border_color));
            seg_put(&mut line, 2, segs, width - 2);
            out.push(line.render(None, true));
        }
        while out.len() < 1 + total {
            out.push(compact_body_row("", Style::plain(), border_color, width));
        }
    }
    out.push(compact_metadata_border(
        panel.actor,
        panel.elapsed,
        panel.model,
        border_color,
        width,
    ));
    out
}

/// Exactly four rows at every selection and width. The fixed contract is
/// what keeps cursor movement from changing the graph viewport's geometry.
#[cfg_attr(not(test), allow(dead_code))]
pub fn compact_inspector(
    doc: &Doc,
    key: Option<&str>,
    width: usize,
    _hints: Option<&crate::herdr::Hints>,
    _messages: &[crate::message::Summary],
) -> Vec<String> {
    compact_inspector_lines(doc, key, width, 1)
}

/// [`compact_inspector`] with `field_lines` wrapped lines for the title and
/// for the summary (see [`render_compact_panel_lines`]).
pub(crate) fn compact_inspector_lines(
    doc: &Doc,
    key: Option<&str>,
    width: usize,
    field_lines: usize,
) -> Vec<String> {
    let render_compact_panel = |panel: CompactPanel<'_>, width: usize| {
        render_compact_panel_lines(panel, width, field_lines)
    };
    if width < 8 {
        return render_compact_panel(
            CompactPanel {
                display: "…",
                title: "",
                state: "queued",
                summary: "",
                summary_style: Style::plain(),
                actor: "",
                elapsed: None,
                model: "",
            },
            width,
        );
    }
    let Some(key) = key else {
        return render_compact_panel(
            CompactPanel {
                display: "nothing selected",
                title: "Select a task or project",
                state: "queued",
                summary: "j/k selects a row",
                summary_style: Style::dim(style::MUTED),
                actor: "",
                elapsed: None,
                model: "",
            },
            width,
        );
    };

    if let Some(id) = key.strip_prefix("project:") {
        let project = doc.projects.iter().find(|project| project.id.as_deref() == Some(id));
        if let Some(project) = project {
            let state = crate::model::selection_state(doc, key).unwrap_or_else(|| "queued".into());
            return render_compact_panel(
                CompactPanel {
                    display: id,
                    title: project.title.as_deref().unwrap_or("project"),
                    state: &state,
                    summary: project.note.as_deref().unwrap_or("project scope"),
                    summary_style: Style::dim(style::MUTED),
                    actor: project.owner.as_deref().unwrap_or("unassigned"),
                    elapsed: None,
                    model: "",
                },
                width,
            );
        }
    }

    let Some((task, attempt)) = find_selection(doc, key) else {
        return render_compact_panel(
            CompactPanel {
                display: "selection unavailable",
                title: "Selected row no longer exists",
                state: "blocked",
                summary: "reload or choose another row",
                summary_style: Style::dim(style::MUTED),
                actor: "",
                elapsed: None,
                model: "",
            },
            width,
        );
    };
    let state = crate::model::selection_state(doc, key).unwrap_or_else(|| "invalid".into());
    let display = attempt.and_then(|a| a.id.as_deref()).or(task.id.as_deref()).unwrap_or(key);

    let (summary, summary_style) = operational_summary(doc, task, attempt, &state);
    let (actor, elapsed, model) =
        compact_identity(task, attempt, doc.generated_at.as_deref().and_then(parse_min));
    render_compact_panel(
        CompactPanel {
            display,
            title: task.title.as_deref().unwrap_or("task"),
            state: &state,
            summary: &summary,
            summary_style,
            actor,
            elapsed,
            model,
        },
        width,
    )
}

pub fn focus_card(
    doc: &Doc,
    key: &str,
    cw: usize,
    hints: Option<&crate::herdr::Hints>,
    messages: &[crate::message::Summary],
) -> Vec<String> {
    // below ~8 cols no card grammar survives; claim the space, draw nothing
    if cw < 8 {
        return vec![paint("…", Style::dim(style::MUTED))];
    }
    if let Some(id) = key.strip_prefix("project:") {
        let mut projects = doc.projects.iter().filter(|project| {
            project.id.as_deref() == Some(id) && crate::contract::valid_identity(id)
        });
        let node_collision = doc.tasks.as_deref().unwrap_or(&[]).iter().any(|task| {
            task.id.as_deref() == Some(key)
                || task.attempts.iter().any(|attempt| attempt.id.as_deref() == Some(key))
        });
        if let (Some(project), None, false) = (projects.next(), projects.next(), node_collision) {
            let state = crate::model::selection_state(doc, key).unwrap_or_else(|| "queued".into());
            let col = style::state_color(&state);
            let label = trunc(&format!("─ project {id} "), cw.saturating_sub(2));
            let mut lines = vec![paint(
                &format!("┌{label}{}┐", "─".repeat(cw.saturating_sub(2 + label.width()))),
                Style::bold(col),
            )];
            let body = [
                (project.title.as_deref(), Style::fg(style::TEXT)),
                (project.owner.as_deref(), Style::dim(style::MUTED)),
                (project.note.as_deref(), Style::dim(style::MUTED)),
            ]
            .into_iter()
            .filter_map(|(text, text_style)| {
                text.filter(|text| !text.is_empty())
                    .map(|text| (text.to_string(), text_style))
            })
            .collect();
            lines.extend(focus_body_rows(body, cw, col));
            lines.push(paint(
                &format!("└{}┘", "─".repeat(cw.saturating_sub(2))),
                Style::fg(col),
            ));
            return lines;
        }
    }
    let Some((task, attempt)) = find_selection(doc, key) else {
        return vec![paint("  (nothing selected)", Style::dim(style::MUTED))];
    };
    let state = crate::model::selection_state(doc, key).unwrap_or_else(|| "invalid".into());
    let col = style::state_color(&state);
    let now = doc.generated_at.as_deref().and_then(parse_min);
    let mut body: Vec<(String, Style)> = Vec::new();

    body.push((task.title.clone().unwrap_or_default(), Style::fg(style::TEXT)));
    if let Some(project) = task.project.as_deref() {
        body.push((format!("project {project}"), Style::dim(style::MUTED)));
    }
    if let Some(criteria) = task.criteria.as_deref() {
        body.push((format!("criteria {criteria}"), Style::fg(style::DONE)));
    }

    // meta line
    let mut meta = Vec::new();
    if let Some(a) = attempt {
        if let Some(actor) = a.actor.as_deref() {
            meta.push(actor.to_string());
        }
        if let Some(m) = a.model.as_deref() {
            meta.push(m.to_string());
        }
        let s = a.started_at.as_deref().and_then(parse_min);
        let e = a.ended_at.as_deref().and_then(parse_min);
        match (s, e, now) {
            (Some(s), Some(e), _) if e >= s => meta.push(format!("{}m", e - s)),
            (Some(s), None, Some(n)) if n >= s => meta.push(format!("{}m…", n - s)),
            _ => {}
        }
    } else if let Some(o) = task.owner.as_deref() {
        meta.push(o.to_string());
    }
    if !meta.is_empty() {
        body.push((meta.join(" · "), Style::dim(style::MUTED)));
    }

    // liveness — the anti-silent-stall lines
    if let Some(l) = attempt.and_then(|a| a.liveness.as_ref()) {
        let mut parts = Vec::new();
        if let Some(ack) = l.prompt_acknowledged {
            parts.push(format!("prompt {}", if ack { "ack ✓" } else { "NOT ACKED" }));
        }
        if let (Some(n), Some(lo)) = (now, l.last_output_at.as_deref().and_then(parse_min)) {
            parts.push(format!("silent {}m", (n - lo).max(0)));
        }
        if let Some(q) = l.queued_input {
            if q > 0 {
                parts.push(format!("⚠ {q} queued input"));
            }
        }
        if !parts.is_empty() {
            let hotness = parts.iter().any(|p| p.contains("NOT") || p.contains('⚠'));
            body.push((
                parts.join(" · "),
                if hotness { Style::bold(style::BLOCKED) } else { Style::dim(style::WORKING) },
            ));
        }
    }
    // locator + herdr hint: where the attempt lives, and whether that pane
    // still exists (per the live link) — the dead-locator line
    if let Some(l) = attempt.and_then(|a| a.locator.as_ref()) {
        let loc = l.pane.as_deref().or(l.agent.as_deref());
        if let Some(loc) = loc {
            let kind = if l.pane.is_some() { "pane" } else { "agent" };
            match l.pane.as_deref().and_then(|p| hints.map(|h| h.pane(p))) {
                Some(Some(Some(st))) => body.push((
                    format!("{kind} {loc} · herdr: {st}"),
                    Style::dim(style::WORKING),
                )),
                Some(Some(None)) => body.push((
                    format!("{kind} {loc} · GONE"),
                    Style::bold(style::BLOCKED),
                )),
                // link down or agent-locator: name it, claim nothing
                _ => body.push((format!("{kind} {loc}"), Style::dim(style::MUTED))),
            }
        }
    }
    if let Some(p) = attempt.and_then(|a| a.progress.as_ref()) {
        let mut s = String::from("progress ");
        if let (Some(d), Some(t)) = (p.done, p.total) {
            s.push_str(&format!("{d}/{t}"));
        }
        if let Some(n) = p.note.as_deref() {
            s.push_str(&format!(" · {n}"));
        }
        body.push((s, Style::fg(style::WORKING)));
    }

    // cause chain: why does this attempt exist
    let mut chain: Vec<String> = Vec::new();
    let mut cur = attempt;
    let mut hops = 0;
    while let Some(a) = cur {
        hops += 1;
        if hops > 6 {
            break;
        }
        let Some(c) = &a.cause else { break };
        let ct = c.cause_type.as_deref().unwrap_or("");
        if ct == "initial" {
            break;
        }
        let mut line = format!("↩ {}", c.reference.as_deref().unwrap_or("?"));
        match ct {
            "sent_back" => line.push_str(&format!(
                " sent back by {}{}",
                c.by.as_deref().unwrap_or("?"),
                c.reason.as_deref().map(|r| format!(" \"{r}\"")).unwrap_or_default()
            )),
            "gate_failed" => line.push_str(" gate failed"),
            "followup" => line.push_str(&format!(
                " → follow-up{}",
                c.reason.as_deref().map(|r| format!(": {r}")).unwrap_or_default()
            )),
            other => line.push_str(&format!(" ({other})")),
        }
        chain.push(line);
        cur = c
            .reference
            .as_deref()
            .and_then(|r| {
                doc.tasks
                    .as_deref()?
                    .iter()
                    .flat_map(|t| t.attempts.iter())
                    .find(|x| x.id.as_deref() == Some(r))
            });
    }
    for line in chain {
        body.push((line, Style::fg(style::REJECTED)));
    }

    // outcome / evidence
    if let Some(o) = attempt.and_then(|a| a.outcome.as_ref()) {
        let (g, c) = style::evidence(o.evidence.as_deref().unwrap_or("asserted"));
        let mut s = format!("{g} {}", o.evidence.as_deref().unwrap_or("asserted"));
        if let Some(r) = o.receipt.as_deref() {
            s.push_str(&format!(" · {r}"));
        }
        if let Some(r) = o.reason.as_deref() {
            s.push_str(&format!(" · {r}"));
        }
        body.push((s, Style::fg(c)));
    }

    // deps with live state
    if !task.deps.is_empty() {
        let tasks = doc.tasks.as_deref().unwrap_or(&[]);
        let mut s = String::from("deps ");
        for d in &task.deps {
            let dst = tasks
                .iter()
                .find(|t| t.id.as_deref() == Some(d.as_str()))
                .and_then(|t| t.state.as_deref())
                .unwrap_or("?");
            s.push_str(&format!("{d}{} ", style::chip_mark(dst)));
        }
        body.push((s, Style::dim(style::MUTED)));
    }

    // declared futures (with rule provenance)
    if let Some(p) = &task.policy {
        for f in &p.futures {
            let cond = match (f.on.as_deref(), f.streak.unwrap_or(1)) {
                (Some("pass"), _) => "if ✓".to_string(),
                (_, _) => format!("if {}", crate::model::streak_marks(f.streak)),
            };
            let target = f
                .reference
                .clone()
                .or_else(|| f.node.as_ref().and_then(|n| n.id.clone()))
                .unwrap_or_default();
            let mut s = format!("{cond} → {target}");
            if let Some(src) = f.source.as_deref() {
                s.push_str(&format!("  ({src})"));
            }
            body.push((s, Style::dim(style::GHOST)));
        }
    }

    // provenance tail: recent events touching this task
    let tid = task.id.as_deref().unwrap_or("");
    let recent: Vec<&crate::contract::Event> = doc
        .events
        .iter()
        .filter(|e| {
            e.task.as_deref() == Some(tid)
                || e.attempt
                    .as_deref()
                    .map(|a| task.attempts.iter().any(|x| x.id.as_deref() == Some(a)))
                    .unwrap_or(false)
        })
        .collect();
    for e in recent.iter().rev().take(3).rev() {
        let at = e.at.as_deref().map(|t| t.get(11..16).unwrap_or(t)).unwrap_or("--:--");
        let what = e.detail.as_deref().or(e.event_type.as_deref()).unwrap_or("");
        body.push((format!("{at} {what}"), Style::dim(style::MUTED)));
    }

    let recent_messages: Vec<_> = messages.iter().filter(|m| m.target == tid).collect();
    for message in recent_messages.iter().skip(recent_messages.len().saturating_sub(2)) {
        let resolved = doc.events.iter().any(|e| {
            e.message_id.as_deref() == Some(message.id.as_str())
                || e.source_messages.iter().any(|id| id == &message.id)
        });
        let status = if resolved { "resolved" } else { message.status.as_str() };
        let text = message
            .text
            .chars()
            .filter_map(|c| match c {
                '\n' | '\r' => Some('↵'),
                '\t' => Some(' '),
                c if c.is_control() => None,
                c => Some(c),
            })
            .collect::<String>();
        body.push((
            format!(
                "↗ {} · {} · {} · {} · {}",
                message.id,
                status,
                message.starter,
                message.authority.label(),
                text
            ),
            if resolved { Style::dim(style::DONE) } else { Style::fg(style::ACCENT) },
        ));
    }

    // frame it
    let disp = attempt.and_then(|a| a.id.clone()).unwrap_or_else(|| tid.to_string());
    // The STATE word outlasts the attempt number and then the identity.
    let state_up = state.to_uppercase();
    let mut labels = Vec::new();
    if let Some(n) = attempt.and_then(|a| a.n) {
        labels.push(format!("─ {disp} · attempt {n} · {state_up} "));
    }
    labels.push(format!("─ {disp} · {state_up} "));
    let label = labels
        .into_iter()
        .find(|l| l.width() <= cw.saturating_sub(2))
        .unwrap_or_else(|| {
            let tail = format!(" · {state_up} ");
            let room = cw.saturating_sub(4 + tail.width());
            format!("─ {}{tail}", trunc(&disp, room.max(1)))
        });
    let mut lines = Vec::new();
    let label = trunc(&label, cw.saturating_sub(2));
    let dash_n = cw.saturating_sub(2 + label.width());
    lines.push(paint(&format!("┌{label}{}┐", "─".repeat(dash_n)), Style::bold(col)));
    lines.extend(focus_body_rows(body, cw, col));
    // The action is structural, not producer detail: keep it available even
    // when a pathological field consumes the entire safety budget.
    // A hint, like the footer keys: it shortens instead of being cut.
    let action = [
        "[m] message orchestrator  [enter] focus pane",
        "[m] message orchestrator  [enter] focus",
        "[m] message orchestrator",
        "[m] message",
    ]
    .into_iter()
    .find(|a| a.width() <= cw.saturating_sub(4))
    .unwrap_or("[m] message");
    lines.push(focus_body_row(cw, col, action, Style::fg(style::ACCENT)));
    lines.push(paint(&format!("└{}┘", "─".repeat(cw.saturating_sub(2))), Style::fg(col)));
    lines
}

fn project_breadcrumb(doc: &Doc, project_id: Option<&str>) -> String {
    let Some(mut current) = project_id else { return "run root".into() };
    let mut path = Vec::new();
    let mut seen = std::collections::HashSet::new();
    while seen.insert(current.to_string()) {
        let Some(project) = doc.projects.iter().find(|project| project.id.as_deref() == Some(current))
        else {
            path.push(current.to_string());
            break;
        };
        path.push(project.title.as_deref().or(project.id.as_deref()).unwrap_or(current).to_string());
        let Some(parent) = project.parent.as_deref() else { break };
        current = parent;
    }
    path.reverse();
    if path.is_empty() { "run root".into() } else { path.join(" / ") }
}

fn relation_row(label: &str, relations: &[(String, String)], width: usize) -> String {
    let mut line = Line::new(width);
    let content_x = if width >= 48 { 14 } else { 9.min(width.saturating_sub(1)) };
    line.put(1.min(width), label, Style::dim(style::MUTED));
    if relations.is_empty() {
        line.put(content_x, "· none", Style::dim(style::MUTED));
        return line.render(None, true);
    }

    let mut x = content_x;
    let mut shown = 0usize;
    for (id, state) in relations {
        let chip = format!("{} {id}", style::state_glyph(state));
        // Keep four cells for a truthful +N tail when more relationships do
        // not fit. A clipped identifier is worse than an explicit count.
        let reserve = if shown + 1 < relations.len() { 5 } else { 1 };
        if x + chip.width() + reserve > width {
            break;
        }
        if shown > 0 {
            x = line.put(x, "  ", Style::plain());
        }
        x = line.put(x, &style::state_glyph(state).to_string(), Style::bold(style::state_color(state)));
        x = line.put(x + 1, id, Style::fg(style::TEXT));
        shown += 1;
    }
    let hidden = relations.len().saturating_sub(shown);
    if hidden > 0 {
        let more = format!("+{hidden}");
        let more_x = x.max(width.saturating_sub(more.width() + 1));
        line.put(more_x.min(width.saturating_sub(more.width())), &more, Style::bold(style::ACCENT));
    }
    line.render(None, true)
}

fn lens_connector(count: usize, width: usize) -> String {
    let mut line = Line::new(width);
    let x = if width >= 48 { 15 } else { 10.min(width.saturating_sub(1)) };
    let mark = match count {
        0 => "·",
        1 => "│",
        _ => "╲┼╱",
    };
    line.put(x.saturating_sub(usize::from(count > 1)), mark, Style::dim(style::ACCENT));
    line.render(None, true)
}

fn selected_lens_row(key: &str, title: &str, state: &str, glyph: char, width: usize) -> String {
    let mut line = Line::new(width);
    let content_x = if width >= 48 { 14 } else { 9.min(width.saturating_sub(1)) };
    line.put(1.min(width), "focus", Style::bold(style::ACCENT));
    let mut x = line.put(content_x, &glyph.to_string(), Style::bold(style::state_color(state)));
    x = line.put(x + 1, key, Style::bold(style::state_color(state)));
    if x + 2 < width {
        line.put(x + 2, &trunc(title, width.saturating_sub(x + 3)), Style::fg(style::TEXT));
    }
    line.render(Some(style::SEL_BG), true)
}

/// A six-row causal lens for explicit detail mode. It follows declared DAG
/// relationships rather than neighboring display rows, so cross-project
/// dependencies and gate fan-in remain truthful after the full trace is
/// compressed. Direct nodes keep short labels; overflow becomes dots/counts.
fn focus_lens(doc: &Doc, scene: &Scene, key: &str, width: usize) -> (Vec<String>, usize) {
    if let Some((task, attempt)) = find_selection(doc, key) {
        let tid = task.id.as_deref().unwrap_or(key);
        let input_ids = task.inputs.as_deref().unwrap_or(&task.deps);
        let inputs = input_ids
            .iter()
            .map(|id| (id.clone(), task_state(doc, id).to_string()))
            .collect::<Vec<_>>();
        let outputs = doc
            .tasks
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter_map(|candidate| {
                let deps = candidate.inputs.as_deref().unwrap_or(&candidate.deps);
                deps.iter().any(|dependency| dependency == tid).then(|| {
                    (
                        candidate.id.clone().unwrap_or_else(|| "?".into()),
                        candidate.state.clone().unwrap_or_else(|| "queued".into()),
                    )
                })
            })
            .collect::<Vec<_>>();
        let state = crate::model::selection_state(doc, key).unwrap_or_else(|| "queued".into());
        let glyph = scene
            .rows
            .iter()
            .find(|row| row.key == key)
            .map(|row| row.glyph)
            .unwrap_or_else(|| style::state_glyph(&state));
        let display = attempt.and_then(|a| a.id.as_deref()).unwrap_or(tid);
        let scope = project_breadcrumb(doc, task.project.as_deref());
        let mut scope_line = Line::new(width);
        scope_line.put(1.min(width), "scope", Style::dim(style::MUTED));
        scope_line.put(
            if width >= 48 { 14 } else { 9.min(width.saturating_sub(1)) },
            &trunc(&scope, width.saturating_sub(if width >= 48 { 15 } else { 10 })),
            Style::bold(style::TEXT),
        );
        return (
            vec![
                scope_line.render(None, true),
                relation_row("inputs", &inputs, width),
                lens_connector(inputs.len(), width),
                selected_lens_row(display, task.title.as_deref().unwrap_or(""), &state, glyph, width),
                lens_connector(usize::from(!outputs.is_empty()), width),
                relation_row("unlocks", &outputs, width),
            ],
            3,
        );
    }

    // Projects use the same lens grammar: parent scope above, direct child
    // projects/tasks below. They have no model identity and no task action.
    if let Some(id) = key.strip_prefix("project:") {
        if let Some(project) = doc.projects.iter().find(|project| project.id.as_deref() == Some(id)) {
            let inputs = project
                .parent
                .as_deref()
                .map(|parent| {
                    let project_key = format!("project:{parent}");
                    vec![(
                        parent.to_string(),
                        crate::model::selection_state(doc, &project_key).unwrap_or_else(|| "queued".into()),
                    )]
                })
                .unwrap_or_default();
            let mut outputs = doc
                .projects
                .iter()
                .filter(|child| child.parent.as_deref() == Some(id))
                .map(|child| {
                    let child_id = child.id.as_deref().unwrap_or("?");
                    let child_key = format!("project:{child_id}");
                    (
                        child_id.to_string(),
                        crate::model::selection_state(doc, &child_key).unwrap_or_else(|| "queued".into()),
                    )
                })
                .collect::<Vec<_>>();
            outputs.extend(
                doc.tasks
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .filter(|task| task.project.as_deref() == Some(id))
                    .map(|task| {
                        (
                            task.id.clone().unwrap_or_else(|| "?".into()),
                            task.state.clone().unwrap_or_else(|| "queued".into()),
                        )
                    }),
            );
            let state = crate::model::selection_state(doc, key).unwrap_or_else(|| "queued".into());
            let scope = project_breadcrumb(doc, Some(id));
            let mut scope_line = Line::new(width);
            scope_line.put(1.min(width), "scope", Style::dim(style::MUTED));
            scope_line.put(
                if width >= 48 { 14 } else { 9.min(width.saturating_sub(1)) },
                &trunc(&scope, width.saturating_sub(if width >= 48 { 15 } else { 10 })),
                Style::bold(style::TEXT),
            );
            return (
                vec![
                    scope_line.render(None, true),
                    relation_row("parent", &inputs, width),
                    lens_connector(inputs.len(), width),
                    selected_lens_row(
                        id,
                        project.title.as_deref().unwrap_or("project"),
                        &state,
                        style::state_glyph(&state),
                        width,
                    ),
                    lens_connector(usize::from(!outputs.is_empty()), width),
                    relation_row("contains", &outputs, width),
                ],
                3,
            );
        }
    }

    (
        vec![
            paint("scope  unavailable", Style::dim(style::MUTED)),
            String::new(),
            String::new(),
            paint("focus  selection unavailable", Style::bold(style::BLOCKED)),
            String::new(),
            String::new(),
        ],
        3,
    )
}

// ── attention queue panel ───────────────────────────────────────────

/// The attention queue and, per line, the queue item it belongs to. A
/// label too long for its row wraps under itself (three lines at most).
fn queue_panel_lines(scene: &Scene, qw: usize) -> (Vec<String>, Vec<Option<usize>>) {
    let mut lines = Vec::new();
    let mut owners = Vec::new();
    let mut head = paint(" attention", Style::bold(style::ACCENT))
        + &paint(&format!("  {} need eyes", scene.queue.len()), Style::dim(style::MUTED));
    if let Some(z) = &scene.zoom {
        if z.outside > 0 {
            // a zoom narrows the queue; what it cut out stays counted
            head += &paint(&format!(" · +{} outside", z.outside), Style::bold(style::BLOCKED));
        }
    }
    lines.push(head);
    owners.push(None);
    for (i, item) in scene.queue.iter().enumerate() {
        let mut l = Line::new(qw);
        // the selection is an attempt/future key; the queue thinks in
        // tasks — compare against the normalized owner (gpt F18)
        let sel = scene.selected_task.as_deref() == Some(item.task_id.as_str());
        l.put(0, if sel { "▸" } else { " " }, Style::bold(style::ACCENT));
        let col = style::state_color(&item.state);
        let mut x = l.put(2, &style::state_glyph(&item.state).to_string(), Style::bold(col));
        x = l.put(x, &format!(" {}", item.task_id), Style::bold(col));
        let short = item.label.split_once(": ").map(|(_, t)| t).unwrap_or(&item.label);
        let room = qw.saturating_sub(x + 2 + 14);
        let label_x = x + 1;
        let rest = qw.saturating_sub(1 + label_x);
        let mut more = Vec::new();
        if short.width() <= room || room < 4 || rest < 4 {
            l.put(label_x, &trunc(short, room), Style::fg(style::TEXT));
        } else {
            let wrapped = wrap_capped(&[Seg(short.to_string(), Style::fg(style::TEXT))], room, rest, 3);
            if let Some(first) = wrapped.first() {
                seg_put(&mut l, label_x, first, label_x + room);
            }
            more.extend(wrapped.into_iter().skip(1));
        }
        let right = format!("{} {}m", item.who, item.minutes);
        let rx = qw.saturating_sub(right.width() + 1);
        l.put(rx, &right, Style::dim(style::MUTED));
        lines.push(l.render(None, true));
        owners.push(Some(i));
        for segs in &more {
            let mut c = Line::new(qw);
            seg_put(&mut c, label_x, segs, qw.saturating_sub(1));
            lines.push(c.render(None, true));
            owners.push(Some(i));
        }
    }
    if scene.queue.is_empty() {
        lines.push(paint("  (all quiet)", Style::dim(style::MUTED)));
        owners.push(None);
    }
    (lines, owners)
}

// ── team section ────────────────────────────────────────────────────

/// What the team section draws at a given height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TeamForm {
    /// Every member in record order: active ones on up to three rows
    /// (head, goal, folder · branch), the others on one.
    Full,
    /// Active members in full; the inactive ones folded into one row.
    Collapsed,
    /// The head row of the first `n` active members, then one row naming
    /// everyone not shown.
    Heads(usize),
    /// The heading alone, with its counts.
    Header,
    Hidden,
}

/// The team's height ladder: inactive members collapse first, then active
/// members keep only their head row, then only the heading is left.
pub(crate) fn team_plan(members: &[MemberView], budget: usize) -> TeamForm {
    let active: Vec<&MemberView> = members.iter().filter(|m| m.active).collect();
    let idle = members.len() - active.len();
    if members.is_empty() || budget == 0 {
        return TeamForm::Hidden;
    }
    if 1 + members.iter().map(MemberView::rows).sum::<usize>() <= budget {
        return TeamForm::Full;
    }
    if idle > 0 && 1 + active.iter().map(|m| m.rows()).sum::<usize>() + 1 <= budget {
        return TeamForm::Collapsed;
    }
    if 1 + active.len() + usize::from(idle > 0) <= budget {
        return TeamForm::Heads(active.len());
    }
    if budget >= 3 && !active.is_empty() {
        return TeamForm::Heads(budget - 2);
    }
    TeamForm::Header
}

fn team_state_style(state: &str) -> Style {
    match state {
        "working" => Style::bold(style::WORKING),
        "blocked" => Style::bold(style::BLOCKED),
        "done" => Style::fg(style::DONE),
        "unknown" => Style::fg(style::REVIEW),
        _ => Style::dim(style::MUTED),
    }
}

fn team_heading_segs(team: &TeamView) -> Vec<Seg> {
    let n = team.members.len();
    let active = team.members.iter().filter(|m| m.active).count();
    let mut segs = vec![
        Seg("team".into(), Style::bold(style::ACCENT)),
        Seg(format!("  {n} session{}", if n == 1 { "" } else { "s" }), Style::dim(style::MUTED)),
    ];
    if active > 0 {
        segs.push(Seg(format!(" · {active} active"), Style::dim(style::MUTED)));
    }
    if team.record_only {
        segs.push(Seg(" · team from record only".into(), Style::dim(style::REVIEW)));
    }
    if let Some(alerts) = &team.alerts {
        let failing = alerts.contains("failed") || alerts.contains("no orchestrator");
        let tone = if failing { Style::fg(style::BLOCKED) } else { Style::dim(style::MUTED) };
        segs.push(Seg(format!(" · {alerts}"), tone));
    }
    segs
}

fn team_heading(team: &TeamView, w: usize) -> String {
    let limit = w.saturating_sub(1);
    let mut l = Line::new(w);
    seg_put(&mut l, 1, &team_heading_segs(team), limit);
    l.render(None, false)
}

/// `role  agent  STATE  work flag`. The flag keeps its cells: the work text
/// is cut first. Nothing is written into the terminal's final cell.
fn team_head(m: &MemberView, w: usize) -> String {
    let limit = w.saturating_sub(1);
    let mut l = Line::new(w);
    // The flag and the STATE word outrank the agent name and then the role.
    let flag_w = m.flag.map_or(0, |f| f.width() + 2);
    let mut lead = team_head_lead(m);
    if m.flag.is_some() && 1 + seg_width(&lead) + flag_w > limit {
        let state = m.state.to_uppercase();
        // the role keeps a recognizable prefix; past that the flag's words
        // are shortened, never its ⚠
        let room = limit
            .saturating_sub(1 + flag_w + 2 + state.width())
            .max(m.role.width().min(6));
        lead = vec![
            Seg(trunc(&m.role, room.max(1)), Style::bold(style::TEXT)),
            Seg("  ".into(), Style::plain()),
            Seg(state, team_state_style(m.state)),
        ];
    }
    let mut x = seg_put(&mut l, 1, &lead, limit);
    let reserve = m.flag.map_or(0, |f| f.width() + 1);
    let room = limit.saturating_sub(x + 2 + reserve);
    let mut gap = 2;
    if !m.work.is_empty() && room >= 2 {
        let work_style = if m.active { Style::fg(style::TEXT) } else { Style::dim(style::MUTED) };
        x = l.put(x + 2, &trunc(&m.work, room), work_style);
        gap = 1;
    }
    if let Some(flag) = m.flag {
        seg_put(&mut l, x + gap, &[Seg(flag.into(), Style::bold(style::REVIEW))], limit);
    }
    l.render(None, false)
}

/// `role  agent  STATE`: the part of the head row before the work text.
fn team_head_lead(m: &MemberView) -> Vec<Seg> {
    let mut segs = vec![Seg(m.role.clone(), Style::bold(style::TEXT))];
    if !m.agent.is_empty() {
        segs.push(Seg("  ".into(), Style::plain()));
        segs.push(Seg(m.agent.clone(), Style::dim(style::MUTED)));
    }
    segs.push(Seg("  ".into(), Style::plain()));
    segs.push(Seg(m.state.to_uppercase(), team_state_style(m.state)));
    segs
}

/// Lines one team field (head, goal, place, heading) may wrap to.
const TEAM_FIELD_LINES: usize = 4;

/// The head row wrapped: the work text continues under itself (or under
/// the role in a narrow pane) and the ⚠ flag follows it. When the field
/// runs out of lines the one-line form, which always keeps the flag,
/// is used instead.
fn team_head_wrapped(m: &MemberView, w: usize) -> Vec<String> {
    let lead = team_head_lead(m);
    let mut segs = lead.clone();
    let work_x = 1 + seg_width(&lead) + 2;
    let mut gap = "  ";
    if !m.work.is_empty() {
        let work_style = if m.active { Style::fg(style::TEXT) } else { Style::dim(style::MUTED) };
        segs.push(Seg("  ".into(), Style::plain()));
        segs.push(Seg(m.work.clone(), work_style));
        gap = " ";
    }
    if let Some(flag) = m.flag {
        segs.push(Seg(gap.into(), Style::plain()));
        segs.push(Seg(flag.into(), Style::bold(style::REVIEW)));
    }
    let limit = w.saturating_sub(1);
    let indent = cap_indent(work_x, 3, w);
    let lines = wrap_segs(&segs, limit.saturating_sub(1), limit.saturating_sub(indent));
    if limit < 8 || lines.len() > TEAM_FIELD_LINES {
        return vec![team_head(m, w)];
    }
    draw_wrapped(&lines, 1, indent, w, limit)
}

fn team_detail(label: Option<&str>, text: &str, w: usize) -> String {
    let limit = w.saturating_sub(1);
    let mut l = Line::new(w);
    seg_put(&mut l, 5, &team_detail_segs(label, text), limit);
    l.render(None, false)
}

fn team_detail_segs(label: Option<&str>, text: &str) -> Vec<Seg> {
    let mut segs = Vec::new();
    if let Some(label) = label {
        segs.push(Seg(label.into(), Style::dim(style::MUTED)));
    }
    segs.push(Seg(text.into(), Style::dim(style::MUTED)));
    segs
}

/// `Goal: …` or `folder · branch`, wrapped under its own text.
fn team_detail_wrapped(label: Option<&str>, text: &str, w: usize) -> Vec<String> {
    let indent = 5 + label.map_or(0, |l| l.width());
    text_block(&team_detail_segs(label, text), 5, indent, w, TEAM_FIELD_LINES)
}

/// A member with every field wrapped instead of cut.
fn team_member_wrapped(m: &MemberView, w: usize) -> Vec<String> {
    let mut out = team_head_wrapped(m, w);
    if m.active {
        if let Some(goal) = &m.goal {
            out.extend(team_detail_wrapped(Some("Goal: "), goal, w));
        }
        if let Some(place) = &m.place {
            out.extend(team_detail_wrapped(None, place, w));
        }
    }
    out
}

fn team_rest(hidden: &[&MemberView], word: &str, w: usize) -> String {
    let limit = w.saturating_sub(1);
    let mut l = Line::new(w);
    let roles = hidden.iter().map(|m| m.role.as_str()).collect::<Vec<_>>().join(", ");
    seg_put(
        &mut l,
        1,
        &[Seg(format!("+{} {word}: {roles}", hidden.len()), Style::dim(style::MUTED))],
        limit,
    );
    l.render(None, false)
}

/// The team section, at most `budget` rows. Wrapped forms come first:
/// every member wrapped → active members wrapped and the inactive ones on
/// one line each → active members wrapped and the inactive ones folded
/// into one row. When none fits, the one-line ladder of [`team_plan`]
/// takes over (its rows cut long text with `…`).
pub(crate) fn team_section(team: &TeamView, w: usize, budget: usize) -> Vec<String> {
    if team.members.is_empty() || budget == 0 {
        return Vec::new();
    }
    let active: Vec<&MemberView> = team.members.iter().filter(|m| m.active).collect();
    let idle: Vec<&MemberView> = team.members.iter().filter(|m| !m.active).collect();
    let heading = text_block(&team_heading_segs(team), 1, 7, w, TEAM_FIELD_LINES);
    if w >= 12 {
        let wrapped: Vec<Vec<String>> = team.members.iter().map(|m| team_member_wrapped(m, w)).collect();
        let mut candidates: Vec<Vec<String>> = Vec::new();
        let mut all = heading.clone();
        all.extend(wrapped.iter().flatten().cloned());
        candidates.push(all);
        if !idle.is_empty() {
            let mut one_idle = heading.clone();
            let mut folded = heading.clone();
            for (m, lines) in team.members.iter().zip(&wrapped) {
                if m.active {
                    one_idle.extend(lines.iter().cloned());
                    folded.extend(lines.iter().cloned());
                } else {
                    one_idle.push(team_head(m, w));
                }
            }
            folded.push(team_rest(&idle, "idle", w));
            candidates.push(one_idle);
            candidates.push(folded);
        }
        if let Some(fit) = candidates.into_iter().find(|c| c.len() <= budget) {
            return fit;
        }
    }
    // The one-line ladder decides who is shown; then, within the budget,
    // fields are wrapped back in order of importance: the heading, active
    // members' head rows (their flags), their goal and place, then the
    // inactive members.
    let form = team_plan(&team.members, budget);
    if form == TeamForm::Hidden {
        return Vec::new();
    }
    // (one-line form, wrapped form, priority) in drawing order
    let mut parts: Vec<(Vec<String>, Vec<String>, u8)> =
        vec![(vec![team_heading(team, w)], heading, 0)];
    let member_parts = |m: &MemberView, parts: &mut Vec<(Vec<String>, Vec<String>, u8)>| {
        parts.push((vec![team_head(m, w)], team_head_wrapped(m, w), if m.active { 1 } else { 3 }));
        if m.active {
            if let Some(goal) = &m.goal {
                parts.push((
                    vec![team_detail(Some("Goal: "), goal, w)],
                    team_detail_wrapped(Some("Goal: "), goal, w),
                    2,
                ));
            }
            if let Some(place) = &m.place {
                parts.push((vec![team_detail(None, place, w)], team_detail_wrapped(None, place, w), 2));
            }
        }
    };
    match form {
        TeamForm::Full => {
            for m in &team.members {
                member_parts(m, &mut parts);
            }
        }
        TeamForm::Collapsed => {
            for m in &active {
                member_parts(m, &mut parts);
            }
            let rest = vec![team_rest(&idle, "idle", w)];
            parts.push((rest.clone(), rest, 9));
        }
        TeamForm::Heads(shown) => {
            for m in active.iter().take(shown) {
                parts.push((vec![team_head(m, w)], team_head_wrapped(m, w), 1));
            }
            let hidden: Vec<&MemberView> = team
                .members
                .iter()
                .filter(|m| !active.iter().take(shown).any(|a| std::ptr::eq(*a, *m)))
                .collect();
            if !hidden.is_empty() {
                let word = if shown == active.len() { "idle" } else { "more" };
                let rest = vec![team_rest(&hidden, word, w)];
                parts.push((rest.clone(), rest, 9));
            }
        }
        TeamForm::Header | TeamForm::Hidden => {}
    }
    let mut total: usize = parts.iter().map(|(one, _, _)| one.len()).sum();
    let mut wrapped = vec![false; parts.len()];
    for prio in [0u8, 1, 2, 3] {
        for (i, (one, full, p)) in parts.iter().enumerate() {
            let grow = full.len().saturating_sub(one.len());
            if *p == prio && total + grow <= budget {
                wrapped[i] = true;
                total += grow;
            }
        }
    }
    parts
        .into_iter()
        .zip(wrapped)
        .flat_map(|((one, full, _), wrap)| if wrap { full } else { one })
        .collect()
}

// ── frame composition ───────────────────────────────────────────────

pub struct FrameInput<'a> {
    pub doc: &'a Doc,
    pub scene: &'a Scene,
    pub selected: Option<&'a str>,
    pub banner: Option<String>,
    pub flash: Option<String>,
    pub stale_min: Option<i64>,
    pub watching: bool,
    /// herdr liveness hints (M2); `None` outside herdr or in snapshots.
    pub herdr: Option<&'a crate::herdr::Hints>,
    /// The footer's Herdr indicator: `None` draws none, `Some(true)` a
    /// live read (socket link or CLI poll), `Some(false)` neither.
    pub herdr_link: Option<bool>,
    /// Contextual message-composer prompt.
    pub prompt: Option<String>,
    /// Append-only operator-message state reconstructed once per reload.
    pub messages: &'a [crate::message::Summary],
}

/// The logical frame can serve three consumers without conflating their
/// geometry: snapshots keep the complete card, ordinary interaction gets a
/// stable four-row inspector, and explicit details get a causal lens plus
/// the complete card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectorMode {
    Full,
    Compact,
    Focus,
}

/// What a left-click on a frame region means. The renderer owns the
/// layout, so it is the only thing that can say which screen cells
/// belong to which row — the view just replays these against (x, y).
#[derive(Clone)]
pub enum HitTarget {
    /// select this trace row (row key)
    Row(String),
    /// jump to this task's latest attempt (attention-queue item)
    Task(String),
    /// toggle this row's fold open (the ▸ chip)
    Fold(String),
    /// Open the contextual orchestrator-message composer.
    Message,
    /// Expand the compact inspector into focus-plus-context detail mode.
    Details,
}

#[derive(Clone)]
pub struct Hit {
    pub line: usize,
    pub x0: usize,
    pub x1: usize,
    pub target: HitTarget,
}

/// A composed frame plus the output line carrying the selection, so the
/// interactive viewport can keep it on screen (scroll-follow).
pub struct Frame {
    pub lines: Vec<String>,
    pub sel_line: Option<usize>,
    /// End (exclusive) of the selected row's lines: a wrapped row takes
    /// several, and the viewport keeps all of them on screen.
    pub sel_end: Option<usize>,
    /// First line of each trace row, in row order (empty in focus mode),
    /// and the end of the last row's lines: page moves count rows.
    pub row_starts: Vec<usize>,
    pub row_end: usize,
    /// End of the run header (title, banner, summary band and spacer) at
    /// the top of the graph region. The interactive view pins these rows
    /// while the graph rows under them scroll; 0 when no band is drawn.
    pub header_end: usize,
    /// End of the independently scrollable graph region. Selection
    /// details live after this boundary so the interactive view can dock
    /// them instead of pretending the whole screen is one long document.
    pub graph_end: usize,
    /// End of the detail dock and start of the fixed footer. Together with
    /// `graph_end`, this makes the frame's vertical regions explicit:
    /// graph | team | selected-item detail | footer.
    pub detail_end: usize,
    /// End of the cockpit's team section, which docks between the graph
    /// and the detail dock (`graph_end` when there is none).
    pub team_end: usize,
    /// Clickable regions of this frame (mouse support).
    pub hits: Vec<Hit>,
}

/// What the summary band's phase part draws at a given height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PhaseRows {
    /// One line per phase: `N. STATE  title — description`.
    Lines,
    /// All phases on one line: `phases 1 COMPLETE · 2 CURRENT · …`.
    Compact,
    Hidden,
}

/// The band's height ladder: how many purpose lines and which phase form
/// fit in `budget` rows. Descriptive text goes first, then the band, and
/// the graph keeps its rows: all purpose lines + phase lines → one purpose
/// line + phase lines → phase lines → one purpose line + compact phases →
/// compact phases → nothing. (Phase descriptions sit inline, so they cost
/// columns, not rows; the width ladder in `phase_line` drops them first.)
pub(crate) fn band_plan(purpose: usize, phases: usize, budget: usize) -> (usize, PhaseRows) {
    let lines = if phases > 0 { PhaseRows::Lines } else { PhaseRows::Hidden };
    let mut options = vec![(purpose, lines), (purpose.min(1), lines), (0, lines)];
    if phases > 0 {
        options.push((purpose.min(1), PhaseRows::Compact));
        options.push((0, PhaseRows::Compact));
    }
    options
        .into_iter()
        .find(|&(p, form)| {
            let rows = match form {
                PhaseRows::Lines => phases,
                PhaseRows::Compact => 1,
                PhaseRows::Hidden => 0,
            };
            p + rows <= budget
        })
        .unwrap_or((0, PhaseRows::Hidden))
}

fn phase_color(p: &PhaseSummary) -> u8 {
    match p.state {
        PhaseState::Complete => style::DONE,
        PhaseState::Retired | PhaseState::Empty => style::MUTED,
        PhaseState::Waiting => style::QUEUED,
        // An alarm inside the phase keeps its own colour (a blocked phase
        // reads red); otherwise CURRENT is the working hue.
        PhaseState::Current if p.hot => style::state_color(p.signal),
        PhaseState::Current => style::WORKING,
    }
}

fn phase_label_style(p: &PhaseSummary) -> Style {
    if p.state == PhaseState::Current {
        Style::bold(phase_color(p))
    } else {
        Style::dim(phase_color(p))
    }
}

/// One phase on one row. Width ladder: number, state and title first; a
/// WAITING phase then names its prerequisites (`after 1, 2`); the
/// description comes last and is dropped when fewer than a few cells remain.
/// Nothing is written into the terminal's final cell.
fn phase_line(p: &PhaseSummary, number_w: usize, w: usize) -> String {
    let limit = w.saturating_sub(1);
    let mut l = Line::new(w);
    let head = [
        Seg(format!("{:>number_w$}. ", p.number), Style::dim(style::MUTED)),
        Seg(format!("{:<8}  ", p.state.label()), phase_label_style(p)),
        Seg(p.title.clone(), Style::fg(style::TEXT)),
    ];
    let mut x = seg_put(&mut l, 1, &head, limit);
    if p.state == PhaseState::Waiting && !p.after.is_empty() {
        let after = p.after.iter().map(usize::to_string).collect::<Vec<_>>().join(", ");
        x = seg_put(&mut l, x, &[Seg(format!(" · after {after}"), Style::dim(style::ACCENT))], limit);
    }
    if let Some(d) = &p.description {
        if x + 3 + 4 <= limit {
            seg_put(
                &mut l,
                x,
                &[Seg(" — ".into(), Style::dim(style::MUTED)), Seg(d.clone(), Style::dim(style::MUTED))],
                limit,
            );
        }
    }
    l.render(None, false)
}

/// Every phase on one row, for panes too short for one line per phase.
fn phase_compact(phases: &[PhaseSummary], w: usize) -> String {
    let limit = w.saturating_sub(1);
    let mut l = Line::new(w);
    let mut segs = vec![Seg("phases ".into(), Style::dim(style::MUTED))];
    for (i, p) in phases.iter().enumerate() {
        if i > 0 {
            segs.push(Seg(" · ".into(), Style::dim(style::MUTED)));
        }
        segs.push(Seg(format!("{} {}", p.number, p.state.label()), phase_label_style(p)));
    }
    seg_put(&mut l, 1, &segs, limit);
    l.render(None, false)
}

/// Rows the summary band draws for `scene` at width `w` within
/// `scene.band_rows`.
pub(crate) fn band_height(scene: &Scene, w: usize) -> usize {
    summary_band(scene, w).len()
}

/// A phase with every word: the line wraps under the phase title.
fn phase_segs(p: &PhaseSummary, number_w: usize) -> Vec<Seg> {
    let mut segs = vec![
        Seg(format!("{:>number_w$}. ", p.number), Style::dim(style::MUTED)),
        Seg(format!("{:<8}  ", p.state.label()), phase_label_style(p)),
        Seg(p.title.clone(), Style::fg(style::TEXT)),
    ];
    if p.state == PhaseState::Waiting && !p.after.is_empty() {
        let after = p.after.iter().map(usize::to_string).collect::<Vec<_>>().join(", ");
        segs.push(Seg(format!(" · after {after}"), Style::dim(style::ACCENT)));
    }
    if let Some(d) = &p.description {
        segs.push(Seg(" — ".into(), Style::dim(style::MUTED)));
        segs.push(Seg(d.clone(), Style::dim(style::MUTED)));
    }
    segs
}

/// Lines one band item may wrap to before it ends with `…`.
const BAND_ITEM_LINES: usize = 6;

/// The summary band under the run title: `run.purpose` and the phases,
/// bounded by `scene.band_rows`. Empty for records without the
/// descriptive fields, so their frames are unchanged.
///
/// Height ladder: everything wrapped → the CURRENT phases wrapped and the
/// others on one line → the first purpose line wrapped with them → it with
/// every phase on one line; then the one-line ladder of [`band_plan`]. A
/// line is cut with `…` only on the rungs that keep it to one row.
fn summary_band(scene: &Scene, w: usize) -> Vec<String> {
    let budget = scene.band_rows.unwrap_or(usize::MAX);
    let limit = w.saturating_sub(1);
    let number_w = scene.phase_summary.len().to_string().len();
    let one_purpose = |text: &String| {
        let mut l = Line::new(w);
        l.put(1, &trunc(text, limit.saturating_sub(1)), Style::fg(style::TEXT));
        l.render(None, false)
    };
    if limit >= 8 {
        let purpose_full: Vec<Vec<String>> = scene
            .purpose
            .iter()
            .map(|text| text_block(&[Seg(text.clone(), Style::fg(style::TEXT))], 1, 1, w, BAND_ITEM_LINES))
            .collect();
        let title_x = 1 + number_w + 2 + 10;
        let phase_full: Vec<Vec<String>> = scene
            .phase_summary
            .iter()
            .map(|p| text_block(&phase_segs(p, number_w), 1, title_x, w, BAND_ITEM_LINES))
            .collect();
        let phase_one: Vec<String> =
            scene.phase_summary.iter().map(|p| phase_line(p, number_w, w)).collect();
        let current_full = || -> Vec<String> {
            scene
                .phase_summary
                .iter()
                .enumerate()
                .flat_map(|(i, p)| {
                    if p.state == PhaseState::Current {
                        phase_full[i].clone()
                    } else {
                        vec![phase_one[i].clone()]
                    }
                })
                .collect()
        };
        let all_full: Vec<String> = phase_full.iter().flatten().cloned().collect();
        let purpose_all: Vec<String> = purpose_full.iter().flatten().cloned().collect();
        let purpose_first: Vec<String> = purpose_full.first().cloned().unwrap_or_default();
        let candidates = [
            (purpose_all.clone(), all_full),
            (purpose_all, current_full()),
            (purpose_first.clone(), current_full()),
            (purpose_first, phase_one),
        ];
        for (purpose, phases) in candidates {
            if purpose.len() + phases.len() <= budget {
                let mut out = purpose;
                out.extend(phases);
                return out;
            }
        }
    }
    let (purpose_n, form) = band_plan(scene.purpose.len(), scene.phase_summary.len(), budget);
    let mut out: Vec<String> = scene.purpose.iter().take(purpose_n).map(one_purpose).collect();
    match form {
        PhaseRows::Lines => {
            out.extend(scene.phase_summary.iter().map(|p| phase_line(p, number_w, w)));
        }
        PhaseRows::Compact => out.push(phase_compact(&scene.phase_summary, w)),
        PhaseRows::Hidden => {}
    }
    out
}

/// The run header's two parts: the title (with the zoom breadcrumb) and
/// the meta line (with the data age).
fn header_segs(scene: &Scene, stale_min: Option<i64>) -> (Vec<Seg>, Vec<Seg>) {
    let mut title = vec![Seg(scene.run_title.clone(), Style::bold(style::TEXT))];
    if let Some(z) = &scene.zoom {
        // the breadcrumb keeps a zoomed view from passing as the whole
        // run — and names what attention the zoom cropped out
        title.push(Seg(" ".into(), Style::plain()));
        title.push(Seg(format!("▸ {}", z.root), Style::bold(style::ACCENT)));
        if z.outside > 0 {
            title.push(Seg("  ".into(), Style::plain()));
            title.push(Seg(format!("+{} need eyes outside", z.outside), Style::bold(style::BLOCKED)));
        }
    }
    let mut meta = Vec::new();
    if !scene.run_meta.is_empty() {
        meta.push(Seg(scene.run_meta.clone(), Style::dim(style::MUTED)));
    }
    if let Some(s) = stale_min {
        if s >= 3 {
            if !meta.is_empty() {
                meta.push(Seg("   ".into(), Style::plain()));
            }
            meta.push(Seg(format!("⚠ data {s}m old"), Style::bold(style::REVIEW)));
        }
    }
    (title, meta)
}

/// Lines the run title, the run meta and the banner may each wrap to.
const HEADER_LINES: usize = 3;
const BANNER_LINES: usize = 5;

/// The run header: on one line when it fits (exactly as before); else the
/// title wraps on its own lines and the meta (counts such as `blk` and
/// `rework`) on its own, each with its own cap.
pub(crate) fn header_lines(scene: &Scene, stale_min: Option<i64>, w: usize) -> Vec<String> {
    let (title, meta) = header_segs(scene, stale_min);
    let mut all = title.clone();
    if !meta.is_empty() {
        all.push(Seg("   ".into(), Style::plain()));
        all.extend(meta.iter().cloned());
    }
    let width = w.saturating_sub(2);
    if width < 8 || wrap_segs(&all, width, width).len() == 1 {
        return text_block(&all, 1, 1, w, HEADER_LINES);
    }
    let mut out = text_block(&title, 1, 1, w, HEADER_LINES);
    if !meta.is_empty() {
        out.extend(text_block(&meta, 1, 1, w, HEADER_LINES));
    }
    out
}

pub(crate) fn banner_lines(banner: &str, w: usize) -> Vec<String> {
    text_block(&[Seg(format!("⚠ {banner}"), Style::bold(style::BLOCKED))], 1, 3, w, BANNER_LINES)
}

/// The sidecar's right column: the attention queue's 48 columns, wider
/// with the pane when a team panel shares it (goals and paths need room).
fn sidecar_width(scene: &Scene, w: usize) -> usize {
    if scene.team.is_some() {
        QUEUE_W.max(w / 3)
    } else {
        QUEUE_W
    }
}

pub fn compose(input: &FrameInput, w: usize) -> Frame {
    compose_with_inspector(input, w, InspectorMode::Full)
}

pub fn compose_with_inspector(input: &FrameInput, w: usize, inspector: InspectorMode) -> Frame {
    let scene = input.scene;
    let sel_row = input
        .selected
        .and_then(|s| scene.rows.iter().position(|r| r.key == s));
    let mut sel_line: Option<usize> = None;
    let mut sel_end: Option<usize> = None;
    let mut row_starts: Vec<usize> = Vec::new();
    let mut row_end = 0usize;
    let mut out = Vec::new();

    // header — title/meta across the full width, wrapped when long
    out.extend(header_lines(scene, input.stale_min, w));
    if let Some(b) = &input.banner {
        // banners carry file paths and error text of any length; wrap them
        // inside the frame (never into the terminal's own wrap, F18)
        out.extend(banner_lines(b, w));
    }
    // summary band: purpose + phases, before the graph's first row so
    // hits and the selection line stay relative to the rows below
    let band = summary_band(scene, w);
    let banded = !band.is_empty();
    out.extend(band);
    out.push(String::new()); // spacer
    // Only a drawn band pins the header: runs without one (or with it
    // hidden) scroll their title away as before.
    let header_end = if banded { out.len() } else { 0 };

    let sel = input.selected;
    let mut hits: Vec<Hit> = Vec::new();
    if inspector == InspectorMode::Focus {
        let base = out.len();
        let (lens, selected) = focus_lens(input.doc, scene, sel.unwrap_or(""), w);
        sel_line = Some(base + selected);
        sel_end = Some(base + selected + 1);
        out.extend(lens);
    } else if w >= FOLD_WIDTH {
        // sidecar: trace left · compact attention queue right. Selection
        // detail is deliberately not part of this fixed-width rail: it is
        // docked across the full frame after the graph in both layouts.
        let right_w = sidecar_width(scene, w);
        let left_w = w - right_w - 2;
        let (mut right, queue_owner) = queue_panel_lines(scene, right_w);
        // The team panel stacks under the queue and scrolls with it.
        if let Some(team) = &scene.team {
            let lines = team_section(team, right_w, scene.team_rows.unwrap_or(usize::MAX));
            if !lines.is_empty() {
                right.push(String::new());
                right.extend(lines);
            }
        }
        let base = out.len();
        let mut left: Vec<String> = Vec::new();
        for (i, r) in scene.rows.iter().enumerate() {
            let (lines, fold_span) = if left_w >= 96 {
                full_row(r, left_w, sel == Some(r.key.as_str()))
            } else {
                compact_row(r, left_w, sel == Some(r.key.as_str()))
            };
            let start = base + left.len();
            row_starts.push(start);
            row_end = start + lines.len();
            if sel_row == Some(i) {
                sel_line = Some(start);
                sel_end = Some(start + lines.len());
            }
            // the fold chip's hit is narrower than the row's and must win:
            // click resolution takes the first match, so it goes in first
            if let Some((x0, x1)) = fold_span {
                if x1 > x0 {
                    hits.push(Hit { line: start, x0, x1, target: HitTarget::Fold(r.key.clone()) });
                }
            }
            if r.selectable {
                for line in start..start + lines.len() {
                    hits.push(Hit { line, x0: 0, x1: left_w, target: HitTarget::Row(r.key.clone()) });
                }
            }
            left.extend(lines);
        }
        let rows_n = left.len().max(right.len());
        // queue panel: one header line, then each item's lines
        for (line, owner) in queue_owner.iter().enumerate() {
            if let Some(item) = owner.and_then(|i| scene.queue.get(i)) {
                hits.push(Hit {
                    line: base + line,
                    x0: left_w + 2,
                    x1: w,
                    target: HitTarget::Task(item.task_id.clone()),
                });
            }
        }
        for i in 0..rows_n {
            let l = left
                .get(i)
                .cloned()
                .unwrap_or_else(|| Line::new(left_w).render(None, true));
            let r = right.get(i).cloned().unwrap_or_default();
            out.push(format!("{l}  {r}"));
        }
    } else {
        // cockpit: full-width trace; below ~96 cols the full column layout
        // self-destructs, so rows go compact (and stack when they must)
        for (i, r) in scene.rows.iter().enumerate() {
            let (lines, fold_span) = if w >= 96 {
                full_row(r, w, sel == Some(r.key.as_str()))
            } else {
                compact_row(r, w, sel == Some(r.key.as_str()))
            };
            let start = out.len();
            row_starts.push(start);
            row_end = start + lines.len();
            if sel_row == Some(i) {
                sel_line = Some(start);
                sel_end = Some(start + lines.len());
            }
            if let Some((x0, x1)) = fold_span {
                if x1 > x0 {
                    hits.push(Hit { line: start, x0, x1, target: HitTarget::Fold(r.key.clone()) });
                }
            }
            if r.selectable {
                for line in start..start + lines.len() {
                    hits.push(Hit { line, x0: 0, x1: w, target: HitTarget::Row(r.key.clone()) });
                }
            }
            out.extend(lines);
        }
    }

    // Browse mode has a fixed inspector height for the pane width;
    // selection content can never renegotiate the graph viewport.
    // Full/focus modes retain complete wrapped detail for snapshots and
    // explicit drill-down respectively.
    let graph_end = out.len();
    // Cockpit: the team section docks between the graph and the detail
    // dock. Focus mode gives the screen to the selected item instead.
    if inspector != InspectorMode::Focus && w < FOLD_WIDTH {
        if let Some(team) = &scene.team {
            out.extend(team_section(team, w, scene.team_rows.unwrap_or(usize::MAX)));
        }
    }
    let team_end = out.len();
    let card_w = w.saturating_sub(1);
    if inspector == InspectorMode::Compact {
        let detail_start = out.len();
        out.extend(compact_inspector_lines(
            input.doc,
            sel,
            card_w,
            inspector_field_lines(w),
        ));
        for line in detail_start..out.len() {
            hits.push(Hit { line, x0: 0, x1: card_w, target: HitTarget::Details });
        }
    } else if let Some(k) = sel {
        if inspector == InspectorMode::Full {
            out.push(String::new());
        }
        // Never write the card into the terminal's final auto-wrap cell.
        // Ghostty and Herdr both correctly treat that cell as a wrap trigger,
        // which made the right border disappear at otherwise valid widths.
        let card = focus_card(input.doc, k, card_w, input.herdr, input.messages);
        let card_start = out.len();
        if let Some(i) = card.iter().position(|line| line.contains("[m] message")) {
            hits.push(Hit {
                line: card_start + i,
                x0: 0,
                x1: card_w,
                target: HitTarget::Message,
            });
        }
        out.extend(card);
    } else if w < FOLD_WIDTH && inspector == InspectorMode::Full {
        // Preserve the cockpit's breathing room when nothing is selected.
        out.push(String::new());
    }
    let detail_end = out.len();

    // The compact inspector's metadata row is already a bottom border. Do
    // not stack a second horizontal rule directly beneath it; full/focus
    // cards retain the traditional footer separator.
    if inspector != InspectorMode::Compact {
        out.push(paint(&format!(" {}", "─".repeat(w.saturating_sub(2))), Style::dim(style::RULE)));
    }
    if let Some(p) = &input.prompt {
        // The confirm gate's whole point is that the human inspects the
        // EXACT argv — so the prompt wraps across as many lines as it
        // needs; clipping could hide a trailing argument.
        use unicode_segmentation::UnicodeSegmentation;
        let avail = w.saturating_sub(2).max(8);
        let mut chunks = Vec::new();
        for logical in p.split('\n') {
            let mut chunk = String::new();
            let mut cw = 0usize;
            for g in logical.graphemes(true) {
                let gw = style::text_width(&style::terminal_safe(g));
                if cw + gw > avail && !chunk.is_empty() {
                    chunks.push(std::mem::take(&mut chunk));
                    cw = 0;
                }
                chunk.push_str(g);
                cw += gw;
            }
            if !chunk.is_empty() || logical.is_empty() {
                chunks.push(chunk);
            }
        }
        for c in chunks {
            let mut l = Line::new(w);
            l.put(1, &c, Style::bold(style::ACCENT));
            out.push(l.render(None, false));
        }
    }
    out.extend(footer_lines(
        &Footer {
            focus: inspector == InspectorMode::Focus,
            watching: input.watching,
            flash: input.flash.as_deref(),
            herdr: input.herdr_link,
        },
        w,
    ));
    Frame { lines: out, sel_line, sel_end, row_starts, row_end, header_end, graph_end, team_end, detail_end, hits }
}

/// What the key footer shows besides the key legend.
pub(crate) struct Footer<'a> {
    /// The focus view's legend instead of the browse view's.
    pub focus: bool,
    pub watching: bool,
    pub flash: Option<&'a str>,
    /// The Herdr indicator: see [`FrameInput::herdr_link`].
    pub herdr: Option<bool>,
}

/// The key footer: one line while the legend, `⟳ watching`, the flash
/// and the Herdr indicator fit on it (the full legend, else the shorter
/// one), otherwise the shorter legend wrapped onto more lines. Nothing in
/// it is cut. The view budgets its rows from this same function.
pub(crate) fn footer_lines(f: &Footer<'_>, w: usize) -> Vec<String> {
    let herdr = f.herdr.map(|on| {
        if on {
            ("⟂ herdr", Style::dim(style::WORKING))
        } else {
            ("⟂ herdr off", Style::dim(style::MUTED))
        }
    });
    // curated, not complete — `?` holds the full list
    let (full, mid) = if f.focus {
        (
            "j/k scroll · ctrl-u/d page · d/esc close · enter focus · m message · ? help · q quit",
            "j/k scroll · d/esc close · enter · m message · ? · q",
        )
    } else {
        (
            "j/k move · ←/→ fold/zoom · d details · tab queue · enter focus · m message · f open · ? help · q quit",
            "j/k · ←/→ · d details · tab · enter · m message · f · ? · q",
        )
    };
    for keys in [full, mid] {
        if let Some(line) = footer_one_line(f, keys, herdr, w) {
            return vec![line];
        }
    }
    footer_wrapped(f, mid, herdr, w)
}

/// The footer on one line, or `None` when something on it would be cut.
fn footer_one_line(f: &Footer<'_>, keys: &str, herdr: Option<(&str, Style)>, w: usize) -> Option<String> {
    let mut l = Line::new(w);
    // Link health is the one disclosure that must survive a narrow
    // pane: reserve it right-aligned BEFORE the key legend claims the
    // row, and fit the legend into what remains.
    let mut avail = w.saturating_sub(1);
    if let Some((txt, st)) = herdr {
        let tw = txt.width();
        if w > tw + 2 {
            l.put(w - tw - 1, txt, st);
            avail = w - tw - 3;
        }
    }
    if keys.width() >= avail {
        return None;
    }
    let mut x = l.put(1, keys, Style::dim(style::MUTED)) + 2;
    if f.watching {
        if x + 10 > avail {
            return None;
        }
        x = l.put(x, "⟳ watching", Style::dim(style::WORKING));
    }
    if let Some(flash) = f.flash {
        if x + 2 + style::text_width(&style::terminal_safe(flash)) > avail {
            return None;
        }
        seg_put(&mut l, x + 2, &[Seg(flash.to_string(), Style::bold(style::ACCENT))], avail);
    }
    Some(l.render(None, false))
}

/// Lay `units` (separator, text) out greedily on lines of `width`
/// columns; a unit is never split. The lines and the last one's width.
fn pack_units(units: &[(&str, Seg)], width: usize) -> (Vec<Vec<Seg>>, usize) {
    let mut lines: Vec<Vec<Seg>> = Vec::new();
    let mut cur: Vec<Seg> = Vec::new();
    let mut cur_w = 0usize;
    for (sep, seg) in units {
        let sw = seg_width(std::slice::from_ref(seg));
        if !cur.is_empty() && cur_w + sep.width() + sw > width {
            lines.push(std::mem::take(&mut cur));
            cur_w = 0;
        }
        if !cur.is_empty() {
            cur.push(Seg(sep.to_string(), seg.1));
            cur_w += sep.width();
        }
        cur_w += sw;
        cur.push(seg.clone());
    }
    lines.push(cur);
    (lines, cur_w)
}

/// The footer wrapped: legend entries never split and spread evenly over
/// as few lines as hold them, `⟳ watching` after them, the flash
/// word-wrapped after that, and the Herdr indicator right-aligned on the
/// last line (or a line of its own).
fn footer_wrapped(f: &Footer<'_>, keys: &str, herdr: Option<(&str, Style)>, w: usize) -> Vec<String> {
    let limit = w.saturating_sub(1);
    let width = limit.saturating_sub(1).max(1);
    let muted = Style::dim(style::MUTED);
    let mut units: Vec<(&str, Seg)> = keys.split(" · ").map(|item| (" · ", Seg(item.to_string(), muted))).collect();
    if f.watching {
        units.push(("  ", Seg("⟳ watching".to_string(), Style::dim(style::WORKING))));
    }
    // the narrowest lines that still need no more of them than `width` does
    let rows = pack_units(&units, width).0.len();
    let even = (1..width).find(|&t| pack_units(&units, t).0.len() <= rows).unwrap_or(width);
    let (mut lines, mut cur_w) = pack_units(&units, even);
    let mut cur = lines.pop().unwrap_or_default();
    if let Some(flash) = f.flash {
        let seg = Seg(flash.to_string(), Style::bold(style::ACCENT));
        let first_word = style::text_width(style::terminal_safe(flash).split(' ').next().unwrap_or(""));
        let room = width.saturating_sub(cur_w + 2);
        let first = if cur.is_empty() {
            width
        } else if first_word <= room {
            room
        } else {
            lines.push(std::mem::take(&mut cur));
            cur_w = 0;
            width
        };
        let mut wrapped = wrap_segs(&[seg], first, width).into_iter();
        if let Some(head) = wrapped.next() {
            if !cur.is_empty() {
                cur.push(Seg("  ".to_string(), Style::plain()));
                cur_w += 2;
            }
            cur_w += seg_width(&head);
            cur.extend(head);
        }
        for line in wrapped {
            lines.push(std::mem::take(&mut cur));
            cur_w = seg_width(&line);
            cur = line;
        }
    }
    lines.push(cur);
    let mut out: Vec<Line> = lines
        .iter()
        .map(|segs| {
            let mut l = Line::new(w);
            seg_put(&mut l, 1, segs, limit);
            l
        })
        .collect();
    if let Some((txt, st)) = herdr {
        let tw = txt.width();
        if w > tw + 2 {
            if cur_w + tw + 4 > w {
                out.push(Line::new(w));
            }
            if let Some(l) = out.last_mut() {
                l.put(w - tw - 1, txt, st);
            }
        }
    }
    out.iter().map(|l| l.render(None, false)).collect()
}

pub fn help_lines() -> Vec<String> {
    let rows = [
        ("j / k", "move the cursor through the trace"),
        ("→ / l", "zoom the trace to the selected branch (a folded row opens first)"),
        ("← / h", "fold the branch · on a folded or leaf row, jump to its parent"),
        ("z", "fold every settled branch — the trace shows what still needs you · again unfolds"),
        ("g / G", "top · bottom of the trace"),
        ("ctrl-d / ctrl-u", "half a screen down · up"),
        ("d", "open selection details with a causal neighborhood lens · d/esc closes"),
        ("tab", "cycle attention (blocked → review/questions → working)"),
        ("enter", "focus the selected attempt's herdr pane (zoom-cycle)"),
        ("m", "message the orchestrator · Tab picks a starter · text stays editable"),
        ("ctrl-t in message", "toggle explicit authority: return to me ↔ may decide + continue"),
        ("f", "open another run file (type to filter · recent files first)"),
        ("/", "find a row by id, title, or agent · n/N cycle the matches"),
        ("y", "copy the selected row id to the clipboard"),
        ("r", "reload the run file now"),
        ("p", "hide or show the run purpose and phase band under the title (also in details)"),
        ("t", "hide or show the team (role, agent, live state, work, goal, branch)"),
        ("mouse", "click selects · click inspector opens details · wheel moves/scrolls detail"),
        ("drag", "select text · copied to the clipboard when you let go"),
        ("?", "toggle this help"),
        ("q / esc", "quit (esc backs out of help, details, and zoom first)"),
    ];
    let mut out = vec![paint(" keys", Style::bold(style::ACCENT))];
    for (k, v) in rows {
        out.push(format!("   {}  {}", paint(&format!("{k:15}"), Style::fg(style::TEXT)), paint(v, Style::dim(style::MUTED))));
    }
    out.push(String::new());
    out.push(paint(
        " grammar: ● done ◎ working/join ◈ review/question ■ blocked ○ queued ✗ failed × canceled ↩ re-entry ⟲ loop-stub » forward-ref",
        Style::dim(style::MUTED),
    ));
    out.push(paint(
        " evidence: ◆ verified ◇ reported ≈ heuristic ! asserted — dotted rows are futures, not facts",
        Style::dim(style::MUTED),
    ));
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model;

    fn sample() -> Doc {
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/samples/run.json"
        ))
        .expect("sample run file");
        serde_json::from_str(&raw).expect("sample parses")
    }

    fn frame(doc: &Doc, w: usize) -> (Frame, model::Scene) {
        let scene = model::build(doc, None, None, None, &model::ViewOpts::default());
        let f = compose(
            &FrameInput {
                doc,
                scene: &scene,
                selected: None,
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
        );
        let scene = model::build(doc, None, None, None, &model::ViewOpts::default());
        (f, scene)
    }

    #[test]
    fn project_state_nodes_connect_to_all_content_rails() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "project-rails"},
            "projects": [
                {"id": "ROOT", "title": "Root"},
                {"id": "CHILD", "title": "Child", "parent": "ROOT"}
            ],
            "tasks": [
                {"id": "ROOT-TASK", "title": "root task", "kind": "impl",
                 "project": "ROOT", "owner": "dev", "state": "queued",
                 "deps": [], "attempts": []},
                {"id": "CHILD-TASK", "title": "child task", "kind": "impl",
                 "project": "CHILD", "owner": "dev", "state": "queued",
                 "deps": [], "attempts": []},
                {"id": "ROOT-GATE", "title": "root milestone", "kind": "gate",
                 "project": "ROOT", "owner": "lead", "state": "queued",
                 "deps": ["ROOT-TASK", "CHILD-TASK"], "attempts": []}
            ]
        }))
        .unwrap();
        let scene = model::build(&doc, None, None, None, &model::ViewOpts::default());
        let plain = |key: &str, width: usize| {
            let row = scene.rows.iter().find(|row| row.key == key).unwrap();
            crate::select::plain(&compact_row(row, width, false).0[0])
        };

        for width in [20, 78] {
            let root = plain("project:ROOT", width);
            let root_task = plain("ROOT-TASK", width);
            let child = plain("project:CHILD", width);
            let child_task = plain("CHILD-TASK", width);
            let gate = plain("ROOT-GATE", width);
            assert!(root.contains("▾ ○ ROOT"), "width={width}: {root:?}");
            assert!(child.contains("▾ ○ CHILD"), "width={width}: {child:?}");

            let column = |line: &str, mark: char| {
                line.chars().position(|c| c == mark).unwrap()
            };
            assert_eq!(
                column(&root, '○'),
                column(&root_task, '├'),
                "width={width}: a later milestone must keep the root rail open"
            );
            assert_eq!(
                column(&root, '○'),
                column(&child, '▾'),
                "width={width}: a child project's fold control stays on the parent rail"
            );
            assert_eq!(
                column(&root, '○'),
                column(&child_task, '│'),
                "width={width}: the parent continuation survives the nested project"
            );
            assert_eq!(
                column(&child, '○'),
                column(&child_task, '╰'),
                "width={width}: nested scope node must feed its task rail"
            );
            assert_eq!(
                column(&root, '○'),
                column(&gate, '╰'),
                "width={width}: the final milestone closes the root rail"
            );
        }
    }

    #[test]
    fn hits_cover_rows_and_queue_in_both_layouts() {
        let doc = sample();
        for w in [150usize, 72] {
            let (f, scene) = frame(&doc, w);
            // a wrapped row is clickable on each of its lines
            let rows = f
                .hits
                .iter()
                .filter_map(|h| match &h.target {
                    HitTarget::Row(k) => Some(k.clone()),
                    _ => None,
                })
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            assert_eq!(
                rows,
                scene.rows.iter().filter(|r| r.selectable).count(),
                "w={w}: every selectable row has hits"
            );
            // a wrapped queue label is clickable on each of its lines
            let queue = f
                .hits
                .iter()
                .filter_map(|h| match &h.target {
                    HitTarget::Task(t) => Some(t.clone()),
                    _ => None,
                })
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            let expect_queue = if w >= FOLD_WIDTH { scene.queue.len() } else { 0 };
            assert_eq!(queue, expect_queue, "w={w}: queue hits only in the sidecar");
            for h in &f.hits {
                assert!(h.line < f.lines.len(), "w={w}: hit line in frame");
                assert!(h.x0 < h.x1 && h.x1 <= w, "w={w}: hit span sane");
            }
        }
    }

    #[test]
    fn full_rows_keep_derived_operator_signals_legible() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "signals"},
            "tasks": [
                {"id": "U", "title": "unowned", "kind": "impl", "state": "queued", "deps": [], "attempts": []},
                {"id": "Q", "title": "choice", "kind": "question", "owner": "operator", "state": "queued", "deps": [], "attempts": []}
            ]
        }))
        .unwrap();
        let scene = model::build(&doc, None, None, None, &model::ViewOpts::default());
        for (key, signal) in [("U", "unassigned"), ("Q", "needs answer")] {
            let row = scene.rows.iter().find(|row| row.key == key).unwrap();
            let rendered = full_row(row, 99, false).0.join("
");
            assert!(rendered.contains(signal), "{signal:?} was truncated: {rendered:?}");
        }
    }

    #[test]
    fn queued_retry_focuses_the_current_task_stub() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "retry"},
            "tasks": [{
                "id": "R", "title": "retry", "kind": "impl", "owner": "dev",
                "state": "queued", "deps": [], "attempts": [
                    {"id": "R·a1", "n": 1, "state": "failed"}
                ]
            }]
        }))
        .unwrap();
        let card = focus_card(&doc, "R", 48, None, &[]).join("\n");
        assert!(card.contains("R · READY"), "{card}");
        assert!(!card.contains("attempt 1 · FAILED"), "{card}");
    }

    #[test]
    fn focus_cards_share_derived_signals_and_projects_have_no_task_action() {
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "focus"},
            "projects": [{"id": "P", "title": "Core", "owner": "lead"}],
            "tasks": [
                {"id": "D", "title": "done", "kind": "impl", "project": "P",
                 "state": "done", "deps": [], "attempts": []},
                {"id": "R", "title": "ready", "kind": "impl", "project": "P",
                 "owner": "dev", "state": "queued", "deps": ["D"], "attempts": []},
                {"id": "W", "title": "waiting", "kind": "impl", "project": "P",
                 "owner": "dev", "state": "queued", "deps": ["R"], "attempts": []},
                {"id": "Q", "title": "question", "kind": "question", "project": "P",
                 "owner": "operator", "state": "queued", "deps": ["D"], "attempts": []}
            ]
        }))
        .unwrap();

        for (key, signal) in [("R", "READY"), ("W", "WAITING"), ("Q", "NEEDS_ANSWER")] {
            let card = focus_card(&doc, key, 48, None, &[]).join("\n");
            assert!(card.contains(signal), "{key}: {card}");
        }
        let project = focus_card(&doc, "project:P", 48, None, &[]).join("\n");
        assert!(project.contains("project P") && project.contains("Core"), "{project}");
        assert!(!project.contains("[m] message"), "projects are not task action targets: {project}");
    }

    #[test]
    fn selected_focus_card_exposes_a_message_hit_in_both_layouts() {
        let doc = sample();
        for w in [150usize, 72] {
            let initial = model::build(&doc, None, None, None, &model::ViewOpts::default());
            let selected = initial
                .rows
                .iter()
                .find(|r| r.selectable)
                .unwrap()
                .key
                .clone();
            let scene = model::build(
                &doc,
                Some(&selected),
                None,
                None,
                &model::ViewOpts::default(),
            );
            let frame = compose(
                &FrameInput {
                    doc: &doc,
                    scene: &scene,
                    selected: Some(&selected),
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
            );
            assert!(
                frame.hits.iter().any(|h| matches!(h.target, HitTarget::Message)),
                "w={w}: focus-card message action must be clickable"
            );
        }
    }

    #[test]
    fn selected_details_dock_full_width_below_the_graph_at_every_breakpoint() {
        let criteria = format!("{}CRITERIA-TAIL", "criterion-word ".repeat(20));
        let receipt = format!("{}RECEIPT-TAIL", "receipt-word ".repeat(20));
        let event = format!("{}EVENT-TAIL", "event-word ".repeat(20));
        let project_note = format!("{}PROJECT-TAIL", "project-word ".repeat(20));
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "detail-dock"},
            "generated_at": "2026-08-21T04:00:00Z",
            "projects": [{
                "id": "P", "title": "project", "note": project_note
            }],
            "tasks": [{
                "id": "LONG", "title": "selected task", "kind": "impl",
                "project": "P", "owner": "dev", "state": "done", "deps": [],
                "criteria": criteria,
                "attempts": [{
                    "id": "LONG·a1", "n": 1, "state": "done", "actor": "dev",
                    "started_at": "2026-08-21T03:55:00Z",
                    "ended_at": "2026-08-21T04:00:00Z",
                    "outcome": {"result": "done", "evidence": "verified", "receipt": receipt}
                }]
            }],
            "events": [{
                "at": "2026-08-21T04:00:00Z", "type": "note",
                "task": "LONG", "detail": event
            }]
        }))
        .unwrap();

        for w in [170usize, 120, 72, 20] {
            let scene = model::build(
                &doc,
                Some("LONG·a1"),
                None,
                None,
                &model::ViewOpts::default(),
            );
            let frame = compose(
                &FrameInput {
                    doc: &doc,
                    scene: &scene,
                    selected: Some("LONG·a1"),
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
            );
            let plain: Vec<String> = frame
                .lines
                .iter()
                .map(|line| crate::select::plain(line))
                .collect();
            let row_line = frame
                .hits
                .iter()
                .find_map(|hit| match &hit.target {
                    HitTarget::Row(key) if key == "LONG·a1" => Some(hit.line),
                    _ => None,
                })
                .expect("selected row hit");
            let card_start = plain
                .iter()
                .position(|line| line.contains("─ LONG·a1 ·"))
                .expect("focus-card heading");
            let card_end = plain[card_start..]
                .iter()
                .position(|line| line.ends_with('┘'))
                .map(|offset| card_start + offset)
                .expect("focus-card footer");
            let card = plain[card_start..=card_end].join("\n");

            assert!(card_start > row_line, "w={w}: detail must follow the graph");
            assert_eq!(frame.sel_line, Some(row_line), "w={w}: row remains the selection anchor");
            assert_eq!(
                card_start,
                frame.graph_end + 1,
                "w={w}: the detail dock starts after its breathing row"
            );
            assert_eq!(
                frame.detail_end,
                card_end + 1,
                "w={w}: the footer must not leak into the detail region"
            );
            assert!(plain[card_start].ends_with('┐'), "w={w}: right border must be present");
            for line in &plain[card_start..=card_end] {
                assert_eq!(
                    line.width(),
                    w - 1,
                    "w={w}: card reserves exactly the terminal auto-wrap cell: {line:?}"
                );
            }
            for tail in ["CRITERIA-TAIL", "RECEIPT-TAIL", "EVENT-TAIL"] {
                assert!(card.contains(tail), "w={w}: wrapped card lost {tail}:\n{card}");
            }
            assert!(
                !plain[..card_start].iter().any(|line| line.contains("[m] message")),
                "w={w}: focus content must not remain in the sidecar"
            );
            let message_hit = frame
                .hits
                .iter()
                .find(|hit| matches!(hit.target, HitTarget::Message))
                .expect("message action hit");
            assert!(message_hit.line > card_start, "w={w}: message action belongs to card");
            assert_eq!((message_hit.x0, message_hit.x1), (0, w - 1));
        }

        let project = focus_card(&doc, "project:P", 19, None, &[])
            .iter()
            .map(|line| crate::select::plain(line))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(project.contains("PROJECT-TAIL"), "project note must wrap completely:\n{project}");
    }

    fn inspector_doc() -> Doc {
        serde_json::from_value(serde_json::json!({
            "dagr": 3,
            "run": {"id": "inspector", "title": "Inspector"},
            "generated_at": "2026-08-21T10:30:00Z",
            "projects": [
                {"id": "APP", "title": "Application"},
                {"id": "API", "title": "API stream", "parent": "APP"}
            ],
            "tasks": [
                {"id": "PLAN", "title": "plan the API", "kind": "plan", "project": "API",
                 "state": "done", "deps": [], "attempts": [{
                    "id": "PLAN·a1", "n": 1, "state": "done", "actor": "planner",
                    "model": "sol5.6·xhigh", "started_at": "2026-08-21T09:00:00Z",
                    "ended_at": "2026-08-21T09:10:00Z",
                    "outcome": {"result": "done", "evidence": "verified", "receipt": "plan.md"}
                 }]},
                {"id": "BUILD", "title": "build the API", "kind": "impl", "project": "API",
                 "owner": "api-dev", "state": "working", "deps": ["PLAN"], "attempts": [{
                    "id": "BUILD·a1", "n": 1, "state": "working", "actor": "api-dev",
                    "model": "sol5.6·max", "started_at": "2026-08-21T10:00:00Z",
                    "progress": {"done": 3, "total": 7, "note": "handlers"}
                 }]},
                {"id": "TEST", "title": "test the API", "kind": "test", "project": "API",
                 "state": "queued", "deps": ["BUILD"], "attempts": []},
                {"id": "SHIP", "title": "ship from another scope", "kind": "ship",
                 "state": "queued", "deps": ["BUILD"], "attempts": []}
            ],
            "events": []
        }))
        .unwrap()
    }

    #[test]
    fn compact_inspector_is_a_fixed_panel_and_reserves_model_effort_without_collision() {
        let doc = inspector_doc();
        let escaped = compact_model_chip("sol\x1b·max", 11);
        assert!(escaped.width() <= 11);
        assert!(escaped.ends_with("·max"));
        for width in [72usize, 20] {
            let rendered = compact_inspector(&doc, Some("BUILD·a1"), width, None, &[]);
            let lines = rendered
                .iter()
                .map(|line| crate::select::plain(line))
                .collect::<Vec<_>>();
            assert_eq!(lines.len(), 4);
            assert!(lines[0].starts_with('╭') && lines[0].ends_with('╮'));
            assert!(lines[1].starts_with('│') && lines[1].ends_with('│'));
            assert!(lines[2].starts_with('│') && lines[2].ends_with('│'));
            assert!(lines[3].starts_with('╰') && lines[3].ends_with('╯'));
            let working_color = format!("\x1b[38;5;{}m", style::WORKING);
            assert!(rendered[0].contains(&format!("{working_color}╭")));
            assert!(rendered[0].contains(&format!("{working_color}─╮")));
            assert!(rendered[3].contains(&format!("{working_color}╰")));
            let final_border = &rendered[3]
                [rendered[3].rfind(&working_color).expect("final border color")
                    + working_color.len()..];
            assert!(
                final_border.starts_with('─') && final_border.contains("╯\x1b[0m"),
                "width={width}: {final_border:?}"
            );
            assert!(
                lines[0].contains(if width >= 32 { "BUILD" } else { "BU" }),
                "identity belongs in the top rail: {:?}",
                lines[0]
            );
            assert!(!lines[0].contains("build the API"), "task content stays below the rail");
            assert!(lines[1].contains("build the API"));
            if width >= 32 {
                assert!(lines[0].contains("WORKING"));
            } else {
                assert!(
                    lines[0].contains('◎'),
                    "the state glyph survives narrow mode"
                );
            }
            assert!(lines[2].contains("progress 3/7"));
            if width >= 32 {
                assert!(lines[2].contains("handlers"));
            }
            assert!(
                lines[3].contains(if width >= 32 { "api-dev" } else { "api-" }),
                "width={width}: actor identity missing: {:?}",
                lines[3]
            );
            assert!(
                lines[3].contains("sol5.6·max"),
                "width={width}: model+effort must survive intact: {:?}",
                lines[3]
            );
            if width >= 32 {
                assert!(lines[3].contains("[sol5.6·max]"));
            }
            assert!(
                lines[3].find("api-").unwrap() < lines[3].find("sol5.6·max").unwrap(),
                "width={width}: independently anchored fields collided: {:?}",
                lines[3]
            );
            assert!(lines.iter().all(|line| line.width() == width));
        }

        let scene = model::build(
            &doc,
            Some("BUILD·a1"),
            None,
            None,
            &model::ViewOpts::default(),
        );
        let frame = compose_with_inspector(
            &FrameInput {
                doc: &doc,
                scene: &scene,
                selected: Some("BUILD·a1"),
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
            InspectorMode::Compact,
        );
        assert_eq!(frame.detail_end - frame.graph_end, 4);
        assert_eq!(
            frame
                .hits
                .iter()
                .filter(|hit| matches!(hit.target, HitTarget::Details))
                .count(),
            4,
            "the whole compact inspector is a drill-down target"
        );
    }

    fn column_of(text: &str, needle: &str) -> usize {
        let byte = text.find(needle).unwrap_or_else(|| panic!("missing {needle:?} in {text:?}"));
        text[..byte].width()
    }

    #[test]
    fn compact_footer_pins_time_unit_model_slot_and_right_corner() {
        let width = 78;
        let short = crate::select::plain(&compact_metadata_border(
            "dev",
            Some(CompactElapsed { minutes: 10, live: false }),
            "o3·max",
            style::WORKING,
            width,
        ));
        let long = crate::select::plain(&compact_metadata_border(
            "a-much-longer-actor-name",
            Some(CompactElapsed { minutes: 1000, live: false }),
            "claude-fable-5·xhigh",
            style::WORKING,
            width,
        ));
        let live = crate::select::plain(&compact_metadata_border(
            "someone-else",
            Some(CompactElapsed { minutes: 1000, live: true }),
            "gpt-5.6-sol·max",
            style::WORKING,
            width,
        ));
        let layout = CompactFooterLayout::for_width(width);
        assert_eq!(column_of(&short, "10m") + 2, layout.elapsed_unit_x.unwrap());
        assert_eq!(column_of(&long, "1000m") + 4, layout.elapsed_unit_x.unwrap());
        assert_eq!(column_of(&live, "1000m") + 4, layout.elapsed_unit_x.unwrap());
        assert_eq!(column_of(&short, "10m"), column_of(&long, "1000m") + 2);

        // The opening bracket is one cell into the fixed model lane because
        // the chip carries a leading breathing space. Content length only
        // consumes rail to the right; it cannot move the component itself.
        let model_x = layout.model_start + 1;
        assert_eq!(column_of(&short, "[o3·max]"), model_x);
        assert_eq!(column_of(&long, "[claude-fable-5·xhigh]"), model_x);
        assert_eq!(column_of(&live, "[gpt-5.6-sol·max]"), model_x);

        for footer in [&short, &long, &live] {
            assert_eq!(footer.width(), width);
            assert!(footer.starts_with('╰'));
            assert!(footer.ends_with("─╯"), "the corner must stay connected: {footer}");
            assert_eq!(column_of(footer, "╯"), width - 1);
        }
    }

    #[test]
    fn compact_panel_geometry_survives_every_width_state_and_untrusted_label() {
        for state in [
            "done",
            "working",
            "waiting",
            "blocked",
            "review",
            "failed",
            "canceled",
            "needs_answer",
        ] {
            for width in 0usize..=160 {
                let lines = render_compact_panel(
                    CompactPanel {
                        display: "wide界-name\x1b[31m",
                        title: "title with a wide 界 glyph and\nnewline",
                        state,
                        summary: "summary\twith terminal-active text",
                        summary_style: Style::fg(style::TEXT),
                        actor: "operator界",
                        elapsed: Some(CompactElapsed { minutes: i64::MAX, live: true }),
                        model: "claude-fable-5·xhigh",
                    },
                    width,
                );
                assert_eq!(lines.len(), 4);
                let plain = lines.iter().map(|line| crate::select::plain(line)).collect::<Vec<_>>();
                assert!(plain.iter().all(|line| line.width() == width), "state={state} width={width}: {plain:?}");
                assert!(plain.iter().all(|line| !line.contains('\x1b')));
                if width >= 2 {
                    assert!(plain[0].starts_with('╭') && plain[0].ends_with('╮'));
                    assert!(plain[1].starts_with('│') && plain[1].ends_with('│'));
                    assert!(plain[2].starts_with('│') && plain[2].ends_with('│'));
                    assert!(plain[3].starts_with('╰') && plain[3].ends_with('╯'));
                }
                if width >= 60 {
                    assert_eq!(column_of(&plain[3], "m"), width / 2);
                    assert_eq!(column_of(&plain[3], "[claude-fable-5·xhigh]"), width - 25);
                    assert!(plain[3].ends_with("─╯"));
                }
            }
        }
    }

    #[test]
    fn focus_lens_uses_declared_causality_and_project_breadcrumbs() {
        let doc = inspector_doc();
        let scene = model::build(
            &doc,
            Some("BUILD·a1"),
            None,
            None,
            &model::ViewOpts::default(),
        );
        let frame = compose_with_inspector(
            &FrameInput {
                doc: &doc,
                scene: &scene,
                selected: Some("BUILD·a1"),
                banner: None,
                flash: None,
                stale_min: None,
                watching: false,
                herdr: None,
                herdr_link: None,
                prompt: None,
                messages: &[],
            },
            78,
            InspectorMode::Focus,
        );
        let graph = frame.lines[..frame.graph_end]
            .iter()
            .map(|line| crate::select::plain(line))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(graph.contains("Application / API stream"), "scope breadcrumb:\n{graph}");
        assert!(graph.contains("inputs") && graph.contains("PLAN"), "upstream edge:\n{graph}");
        assert!(graph.contains("focus") && graph.contains("BUILD·a1"), "focus:\n{graph}");
        assert!(
            graph.contains("unlocks") && graph.contains("TEST") && graph.contains("SHIP"),
            "all direct dependents, including cross-project edges:\n{graph}"
        );
        assert!(frame.lines[frame.graph_end..].iter().any(|line| line.contains("[m] message")));
    }

    #[test]
    fn focus_wrapping_is_explicitly_bounded() {
        let (lines, clipped) = wrap_focus_text(&"wide-word ".repeat(100), 8, 3);
        assert_eq!(lines.len(), 3);
        assert!(clipped);
        assert!(lines.last().is_some_and(|line| line.ends_with('…')));
        assert!(lines.iter().all(|line| line.width() <= 8));
    }

    #[test]
    fn fold_chip_hit_precedes_the_row_hit_in_both_layouts() {
        let doc = sample();
        let base = model::build(&doc, None, None, None, &model::ViewOpts::default());
        let target = base
            .rows
            .iter()
            .find(|r| r.has_kids)
            .expect("sample has a branch")
            .key
            .clone();
        let mut folded = std::collections::HashSet::new();
        folded.insert(target.clone());
        for w in [150usize, 72] {
            let scene =
                model::build(&doc, None, None, None, &model::ViewOpts { zoom: None, folded: Some(&folded) });
            let f = compose(
                &FrameInput {
                    doc: &doc,
                    scene: &scene,
                    selected: None,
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
            );
            let fold_pos = f
                .hits
                .iter()
                .position(|h| matches!(&h.target, HitTarget::Fold(k) if *k == target))
                .unwrap_or_else(|| panic!("w={w}: folded row must expose a chip hit"));
            let row_pos = f
                .hits
                .iter()
                .position(|h| matches!(&h.target, HitTarget::Row(k) if *k == target))
                .expect("row hit");
            assert!(fold_pos < row_pos, "w={w}: the chip hit must win click resolution");
            assert_eq!(f.hits[fold_pos].line, f.hits[row_pos].line, "w={w}: same line");
        }
    }

    fn band_doc(purpose: Option<&str>) -> Doc {
        let mut doc = serde_json::json!({
            "dagr": 3,
            "run": {"id": "band", "title": "Band run"},
            "projects": [
                {"id": "API", "title": "Phase 1: API",
                 "description": "We store saved searches and serve them to the app."},
                {"id": "UI", "title": "Phase 2: UI",
                 "description": "We show saved searches in the sidebar."},
                {"id": "OLD", "title": "Phase 3: old plan"}
            ],
            "tasks": [
                {"id": "A1", "title": "store", "kind": "impl", "owner": "dev",
                 "project": "API", "state": "working", "deps": [], "attempts": []},
                {"id": "U1", "title": "sidebar", "kind": "impl", "owner": "dev",
                 "project": "UI", "state": "queued", "deps": ["A1"], "attempts": []},
                {"id": "O1", "title": "dropped", "kind": "impl", "owner": "dev",
                 "project": "OLD", "state": "canceled", "deps": [], "attempts": []}
            ]
        });
        if let Some(p) = purpose {
            doc["run"]["purpose"] = serde_json::json!(p);
        }
        serde_json::from_value(doc).unwrap()
    }

    fn band_lines(doc: &Doc, w: usize, band_rows: Option<usize>) -> Vec<String> {
        let mut scene = model::build(doc, None, None, None, &model::ViewOpts::default());
        scene.band_rows = band_rows;
        compose(
            &FrameInput {
                doc,
                scene: &scene,
                selected: None,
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
        )
        .lines
    }

    fn plain_lines(lines: &[String]) -> Vec<String> {
        lines.iter().map(|l| crate::select::plain(l).trim_end().to_string()).collect()
    }

    #[test]
    fn band_draws_purpose_lines_and_one_line_per_phase_under_the_title() {
        let one = plain_lines(&band_lines(&band_doc(Some("Ship saved searches.")), 120, None));
        assert!(one[0].contains("Band run"));
        assert_eq!(one[1], " Ship saved searches.");
        assert_eq!(
            one[2],
            " 1. CURRENT   Phase 1: API — We store saved searches and serve them to the app."
        );
        assert_eq!(
            one[3],
            " 2. WAITING   Phase 2: UI · after 1 — We show saved searches in the sidebar."
        );
        assert_eq!(one[4], " 3. RETIRED   Phase 3: old plan");
        assert_eq!(one[5], "", "the spacer still separates the band from the graph");

        let two = plain_lines(&band_lines(
            &band_doc(Some("Ship saved searches.\r\nAPI first, then the UI.")),
            120,
            None,
        ));
        assert_eq!(two[1], " Ship saved searches.");
        assert_eq!(two[2], " API first, then the UI.", "CRLF splits without a stray \\r");
        assert!(two[3].starts_with(" 1. CURRENT"));
        assert!(two.iter().all(|l| !l.contains("\\r")));

        let hostile = plain_lines(&band_lines(&band_doc(Some("a\u{1b}[31mb")), 120, None));
        assert_eq!(hostile[1], " a\\x1b[31mb", "purpose is escaped like titles");
    }

    #[test]
    fn band_wraps_to_width_and_never_writes_the_last_cell() {
        let doc = band_doc(Some(&"long purpose words ".repeat(20)));
        for w in [20usize, 28, 40, 72, 96] {
            let lines = plain_lines(&band_lines(&doc, w, None));
            let spacer = lines.iter().position(|l| l.is_empty()).expect("spacer");
            for (i, line) in lines[1..spacer].iter().enumerate() {
                assert!(
                    line.width() <= w - 1,
                    "w={w} band line {i} overruns: {line:?} ({} cells)",
                    line.width()
                );
            }
            let phase = lines.iter().position(|l| l.starts_with(" 1. CURRENT")).expect("phase 1");
            let purpose = &lines[1..phase];
            // the purpose wraps; only a purpose longer than its six lines
            // ends with …
            assert!(purpose.len() > 1 && purpose.len() <= BAND_ITEM_LINES, "w={w}: {purpose:#?}");
            let cut = purpose.last().unwrap().ends_with('…');
            assert_eq!(cut, w < 72, "w={w}: {purpose:#?}");
            assert!(purpose.iter().all(|l| l.starts_with(" long") || l.starts_with(" purpose") || l.starts_with(" words")));
        }
        // the description wraps under the phase title instead of going
        let narrow = plain_lines(&band_lines(&doc, 28, None));
        let at = narrow.iter().position(|l| l.starts_with(" 1. CURRENT   Phase 1")).unwrap();
        assert!(narrow[at + 1].starts_with(&format!("{}— We", " ".repeat(14))) || narrow[at].contains('—'), "{narrow:#?}");
        assert!(narrow[at..].iter().any(|l| l.contains("the app.")), "{narrow:#?}");
    }

    #[test]
    fn band_height_ladder_drops_descriptive_text_then_the_band() {
        use PhaseRows::*;
        assert_eq!(band_plan(2, 3, usize::MAX), (2, Lines));
        assert_eq!(band_plan(2, 3, 5), (2, Lines));
        assert_eq!(band_plan(2, 3, 4), (1, Lines));
        assert_eq!(band_plan(2, 3, 3), (0, Lines));
        assert_eq!(band_plan(2, 3, 2), (1, Compact));
        assert_eq!(band_plan(2, 3, 1), (0, Compact));
        assert_eq!(band_plan(2, 3, 0), (0, Hidden));
        assert_eq!(band_plan(2, 0, 1), (1, Hidden), "purpose alone, no phases");
        assert_eq!(band_plan(0, 0, 9), (0, Hidden));

        let doc = band_doc(Some("Why.\nHow."));
        let compact = plain_lines(&band_lines(&doc, 120, Some(2)));
        assert_eq!(compact[1], " Why.");
        assert_eq!(compact[2], " phases 1 CURRENT · 2 WAITING · 3 RETIRED");
        assert_eq!(compact[3], "");
        let none = plain_lines(&band_lines(&doc, 120, Some(0)));
        assert_eq!(none[1], "", "a zero budget draws no band at all");
    }

    #[test]
    fn records_without_purpose_or_descriptions_render_exactly_as_before() {
        // projects but no descriptive fields: the band must not appear
        let mut doc = band_doc(None);
        for p in &mut doc.projects {
            p.description = None;
        }
        for w in [40usize, 72, 120, 160] {
            let unbounded = band_lines(&doc, w, None);
            let no_band = band_lines(&doc, w, Some(0));
            assert_eq!(unbounded, no_band, "w={w}");
            assert_eq!(crate::select::plain(&unbounded[1]).trim_end(), "", "w={w}: spacer follows the title");
        }
        let sample = sample();
        assert_eq!(band_lines(&sample, 120, None), band_lines(&sample, 120, Some(0)));
        // positive control: one description opts the same record in
        doc.projects[0].description = Some(serde_json::json!("Now described."));
        assert_ne!(band_lines(&doc, 120, None), band_lines(&doc, 120, Some(0)));
    }

    // ── team section ────────────────────────────────────────────────

    use crate::team::{self, Live, MemberView, TeamView};

    fn team_doc() -> Doc {
        serde_json::from_value(team::tests::team_doc()).unwrap()
    }

    fn team_live(states: &[(&str, &str)]) -> Live {
        Live { agents: Some(team::tests::agents(states)), ..Live::default() }
    }

    fn team_frame(doc: &Doc, live: &Live, w: usize, inspector: InspectorMode, rows: Option<usize>) -> Frame {
        let mut scene = model::build(doc, None, None, None, &model::ViewOpts::default());
        scene.team = team::view(doc, live);
        scene.team_rows = rows;
        compose_with_inspector(
            &FrameInput {
                doc,
                scene: &scene,
                selected: None,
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
            inspector,
        )
    }

    /// The cockpit's team section as plain text.
    fn team_plain(frame: &Frame) -> Vec<String> {
        plain_lines(&frame.lines[frame.graph_end..frame.team_end])
    }

    #[test]
    fn team_shows_full_blocks_for_active_members_and_one_line_for_idle() {
        let doc = team_doc();
        let mut live = team_live(&[("w1:p1", "working"), ("w1:p2", "working")]);
        live.branches.insert("F:/cwd/w1:p1".into(), Some("main".into()));
        let f = team_frame(&doc, &live, 81, InspectorMode::Compact, None);
        assert_eq!(
            team_plain(&f),
            vec![
                " team  3 sessions · 2 active",
                " Lead  pl-lead  WORKING  Coordinating",
                "     Goal: Ship the change.",
                "     F:/cwd/w1:p1 · main",
                " Writer  pl-writer  WORKING  Implementing the change",
                "     Goal: Build the change.",
                "     F:/work/writer · claude/writer",
                " Verifier  IDLE  Check the change end to end.",
            ]
        );
        let writer = &f.lines[f.graph_end + 4];
        assert!(writer.contains("\x1b[1m\x1b[38;5;81mWORKING"), "WORKING in the working hue: {writer:?}");
        let verifier = &f.lines[f.graph_end + 7];
        assert!(verifier.contains("\x1b[2m\x1b[38;5;245mIDLE"), "IDLE muted: {verifier:?}");

        // Without Herdr the record alone decides: the writer's attempt is
        // working, the others are idle.
        let f = team_frame(&doc, &Live::default(), 81, InspectorMode::Compact, None);
        let plain = team_plain(&f);
        assert_eq!(plain[0], " team  3 sessions · 1 active");
        assert_eq!(plain[1], " Lead  pl-lead  IDLE  Coordinating");
        assert_eq!(plain[2], " Writer  pl-writer  WORKING  Implementing the change");
        assert_eq!(plain[3], "     Goal: Build the change.");
        assert!(plain.iter().all(|l| !l.contains('⚠')));

        let blocked = team_frame(&doc, &team_live(&[("w1:p1", "blocked")]), 81, InspectorMode::Compact, None);
        assert!(blocked.lines[blocked.graph_end + 1].contains("\x1b[1m\x1b[38;5;203mBLOCKED"));

        // Two failed reads: the heading says the team is from the record.
        let failed = Live { record_only: true, ..Live::default() };
        let f = team_frame(&doc, &failed, 81, InspectorMode::Compact, None);
        assert_eq!(team_plain(&f)[0], " team  3 sessions · 1 active · team from record only");
    }

    #[test]
    fn team_heading_carries_the_alert_status_only_when_alerts_are_on() {
        let doc = team_doc();
        let live = team_live(&[("w1:p1", "working"), ("w1:p2", "working")]);
        let plain_of = |alerts: Option<&str>| {
            let mut scene = model::build(&doc, None, None, None, &model::ViewOpts::default());
            scene.team = team::view(&doc, &live);
            scene.team.as_mut().unwrap().alerts = alerts.map(str::to_string);
            let f = compose_with_inspector(
                &FrameInput {
                    doc: &doc,
                    scene: &scene,
                    selected: None,
                    banner: None,
                    flash: None,
                    stale_min: None,
                    watching: false,
                    herdr: None,
                    herdr_link: None,
                    prompt: None,
                    messages: &[],
                },
                120,
                InspectorMode::Compact,
            );
            plain_lines(&f.lines)
        };
        // Off: the frame is exactly the Phase 3 frame.
        let off = plain_of(None);
        assert_eq!(off, plain_text(&team_frame(&doc, &live, 120, InspectorMode::Compact, None)));
        let on = plain_of(Some("alerts on · 2 sent · last 22:10 stopped f7274e"));
        let heading = on.iter().find(|l| l.contains("team  3 sessions")).unwrap();
        assert!(heading.ends_with("2 active · alerts on · 2 sent · last 22:10 stopped f7274e"), "{heading:?}");
        let note = plain_of(Some("alerts: no orchestrator"));
        assert!(note.iter().any(|l| l.ends_with("· alerts: no orchestrator")));
    }

    fn plain_text(frame: &Frame) -> Vec<String> {
        plain_lines(&frame.lines)
    }

    #[test]
    fn team_flags_mismatches_and_keeps_the_flag_when_the_work_is_cut() {
        let doc = team_doc();
        let live = team_live(&[("w1:p1", "idle"), ("w1:p2", "idle")]);
        let plain = team_plain(&team_frame(&doc, &live, 81, InspectorMode::Compact, None));
        assert!(plain.contains(&" Writer  pl-writer  IDLE  Implementing the change ⚠ record says working".to_string()), "{plain:#?}");
        assert!(plain.contains(&" Lead  pl-lead  IDLE  Coordinating".to_string()), "{plain:#?}");

        // narrower panes wrap the work text; the flag follows it whole
        let plain = team_plain(&team_frame(&doc, &live, 60, InspectorMode::Compact, None));
        assert!(plain.contains(&" Writer  pl-writer  IDLE  Implementing the change ⚠ record".to_string()), "{plain:#?}");
        assert!(plain.contains(&"                          says working".to_string()), "{plain:#?}");
        let plain = team_plain(&team_frame(&doc, &live, 50, InspectorMode::Compact, None));
        assert!(plain.contains(&" Writer  pl-writer  IDLE  Implementing the change".to_string()), "{plain:#?}");
        assert!(plain.contains(&"   ⚠ record says working".to_string()), "{plain:#?}");
        // a budget too small for the wrapped head keeps the flag on one line
        let view = team::view(&doc, &live).unwrap();
        let heads = plain_lines(&team_section(&view, 50, 3));
        assert!(heads.iter().any(|l| l.contains("Writer") && l.ends_with("IDLE  ⚠ record says working")), "{heads:#?}");
        // too narrow for the whole flag on one row: role, STATE and ⚠ stay
        let tiny = plain_lines(&team_section(&view, 30, 3));
        assert!(tiny.iter().any(|l| l.contains("Writer  IDLE  ⚠ record")), "{tiny:#?}");

        let mut raw = team::tests::team_doc();
        raw["team"][2]["pane"] = serde_json::json!("w1:p3");
        let doc: Doc = serde_json::from_value(raw).unwrap();
        let live = team_live(&[("w1:p1", "working"), ("w1:p3", "working")]);
        let plain = team_plain(&team_frame(&doc, &live, 81, InspectorMode::Compact, None));
        assert!(plain.contains(&" Verifier  WORKING  ⚠ not in record".to_string()), "{plain:#?}");
        assert!(plain.contains(&" Lead  pl-lead  WORKING  Coordinating".to_string()), "the lead coordinates: {plain:#?}");
    }

    #[test]
    fn team_never_writes_the_last_cell_with_wide_text_at_any_width() {
        let mut raw = team::tests::team_doc();
        raw["team"][1]["doing"] = serde_json::json!("Implementing the 仪表板 change across several files ".repeat(3));
        raw["team"][1]["goal"] = serde_json::json!("Build the change so the owner can see every session ".repeat(2));
        raw["team"][1]["worktree"] = serde_json::json!("F:/source/petrofahed/ProjectLoop-369-团队-section-with-a-long-name");
        raw["team"][2]["role"] = serde_json::json!("検証担当の非常に長い役割名");
        let doc: Doc = serde_json::from_value(raw).unwrap();
        let live = team_live(&[("w1:p1", "idle"), ("w1:p2", "working")]);
        let view = team::view(&doc, &live).unwrap();
        for w in 0..20 {
            for line in team_section(&view, w, usize::MAX) {
                let cells = crate::select::plain(&line).trim_end().width();
                assert!(cells < w.max(1), "w={w}: team line writes the last cell ({cells}): {line:?}");
            }
        }
        for w in 20..=200 {
            for inspector in [InspectorMode::Compact, InspectorMode::Full] {
                let f = team_frame(&doc, &live, w, inspector, None);
                let sidecar = w >= FOLD_WIDTH;
                let range = if sidecar { 0..f.graph_end } else { f.graph_end..f.team_end };
                if !sidecar {
                    assert!(f.team_end > f.graph_end, "w={w}: the cockpit draws the team");
                }
                for line in &f.lines[range] {
                    let cells = crate::select::plain(line).trim_end().width();
                    assert!(cells < w.max(1), "w={w}: team line writes the last cell ({cells}): {line:?}");
                }
            }
        }
        let wide = plain_lines(&team_frame(&doc, &live, 50, InspectorMode::Compact, None).lines);
        let writer = wide.iter().find(|l| l.starts_with(" Writer")).unwrap();
        assert!(writer.ends_with('…'), "{writer:?}");
    }

    fn member(role: &str, active: bool) -> MemberView {
        MemberView {
            role: role.into(),
            agent: String::new(),
            state: if active { "working" } else { "idle" },
            active,
            work: "w".into(),
            flag: None,
            goal: active.then(|| "g".to_string()),
            place: active.then(|| "f · b".to_string()),
        }
    }

    #[test]
    fn team_height_ladder_collapses_inactive_members_first() {
        use TeamForm::*;
        let members = vec![member("A", true), member("C", false), member("B", true), member("D", false)];
        let plan = |budget| team_plan(&members, budget);
        assert_eq!(plan(usize::MAX), Full);
        assert_eq!(plan(9), Full, "heading + 3 + 1 + 3 + 1");
        assert_eq!(plan(8), Collapsed);
        for budget in 4..=7 {
            assert_eq!(plan(budget), Heads(2), "budget {budget}");
        }
        assert_eq!(plan(3), Heads(1));
        assert_eq!(plan(2), Header);
        assert_eq!(plan(1), Header);
        assert_eq!(plan(0), Hidden);
        assert_eq!(team_plan(&[], 9), Hidden);
        assert_eq!(team_plan(&[member("C", false), member("D", false)], 2), Collapsed);
        assert_eq!(team_plan(&[member("C", false), member("D", false)], 1), Header);
        assert_eq!(team_plan(&[member("C", false), member("D", false)], 3), Full);

        let view = TeamView { members, record_only: false, alerts: None };
        let at = |budget| plain_lines(&team_section(&view, 60, budget));
        assert_eq!(at(9).len(), 9);
        assert_eq!(
            at(8),
            vec![
                " team  4 sessions · 2 active", " A  WORKING  w", "     Goal: g", "     f · b",
                " B  WORKING  w", "     Goal: g", "     f · b", " +2 idle: C, D",
            ]
        );
        assert_eq!(at(5), vec![" team  4 sessions · 2 active", " A  WORKING  w", " B  WORKING  w", " +2 idle: C, D"]);
        assert_eq!(at(3), vec![" team  4 sessions · 2 active", " A  WORKING  w", " +3 more: C, B, D"]);
        assert_eq!(at(2), vec![" team  4 sessions · 2 active"]);
        assert!(at(0).is_empty());
    }

    #[test]
    fn sidecar_stacks_the_team_panel_under_the_queue() {
        let doc = team_doc();
        let live = team_live(&[("w1:p1", "working"), ("w1:p2", "working")]);
        let w = 160;
        let with = team_frame(&doc, &live, w, InspectorMode::Compact, None);
        assert_eq!(with.team_end, with.graph_end, "no cockpit section in the sidecar");
        let plain = plain_lines(&with.lines);
        let right: Vec<String> = plain[..with.graph_end]
            .iter()
            .map(|l| crate::select::slice(l, w - w / 3, w).trim_end().to_string())
            .collect();
        // with a team, the right column grows with the pane: a third of it
        assert_eq!(sidecar_width(&model::build(&doc, None, None, None, &model::ViewOpts::default()), w), QUEUE_W);
        let attention = right.iter().position(|l| l.starts_with(" attention")).expect("queue heading");
        let heading = right.iter().position(|l| l == " team  3 sessions · 2 active").expect("team heading");
        assert!(heading > attention + 1, "{right:#?}");
        assert_eq!(right[heading - 1], "", "a blank row separates the queue and the team");
        assert_eq!(right[heading + 1], " Lead  pl-lead  WORKING  Coordinating");
        assert_eq!(right[heading + 2], "     Goal: Ship the change.");

        // The team adds rows and no click targets.
        let mut bare = doc;
        bare.team = None;
        let without = team_frame(&bare, &live, w, InspectorMode::Compact, None);
        assert_eq!(with.hits.len(), without.hits.len());
        // Focus mode gives the screen to the selected item.
        let focus = team_frame(&team_doc(), &live, 120, InspectorMode::Focus, None);
        assert_eq!(focus.team_end, focus.graph_end);
        assert!(plain_lines(&focus.lines).iter().all(|l| !l.contains("team  3 sessions")));
    }

    #[test]
    fn records_without_a_team_render_exactly_as_before() {
        let mut doc = team_doc();
        let live = team_live(&[("w1:p1", "working")]);
        let drawn = team_frame(&doc, &live, 81, InspectorMode::Full, None);
        doc.team = None;
        let bare = |w, inspector| {
            let scene = model::build(&doc, None, None, None, &model::ViewOpts::default());
            compose_with_inspector(
                &FrameInput {
                    doc: &doc,
                    scene: &scene,
                    selected: None,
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
                inspector,
            )
            .lines
        };
        for w in [40usize, 81, 120, 160] {
            for inspector in [InspectorMode::Full, InspectorMode::Compact] {
                let f = team_frame(&doc, &live, w, inspector, None);
                assert_eq!(f.lines, bare(w, inspector), "w={w}");
                assert_eq!(f.team_end, f.graph_end);
            }
        }
        // positive control: the same record with its team gains exactly
        // the team section
        let mut expected = bare(81, InspectorMode::Full);
        let section = drawn.lines[drawn.graph_end..drawn.team_end].to_vec();
        assert_eq!(section.len(), 8, "heading, Lead (3 rows), Writer (3 rows), Verifier");
        expected.splice(drawn.graph_end..drawn.graph_end, section);
        assert_eq!(drawn.lines, expected);
        let sample = sample();
        assert_eq!(team::view(&sample, &live), None);
    }

    #[test]
    fn example_09_shows_its_team_from_the_record_and_from_herdr() {
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/skills/dagr-producer/examples/09-purpose-phases-and-team.json"
        ))
        .unwrap();
        let doc: Doc = serde_json::from_str(&raw).unwrap();
        let record = team_frame(&doc, &Live::default(), 72, InspectorMode::Full, None);
        assert_eq!(
            team_plain(&record),
            vec![
                " team  3 sessions",
                " Lead  lead-1  IDLE  Dispatching the API writer",
                " Writer  api-writer  IDLE  Reading the brief",
                " Reviewer  reviewer  IDLE  Waiting for A1",
            ]
        );
        // Herdr says both panes are working; A1 is still queued, so the
        // writer is not in the record, while the lead is the orchestrator.
        let live = team_live(&[("w2:p1", "working"), ("w2:p2", "working")]);
        let f = team_frame(&doc, &live, 72, InspectorMode::Full, None);
        assert_eq!(
            team_plain(&f),
            vec![
                " team  3 sessions · 2 active",
                " Lead  lead-1  WORKING  Dispatching the API writer",
                "     Goal: Coordinate the run and keep this record current.",
                "     /work/app · main",
                " Writer  api-writer  WORKING  Reading the brief ⚠ not in record",
                "     Goal: Build the saved-search store.",
                "     /work/app-a1 · feat/saved-search-store",
                " Reviewer  reviewer  IDLE  Waiting for A1",
            ]
        );
    }

    // ── wrapping ────────────────────────────────────────────────────

    fn seg_text(lines: &[Vec<Seg>]) -> Vec<String> {
        lines.iter().map(|l| l.iter().map(|Seg(s, _)| s.as_str()).collect()).collect()
    }

    #[test]
    fn wrap_segs_breaks_at_spaces_and_only_hard_breaks_long_words() {
        let plain = |s: &str| vec![Seg(s.into(), Style::plain())];
        assert_eq!(seg_text(&wrap_segs(&plain("fits as it is"), 20, 20)), vec!["fits as it is"]);
        assert_eq!(
            seg_text(&wrap_segs(&plain("the quick brown fox jumps"), 10, 10)),
            vec!["the quick", "brown fox", "jumps"]
        );
        assert_eq!(seg_text(&wrap_segs(&plain("abcdefghijkl xy"), 5, 5)), vec!["abcde", "fghij", "kl xy"]);
        // a lone symbol keeps its word: the flag is never orphaned
        assert_eq!(
            seg_text(&wrap_segs(&plain("work text ⚠ record says working"), 12, 12)),
            vec!["work text", "⚠ record", "says working"]
        );
        // first line narrower than the rest
        assert_eq!(seg_text(&wrap_segs(&plain("aa bb cc dd"), 2, 8)), vec!["aa", "bb cc dd"]);
        // leading spaces of the first line are layout and stay
        assert_eq!(seg_text(&wrap_segs(&plain(" 1. CURRENT"), 20, 20)), vec![" 1. CURRENT"]);
        // wide glyphs are never split and never overrun
        for width in 1..8 {
            let lines = wrap_segs(&plain("数据迁移🚀计划和验证"), width, width);
            let joined: String = seg_text(&lines).concat();
            assert_eq!(joined, "数据迁移🚀计划和验证", "width={width}");
            for line in seg_text(&lines) {
                assert!(line.width() <= width.max(2), "width={width}: {line:?}");
            }
        }
        // styles survive the regrouping
        let styled = [Seg("ab".into(), Style::bold(style::ACCENT)), Seg(" cd".into(), Style::dim(style::MUTED))];
        let lines = wrap_segs(&styled, 3, 3);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].len() == 1 && lines[0][0].0 == "ab" && lines[0][0].1 == Style::bold(style::ACCENT));
        assert!(lines[1].len() == 1 && lines[1][0].0 == "cd" && lines[1][0].1 == Style::dim(style::MUTED));
        // capped blocks end with … only when text is left over
        assert_eq!(seg_text(&wrap_capped(&plain("one two three"), 4, 4, 2)), vec!["one", "two…"]);
        assert_eq!(seg_text(&wrap_capped(&plain("one two"), 4, 4, 2)), vec!["one", "two"]);
    }

    pub(crate) fn wrap_doc() -> Doc {
        serde_json::from_value(serde_json::json!({
            "dagr": 3,
            "run": {"id": "wrap", "title": "Saved searches for the whole app, shipped in three phases",
                    "purpose": "We add saved searches so people can come back to a query without typing it again.\nThe API lands first, then the sidebar, then one gate ships both."},
            "projects": [
                {"id": "API", "title": "Phase 1: API",
                 "description": "We store saved searches and serve them to the app with paging."},
                {"id": "UI", "title": "Phase 2: sidebar",
                 "description": "We show saved searches in the sidebar and let people rename them."}
            ],
            "tasks": [
                {"id": "A1", "title": "impl: store saved searches in the database with an owner column",
                 "kind": "impl", "owner": "api-writer", "project": "API", "state": "working",
                 "note": "waits on the schema review from the database owner", "deps": [],
                 "attempts": [{"id": "A1·a1", "n": 1, "state": "working", "actor": "api-writer",
                               "model": "claude-opus-4.5·high"}]},
                {"id": "A2", "title": "数据迁移计划和验证步骤说明 🚀 launch", "kind": "impl",
                 "owner": "api-writer", "project": "API", "state": "queued", "deps": ["A1"], "attempts": []},
                {"id": "U1", "title": "impl: sidebar list with rename and delete actions for every saved search",
                 "kind": "impl", "owner": "ui-writer", "project": "UI", "state": "queued",
                 "deps": ["A1"], "attempts": []}
            ],
            "team": [
                {"role": "Lead", "agent": "pl-lead", "pane": "w1:p1",
                 "goal": "Ship saved searches behind one gate without breaking the search page.",
                 "doing": "Coordinating the API writer and the sidebar writer"},
                {"role": "Writer", "agent": "api-writer", "pane": "w1:p2", "task": "A1",
                 "doing": "Writing the migration for the saved searches table",
                 "goal": "Store saved searches with an owner and serve them with paging.",
                 "worktree": "F:/source/petrofahed/app-worktrees/api-writer", "branch": "claude/saved-searches-api"},
                {"role": "Helper", "agent": "helper-1", "pane": "w1:p3", "doing": "Reading the search page code"},
                {"role": "Verifier", "task": "U1"}
            ]
        }))
        .unwrap()
    }

    fn wrap_frame(doc: &Doc, w: usize, inspector: InspectorMode, selected: Option<&str>) -> Frame {
        let mut scene = model::build(doc, selected, None, None, &model::ViewOpts::default());
        let live = team_live(&[("w1:p1", "working"), ("w1:p2", "idle"), ("w1:p3", "working")]);
        scene.team = team::view(doc, &live);
        compose_with_inspector(
            &FrameInput {
                doc,
                scene: &scene,
                selected,
                banner: Some("could not read F:/source/petrofahed/app/run.json: the file is locked by another process".into()),
                flash: None,
                stale_min: None,
                watching: false,
                herdr: None,
                herdr_link: None,
                prompt: None,
                messages: &[],
            },
            w,
            inspector,
        )
    }

    /// The frame's words in order: rails and box borders dropped, runs of
    /// space collapsed, so a wrapped phrase reads as one.
    fn flowing(lines: &[String]) -> String {
        lines
            .iter()
            .map(|l| l.replace(['│', '├', '╰', '─', '▍'], " "))
            .collect::<Vec<_>>()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn narrow_and_wide_panes_wrap_instead_of_cutting() {
        let doc = wrap_doc();
        for w in [37usize, 58, 81, 160] {
            let frame = wrap_frame(&doc, w, InspectorMode::Full, None);
            let plain = plain_text(&frame);
            let dump = plain.join("\n");
            for line in &plain {
                assert!(line.width() <= w, "w={w}: line overruns: {line:?}\n{dump}");
            }
            // title, banner, band and team never write the last cell
            for line in plain[..frame.header_end].iter().chain(&plain[frame.graph_end..frame.team_end]) {
                assert!(line.width() < w, "w={w}: last cell written: {line:?}\n{dump}");
            }
            let body = &plain[..frame.detail_end];
            assert!(!body.iter().any(|l| l.contains('…')), "w={w}: cut although rows were free:\n{dump}");
            // the sidecar's right column is the team panel's own text
            let team_text = if w >= FOLD_WIDTH {
                let rw = (w / 3).max(QUEUE_W);
                flowing(&frame.lines.iter().map(|l| crate::select::slice(l, w - rw, w)).collect::<Vec<_>>())
            } else {
                flowing(&plain[frame.graph_end..frame.team_end])
            };
            // in the sidecar the graph reads from its own (left) column
            let all = if w >= FOLD_WIDTH {
                let left = w - (w / 3).max(QUEUE_W) - 2;
                let graph = plain[frame.header_end..frame.graph_end]
                    .iter()
                    .map(|l| crate::select::slice(l, 0, left))
                    .collect::<Vec<_>>();
                [flowing(&plain[..frame.header_end]), flowing(&graph), flowing(&plain[frame.graph_end..frame.detail_end])]
                    .join(" ")
            } else {
                flowing(body)
            };
            // wide glyphs wrap without spaces: compare them without spacing
            let dense: String = all.chars().filter(|c| !c.is_whitespace()).collect();
            assert!(dense.contains("数据迁移计划和验证步骤说明🚀launch"), "w={w}: {dump}");
            for want in [
                "Saved searches for the whole app, shipped in three phases",
                "the file is locked by another process",
                "We add saved searches so people can come back to a query without typing it again.",
                "1. CURRENT",
                "with paging.",
                "We show saved searches in the sidebar and let people rename them.",
                "store saved searches in the database with an owner column",
                "waits on the schema review from the database owner",
                "sidebar list with rename and delete actions for every saved search",
            ] {
                // full-width rows wrap each column in its own lane, so a
                // title's words read in order with other columns between
                let found = if w >= 96 {
                    let mut rest = all.as_str();
                    want.split(' ').all(|word| match rest.find(word) {
                        Some(at) => {
                            rest = &rest[at + word.len()..];
                            true
                        }
                        None => false,
                    })
                } else {
                    all.contains(want)
                };
                assert!(found, "w={w}: missing {want:?}\n{dump}");
            }
            for want in [
                "Lead pl-lead WORKING Coordinating the API writer and the sidebar writer",
                "Goal: Ship saved searches behind one gate without breaking the search page.",
                "Writer api-writer IDLE Writing the migration for the saved searches table ⚠ record says working",
                "F:/source/petrofahed/app-worktrees/api-writer · claude/saved-searches-api",
                "Helper helper-1 WORKING Reading the search page code ⚠ not in record",
                "Verifier",
            ] {
                // a path wider than the column is broken inside: compare
                // without spacing
                let dense = |t: &str| t.chars().filter(|c| !c.is_whitespace()).collect::<String>();
                assert!(dense(&team_text).contains(&dense(want)), "w={w}: team lost {want:?}\n{team_text}\n{dump}");
            }
        }
    }

    #[test]
    fn continuation_lines_start_at_their_field() {
        let doc = wrap_doc();
        let frame = wrap_frame(&doc, 37, InspectorMode::Full, None);
        let plain = plain_text(&frame);
        let dump = plain.join("\n");
        // a phase continues under its title column (1 + "1. " + 10)
        let at = plain.iter().position(|l| l.starts_with(" 1. CURRENT")).expect(&dump);
        assert!(plain[at + 1].starts_with(&" ".repeat(14)), "{dump}");
        assert!(!plain[at + 1][14..].starts_with(' '), "{dump}");
        // the stacked A1 row: title, the ⇠ note, then state · agent · model,
        // each continuation under the title's first column
        let head = plain.iter().position(|l| l.contains("A1 store")).expect(&dump);
        let col = column_of(&plain[head], "store");
        let block: Vec<&String> = plain[head + 1..].iter().take_while(|l| l.width() > col && !l.contains(" A2")).collect();
        assert!(block.iter().any(|l| l.contains('⇠') && column_of(l, "⇠") == col), "{dump}");
        let meta = block.iter().find(|l| l.contains("api-writer")).expect(&dump);
        assert_eq!(column_of(meta, "api-writer").min(column_of(meta, "working")), col, "{dump}");
        assert!(meta.contains("working") || block.iter().any(|l| l.contains("working")), "{dump}");
        assert!(flowing(&plain).contains("claude-opus-4.5·high"), "{dump}");
        // the selected stacked row is one block for the viewport and clicks
        let frame = wrap_frame(&doc, 37, InspectorMode::Compact, Some("A1·a1"));
        let (first, end) = (frame.sel_line.unwrap(), frame.sel_end.unwrap());
        assert!(end - first >= 3, "A1 stacks: {first}..{end}");
        for line in first..end {
            assert!(frame.hits.iter().any(|h| h.line == line && matches!(&h.target, HitTarget::Row(k) if k == "A1·a1")));
            assert!(frame.lines[line].contains(&format!("\x1b[48;5;{}m", style::SEL_BG)), "selection ink on every line");
        }
    }

    #[test]
    fn budgets_hold_and_mark_what_they_cut() {
        let doc = wrap_doc();
        let live = team_live(&[("w1:p1", "working"), ("w1:p2", "idle"), ("w1:p3", "working")]);
        let team = team::view(&doc, &live).unwrap();
        for w in [37usize, 58, 81] {
            for budget in 0..30 {
                let lines = plain_lines(&team_section(&team, w, budget));
                assert!(lines.len() <= budget, "w={w} budget={budget}: {lines:#?}");
                for line in &lines {
                    assert!(line.width() < w, "w={w}: {line:?}");
                }
                // whenever the Writer's head is drawn, its STATE and its whole
                // flag are too (the agent name yields first)
                if lines.iter().any(|l| l.starts_with(" Writer")) {
                    let text = flowing(&lines);
                    assert!(text.contains("IDLE") && text.contains("⚠ record says working"), "w={w} budget={budget}: {lines:#?}");
                }
            }
            let mut scene = model::build(&doc, None, None, None, &model::ViewOpts::default());
            let full = summary_band(&scene, w).len();
            for budget in 0..=full + 1 {
                scene.band_rows = Some(budget);
                let band = plain_lines(&summary_band(&scene, w));
                assert!(band.len() <= budget, "w={w} budget={budget}: {band:#?}");
                assert_eq!(band.len(), band_height(&scene, w));
                if budget >= full {
                    assert!(!band.iter().any(|l| l.contains('…')), "w={w} budget={budget}: {band:#?}");
                }
            }
        }
    }

    #[test]
    fn the_browse_inspector_wraps_inside_a_height_set_by_width() {
        let doc = wrap_doc();
        for (w, rows) in [(37usize, 8usize), (58, 6), (81, 4), (160, 4)] {
            assert_eq!(compact_inspector_rows(w), rows);
            for key in ["A1·a1", "A2", "U1"] {
                let frame = wrap_frame(&doc, w, InspectorMode::Compact, Some(key));
                assert_eq!(frame.detail_end - frame.team_end, rows, "w={w} key={key}");
                for line in &plain_text(&frame)[frame.team_end..frame.detail_end] {
                    assert_eq!(line.width(), w - 1, "w={w}: {line:?}");
                }
            }
            if w < 64 {
                let frame = wrap_frame(&doc, w, InspectorMode::Compact, Some("U1"));
                let text = flowing(&plain_text(&frame)[frame.team_end..frame.detail_end]);
                assert!(text.contains("sidebar list with rename and delete actions for every saved search"), "w={w}: {text}");
            }
        }
    }

    /// A ProjectLoop-style task with a note and a criteria line of about
    /// 200 characters each, as on the owner's sample run.
    fn f12_doc() -> Doc {
        serde_json::from_value(serde_json::json!({
            "dagr": 3,
            "run": {"id": "f12", "title": "Sample run"},
            "projects": [{"id": "P1", "title": "Phase 1: owner view"}],
            "tasks": [
                {"id": "F11", "title": "impl: owner list", "kind": "impl", "owner": "writer",
                 "project": "P1", "state": "done", "deps": [], "attempts": []},
                {"id": "F12OWNER", "title": "impl: owner filter on the dashboard with saved owner preference",
                 "kind": "impl", "owner": "writer", "project": "P1", "state": "working", "deps": ["F11"],
                 "note": "waits on the reviewer's answer about whether the owner filter keeps its value between sessions or resets when the dashboard reloads after a deploy",
                 "criteria": "checks and smoke green, reviewer approves the diff, the owner filter keeps its value after a reload, and the dashboard shows only the selected owner's rows in every phase view",
                 "attempts": [{"id": "F12OWNER·a1", "n": 1, "state": "working", "actor": "writer",
                               "model": "claude-opus-4.5·high"}]}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn notes_and_criteria_wrap_in_full_in_narrow_panes() {
        let doc = f12_doc();
        let task = &doc.tasks.as_ref().unwrap()[1];
        let note = task.note.clone().unwrap();
        let criteria = task.criteria.clone().unwrap();
        let dense = |t: &str| t.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        for w in [37usize, 55] {
            for mode in [InspectorMode::Full, InspectorMode::Compact] {
                let scene = model::build(&doc, Some("F12OWNER·a1"), None, None, &model::ViewOpts::default());
                let frame = compose_with_inspector(
                    &FrameInput {
                        doc: &doc,
                        scene: &scene,
                        selected: Some("F12OWNER·a1"),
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
                    mode,
                );
                let plain = plain_text(&frame);
                let dump = plain.join("\n");
                let graph = &plain[..frame.graph_end];
                assert!(!graph.iter().any(|l| l.contains('…')), "w={w}: cut in the graph\n{dump}");
                if mode == InspectorMode::Full {
                    // the detail card keeps its STATE word and cuts nothing
                    assert!(!plain.iter().any(|l| l.contains('…')), "w={w}: cut in the card");
                    assert!(plain.iter().any(|l| l.contains("F12OWNER·a1") && l.contains("WORKING")), "w={w}: card label");
                    assert!(plain.iter().any(|l| l.contains("[m] message orchestrator")), "w={w}: action");
                }
                let text = dense(&flowing(graph));
                assert!(text.contains(&dense(&format!("⇠ {note}"))), "w={w}: note\n{dump}");
                assert!(text.contains(&dense(&format!("✓ {criteria}"))), "w={w}: criteria\n{dump}");
                // the criteria start their own block, in the note's column
                let note_at = graph.iter().position(|l| l.contains("⇠ waits")).expect(&dump);
                let col = column_of(&graph[note_at], "⇠");
                let crit = graph.iter().position(|l| l.contains("✓ checks")).expect(&dump);
                assert_eq!(column_of(&graph[crit], "✓"), col, "w={w}\n{dump}");
                for line in graph {
                    assert!(line.width() <= w, "w={w}: {line:?}");
                }
            }
        }
    }

    #[test]
    fn the_join_strip_counts_states_in_its_middle_density() {
        let text = |segs: &[Seg]| segs.iter().map(|Seg(s, _)| s.as_str()).collect::<String>();
        let seven = GateJoin { states: vec!["queued".to_string(); 7] };
        let [full, counted, total] = join_candidates(&seven);
        assert_eq!(text(&full), "○○○○○○○→");
        assert_eq!(text(&counted), "○7→");
        assert_eq!(text(&total), "7→1 ");
        let mixed = GateJoin {
            states: ["queued", "done", "blocked", "done", "mystery"].iter().map(|s| s.to_string()).collect(),
        };
        assert_eq!(text(&join_candidates(&mixed)[1]), "●2 ■1 ○1 ·1→", "known states in a fixed order, then unknown");
        // the counted strip is the one row_head picks when the full strip
        // does not fit but the counts do
        let scene = model::build(&doc_with_join(), None, None, None, &model::ViewOpts::default());
        let gate = scene.rows.iter().find(|r| r.join.is_some()).expect("gate row");
        let head = 3 + gate.name.width().min(4);
        let mut line = Line::new(40);
        let room_for_counts = seg_width(&join_candidates(gate.join.as_ref().unwrap())[1]) + head;
        row_head(&mut line, gate, 0, room_for_counts, false, 4);
        let drawn = crate::select::plain(&line.render(None, false));
        assert!(drawn.starts_with("○7→"), "{drawn:?}");
    }

    fn doc_with_join() -> Doc {
        let mut tasks: Vec<serde_json::Value> = (1..=7)
            .map(|i| serde_json::json!({"id": format!("L{i}"), "title": "lane", "kind": "impl",
                                        "state": "queued", "deps": [], "attempts": []}))
            .collect();
        tasks.push(serde_json::json!({"id": "G", "title": "join", "kind": "gate", "state": "queued",
                                      "deps": (1..=7).map(|i| format!("L{i}")).collect::<Vec<_>>(),
                                      "attempts": []}));
        serde_json::from_value(serde_json::json!({"dagr": 3, "run": {"id": "join"}, "tasks": tasks})).unwrap()
    }

    #[test]
    fn the_run_meta_wraps_apart_from_a_long_title() {
        let doc = wrap_doc();
        let mut scene = model::build(&doc, None, None, None, &model::ViewOpts::default());
        scene.run_title = "ProjectLoop sample run 87: dashboard phase 4 with owner filters and saved views".into();
        scene.run_meta = "pl-sample-87 · started 10:36 · now +76m · wip 0 · blk 0 · rework 0%".into();
        for w in [37usize, 58] {
            let lines = plain_lines(&header_lines(&scene, Some(5), w));
            let dump = lines.join("\n");
            assert!(!lines.iter().any(|l| l.contains('…')), "w={w}:\n{dump}");
            let text = flowing(&lines);
            for want in [scene.run_title.as_str(), scene.run_meta.as_str(), "⚠ data 5m old"] {
                assert!(text.contains(want), "w={w}: missing {want:?}\n{dump}");
            }
            assert!(lines.iter().all(|l| l.width() < w), "w={w}:\n{dump}");
        }
        // a header that fits stays one line, as before
        scene.run_title = "Short".into();
        scene.run_meta = "run · blk 0".into();
        assert_eq!(plain_lines(&header_lines(&scene, None, 37)), vec![" Short   run · blk 0"]);
    }

    const FAMILY: &str = "👨\u{200D}👩\u{200D}👧";
    /// A ZWJ family, VS16, a skin tone, a keycap, a flag, a combining accent.
    const CLUSTERS: [&str; 6] =
        [FAMILY, "❤\u{FE0F}", "👋\u{1F3FD}", "1\u{FE0F}\u{20E3}", "🇫🇷", "e\u{301}"];

    #[test]
    fn emoji_sequences_count_the_two_columns_a_terminal_draws() {
        use unicode_segmentation::UnicodeSegmentation;
        for (g, w) in CLUSTERS.iter().zip([2, 2, 2, 2, 2, 1]) {
            assert_eq!(g.graphemes(true).count(), 1, "{g:?} is one cluster");
            assert_eq!(style::cluster_width(g), w, "{g:?}");
            assert_eq!(style::text_width(g), w, "{g:?}");
        }
        // two flags side by side stay two flags
        assert_eq!(style::text_width("🇫🇷🇩🇪"), 4);
        // a text-presentation selector never makes a wide emoji narrower
        assert_eq!(style::cluster_width("⌚\u{FE0E}"), 2);
        // a line holds the whole cluster and moves on by its width
        let mut l = Line::new(12);
        let x = l.put(0, &format!("{FAMILY}❤\u{FE0F}x"), Style::plain());
        assert_eq!(x, 5);
        assert_eq!(crate::select::plain(&l.render(None, false)), format!("{FAMILY}❤\u{FE0F}x"));
        // truncation stops between clusters
        assert_eq!(trunc(&FAMILY.repeat(3), 5), format!("{FAMILY}{FAMILY}…"));
        assert_eq!(trunc(&"🇫🇷".repeat(3), 4), "🇫🇷…");
    }

    #[test]
    fn hard_breaks_never_split_a_grapheme_cluster() {
        use unicode_segmentation::UnicodeSegmentation;
        for c in CLUSTERS {
            let word = format!("ab{}cd", c.repeat(14));
            for width in 2..=12 {
                let lines = seg_text(&wrap_segs(&[Seg(word.clone(), Style::plain())], width, width));
                let dump = format!("{c:?} width {width}: {lines:?}");
                assert_eq!(lines.concat(), word, "nothing lost: {dump}");
                assert!(lines.len() > 1, "{dump}");
                for l in &lines {
                    assert!(style::text_width(l) <= width, "{dump}");
                    assert!(l.graphemes(true).all(|g| ["a", "b", "c", "d", c].contains(&g)), "split: {dump}");
                }
            }
            // the capped block ends between clusters too
            let capped = seg_text(&wrap_capped(&[Seg(word.clone(), Style::plain())], 9, 9, 1));
            assert!(capped[0].ends_with('…') && style::text_width(&capped[0]) <= 9, "{capped:?}");
            assert!(capped[0].trim_end_matches('…').graphemes(true).all(|g| ["a", "b", c].contains(&g)));
        }
    }

    #[test]
    fn emoji_records_and_long_words_stay_inside_every_width() {
        let mut doc = wrap_doc();
        let long = format!("{}_and_a_very_long_unbroken_identifier_{}", FAMILY.repeat(9), "🇫🇷".repeat(8));
        let tasks = doc.tasks.as_mut().expect("tasks");
        tasks[0].title = Some(format!("impl: {} {long}", "👋\u{1F3FD}".repeat(12)));
        tasks[0].note = Some(format!("waits on {}", "1\u{FE0F}\u{20E3}".repeat(20)));
        tasks[0].criteria = Some(format!("{} {long}", "🇯🇵".repeat(30)));
        tasks[1].title = Some(format!("{} {long}", "❤\u{FE0F}".repeat(25)));
        for w in 20..=60usize {
            for mode in [InspectorMode::Full, InspectorMode::Compact, InspectorMode::Focus] {
                // (focus mode always has a selection)
                for sel in [None, Some("A1·a1")].into_iter().filter(|s| s.is_some() || mode != InspectorMode::Focus) {
                    let frame = wrap_frame(&doc, w, mode, sel);
                    for line in plain_text(&frame) {
                        let line = line.trim_end();
                        assert!(style::text_width(line) < w, "w={w} {mode:?}: {line:?}");
                        assert!(!line.contains("\u{200D}\u{200D}"), "w={w}");
                    }
                }
            }
        }
    }

    fn footer_plain(f: &Footer<'_>, w: usize) -> Vec<String> {
        plain_lines(&footer_lines(f, w))
    }

    #[test]
    fn the_footer_wraps_instead_of_cutting() {
        let mid = ["j/k", "←/→", "d details", "tab", "enter", "m message", "f", "?", "q"];
        let flash = "copied T07 to the clipboard: run the reviewer once the build is green";
        for focus in [false, true] {
            for herdr in [None, Some(false), Some(true)] {
                for flash in [None, Some(flash)] {
                    for w in 20..=200usize {
                        let f = Footer { focus, watching: true, flash, herdr };
                        let lines = footer_plain(&f, w);
                        let dump = lines.join("\n");
                        assert!(flash.is_some() || lines.len() <= 6, "w={w}:\n{dump}");
                        for l in &lines {
                            assert!(l.width() < w, "w={w}: {l:?}\n{dump}");
                            assert!(!l.ends_with('…'), "w={w}: {l:?}\n{dump}");
                        }
                        let text = lines.join(" ");
                        assert!(text.contains("⟳ watching"), "w={w}:\n{dump}");
                        if !focus {
                            for item in mid {
                                assert!(text.contains(item), "w={w}: missing {item}\n{dump}");
                            }
                        }
                        if let Some(flash) = flash {
                            assert!(flowing(&lines).contains(flash), "w={w}:\n{dump}");
                        }
                        if let Some(on) = herdr {
                            let txt = if on { "⟂ herdr" } else { "⟂ herdr off" };
                            let last = lines.last().unwrap();
                            assert!(last.ends_with(txt) && last.width() == w - 1, "w={w}:\n{dump}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_herdr_mark_keeps_two_spaces_from_the_text_before_it() {
        for focus in [false, true] {
            for flash in ["copied T20", "copied T07 to the clipboard: run the reviewer"] {
                for on in [true, false] {
                    let txt = if on { "⟂ herdr" } else { "⟂ herdr off" };
                    for w in 20..=200usize {
                        let f = Footer { focus, watching: true, flash: Some(flash), herdr: Some(on) };
                        let lines = footer_plain(&f, w);
                        let dump = lines.join("\n");
                        for l in &lines {
                            assert!(l.width() < w, "w={w}: {l:?}\n{dump}");
                        }
                        let last = lines.last().unwrap();
                        let before = last.strip_suffix(txt).unwrap_or_else(|| panic!("w={w}:\n{dump}"));
                        assert!(before.is_empty() || before.ends_with("  "), "w={w}: {last:?}\n{dump}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_footer_that_fits_stays_one_line() {
        let browse = |watching, flash, herdr| Footer { focus: false, watching, flash, herdr };
        // wide: the full legend on one line, the indicator at the right
        let wide = footer_plain(&browse(true, None, Some(true)), 160);
        assert_eq!(wide.len(), 1);
        assert!(wide[0].starts_with(" j/k move · ←/→ fold/zoom") && wide[0].ends_with("⟂ herdr"));
        // the shorter legend while that fits (the snapshots' 100 columns)
        let hundred = footer_plain(&browse(false, None, None), 100);
        assert_eq!(hundred, vec![" j/k · ←/→ · d details · tab · enter · m message · f · ? · q"]);
        // the live footer of the owner's 87-column pane
        let live = footer_plain(&browse(true, None, Some(false)), 87);
        assert_eq!(live.len(), 1, "{live:?}");
        assert!(live[0].contains("⟳ watching") && live[0].ends_with("⟂ herdr off"));
        // narrow panes wrap the shorter legend, entries whole
        let narrow = footer_plain(&browse(true, None, Some(false)), 37);
        assert_eq!(
            narrow,
            vec![
                " j/k · ←/→ · d details · tab · enter",
                " m message · f · ? · q  ⟳ watching",
                "                         ⟂ herdr off",
            ]
        );
        let mid = footer_plain(&browse(true, None, Some(false)), 55);
        assert_eq!(mid.len(), 2, "{mid:?}");
    }

    #[test]
    fn tiny_widths_never_panic() {
        let doc = wrap_doc();
        for w in 0..=12 {
            for mode in [InspectorMode::Full, InspectorMode::Compact, InspectorMode::Focus] {
                let _ = wrap_frame(&doc, w, mode, Some("A1·a1"));
                let _ = wrap_frame(&doc, w, mode, None);
            }
        }
    }
}
