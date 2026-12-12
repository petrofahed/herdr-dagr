//! Rows → ANSI frames. Two layouts, both established terminal grammars:
//! `sidecar` (≥ ~146 cols: trace left, attention queue right) folding to
//! `cockpit` (full-width trace). Interactive browsing uses a stable
//! four-row inspector; an explicit detail mode swaps the trace for a
//! focus-plus-context lens above the full card. Renderers are pure functions
//! of (state, width, presentation mode).

use crate::contract::{Attempt, Doc, Task};
use crate::model::{parse_min, Detail, Row, Scene, Seg};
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
        return Some(1 + drawn_rail.width());
    }
    if row.rail == " " {
        Some(1)
    } else {
        Some(1 + drawn_rail.width())
    }
}

/// Draw the row glyph and id. Returns the first column after the id.
fn row_head(line: &mut Line, row: &Row, x: usize) -> usize {
    let (glyph, color) = row.mark();
    let x = line.put(x, &glyph.to_string(), Style { fg: Some(color), bold: row.hot, dim: false, strike: false });
    let name_style = if row.dotted && row.glyph != '»' {
        Style::fg(style::GHOST)
    } else if row.glyph == '»' {
        Style::fg(style::ACCENT)
    } else {
        Style { fg: Some(row.glyph_color), bold: row.hot, dim: false, strike: false }
    };
    line.put(x, &format!(" {}", row.name), name_style.struck(row.struck))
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
    1 + usize::from(name > 0) + name // glyph, gap, recognizable id
}

/// A group's explanation starts this far right of its arrow: the column of
/// its tasks' ids.
const EXPLAIN_INDENT: usize = 4;

/// A group (a top-level one is a phase): a fold arrow, the title, the counts
/// at the right, and under them its explanation inside the rail. Also the
/// column span of the arrow and a space either side, for the mouse.
fn project_line(row: &Row, w: usize, selected: bool) -> (Vec<String>, Option<(usize, usize)>) {
    let limit = w.saturating_sub(1);
    let rail = fit_rail(&row.rail, limit.saturating_sub(12));
    let fold_x = 1 + rail.width();
    let title_x = fold_x + 2;
    let room = limit.saturating_sub(title_x).max(1);
    let title = if row.title.is_empty() { &row.name } else { &row.title };
    let title = [Seg(title.clone(), Style::bold(style::TEXT).struck(row.struck))];
    let status_w = seg_width(&row.status);
    let beside = status_w > 0 && seg_width(&title) + 2 + status_w <= room;

    let mut l = Line::new(w);
    l.put(1, &rail, Style::fg(style::EDGE));
    l.put(fold_x, &format!("{} ", row.glyph), Style::bold(row.mark().1));
    let mut title_lines = wrap_capped(&title, room, room, MAX_FOCUS_BODY_ROWS).into_iter();
    if let Some(segs) = title_lines.next() {
        seg_put(&mut l, title_x, &segs, limit);
    }
    if beside {
        seg_put(&mut l, limit - status_w, &row.status, limit);
    }
    let bg = if selected { Some(style::SEL_BG) } else { None };
    let mut out = vec![l.render(bg, true)];
    let stem = child_stem(row, &rail);
    for segs in title_lines {
        out.push(continuation_line(row, &rail, stem, &[(title_x, &segs, limit)], w, selected));
    }
    if !beside {
        // no room beside the title: the counts take their own lines, broken
        // between them
        let counts: Vec<(&str, Seg)> =
            row.status.iter().filter(|s| s.0 != " · ").map(|s| (" · ", s.clone())).collect();
        for line in pack_units(&counts, room).0 {
            for segs in wrap_capped(&line, room, room, MAX_FOCUS_BODY_ROWS) {
                out.push(continuation_line(row, &rail, stem, &[(title_x, &segs, limit)], w, selected));
            }
        }
    }
    if let Some(text) = &row.explain {
        let x = cap_indent(fold_x + EXPLAIN_INDENT, fold_x, w);
        let width = limit.saturating_sub(x).max(1);
        let segs = [Seg(text.clone(), Style::fg(style::MUTED).struck(row.struck))];
        for segs in wrap_capped(&segs, width, width, MAX_FOCUS_BODY_ROWS) {
            out.push(continuation_line(row, &rail, stem, &[(x, &segs, limit)], w, selected));
        }
    }
    let arrow = row.has_kids.then(|| (fold_x.saturating_sub(1), fold_x + 2));
    (out, arrow)
}

/// The columns every piece row shares: the id, and on the right the status,
/// then the model. A width of zero means the pane has no room for it.
#[derive(Clone, Copy)]
struct Columns {
    name: usize,
    status: usize,
    model: usize,
}

/// Ids up to this width are padded so that titles line up.
const NAME_COLUMN: usize = 6;
/// The status column grows with the pane between these; a longer status
/// wraps inside it.
const STATUS_COLUMN: (usize, usize) = (14, 22);
/// Narrower than this, the state moves from its column to the note.
const STATUS_COLUMN_FROM: usize = 28;
/// Narrower than this, the model leaves the row for the details: there is no
/// room for it beside "working · <Role>".
const MODEL_COLUMN_FROM: usize = 76;
/// Fewer columns than this beside the id, and the title starts below it.
const MIN_TITLE: usize = 8;
/// Narrower than this, a task's open PR leaves its row for the details, with
/// the model: it is the first thing the row gives up.
const PR_FROM: usize = MODEL_COLUMN_FROM;

/// `PR #42` for a row whose task has an open PR, where the pane has room.
fn pr_segs(row: &Row, w: usize) -> Option<Vec<Seg>> {
    (w >= PR_FROM && !row.pr.is_empty()).then(|| vec![Seg(format!("PR {}", row.pr), Style::fg(style::MUTED))])
}

/// The status column's lines: the status words wrapped in `width`, then the
/// open PR, kept whole: beside the last word when it fits, else below.
fn status_lines(row: &Row, width: usize, w: usize) -> Vec<Vec<Seg>> {
    let mut lines = wrap_capped(&row.status, width, width, MAX_FOCUS_BODY_ROWS);
    lines.retain(|l| !l.is_empty());
    let Some(pr) = pr_segs(row, w) else { return lines };
    match lines.last_mut() {
        Some(last) if seg_width(last) + 3 + seg_width(&pr) <= width => {
            last.push(Seg(" · ".into(), Style::fg(style::MUTED)));
            last.extend(pr);
        }
        _ => lines.extend(wrap_capped(&pr, width, width, MAX_FOCUS_BODY_ROWS)),
    }
    lines
}

/// The column widths of a trace `w` wide. Dotted rows come and go with the
/// selection, so they do not size the columns.
fn trace_columns(rows: &[Row], w: usize) -> Columns {
    let pieces = || rows.iter().filter(|r| !r.project && !r.dotted);
    let widest = |f: &dyn Fn(&Row) -> usize| pieces().map(f).max().unwrap_or(0);
    let name = widest(&|r| if r.retry { 0 } else { r.name.width().min(NAME_COLUMN) });
    let pr = |r: &Row| pr_segs(r, w).map_or(0, |pr| 3 + seg_width(&pr));
    let status = widest(&|r| seg_width(&r.status) + pr(r)).min((w / 3).clamp(STATUS_COLUMN.0, STATUS_COLUMN.1));
    let model = widest(&|r| style::text_width(&style::terminal_safe(&r.model)));
    Columns {
        name,
        status: if w < STATUS_COLUMN_FROM { 0 } else { status },
        model: if w < MODEL_COLUMN_FROM { 0 } else { model.min(w / 6) },
    }
}

/// One trace row, whatever its kind. Also returns the column span of the
/// fold control when one was drawn, so a click on it can toggle the fold.
fn trace_row(row: &Row, w: usize, selected: bool, cols: Columns) -> (Vec<String>, Option<(usize, usize)>) {
    if row.project {
        project_line(row, w, selected)
    } else {
        piece_row(row, w, selected, cols)
    }
}

/// A task row: rail, glyph, id and title, with its state and model in the two
/// right columns, then at most one note block (what the state adds and the
/// row's chips) two columns in from the title. Title, state and model each
/// wrap inside their own column; nothing is cut.
fn piece_row(row: &Row, w: usize, selected: bool, cols: Columns) -> (Vec<String>, Option<(usize, usize)>) {
    let limit = w.saturating_sub(1); // the last cell stays empty
    let model_x = limit.saturating_sub(cols.model);
    let status_end = if cols.model > 0 { model_x.saturating_sub(1) } else { limit };
    // rail, glyph and the whole id: the columns never cover them
    let head = 1 + row.rail.width() + head_min_width(row, usize::MAX);

    // where the tree is too deep for the column, the status joins the note
    let status_x = (cols.status > 0 && !row.status.is_empty() && head + 1 + cols.status <= status_end)
        .then(|| status_end - cols.status);
    let status_lines = match status_x {
        Some(_) => status_lines(row, cols.status, w),
        None => Vec::new(),
    };
    let meta_style = Style::dim(style::MUTED).struck(row.struck);
    let model_room = cols.model > 0 && !row.model.is_empty() && head + 1 <= model_x;
    let model_lines = if model_room {
        wrap_capped(&[Seg(row.model.clone(), meta_style)], cols.model, cols.model, MAX_FOCUS_BODY_ROWS)
    } else {
        Vec::new()
    };
    // where the title must stop: left of both columns
    let mut text_limit = limit;
    if cols.model > 0 {
        text_limit = model_x.saturating_sub(1);
    }
    if cols.status > 0 {
        text_limit = status_end.saturating_sub(cols.status + 1);
    }
    let head_limit = status_x.map_or(limit, |x| x.saturating_sub(1));

    let mut l = Line::new(w);
    if row.lit {
        l.put(0, "▍", Style::bold(style::ACCENT));
    }
    let rail_style = if row.dotted { Style::fg(style::GHOST) } else { Style::fg(style::EDGE) };
    let rail = fit_rail(&row.rail, head_limit.saturating_sub(1 + head_min_width(row, 4)));
    let mut x = l.put(1, &rail, rail_style);
    if row.reentry && !rail.is_empty() {
        // the branch lead's last cell becomes ↩ — the loop lives in the rail
        l.put(x - 1, "↩", Style::bold(style::REJECTED));
    }
    let head_x = x;
    x = row_head(&mut l, row, x);
    if !row.retry {
        let pad = cols.name.saturating_sub(row.name.width());
        // padding never takes the room a title needs
        if x + pad + 1 + MIN_TITLE <= text_limit {
            x += pad;
        }
    }
    // the fold chip sits before the title, which must never push it away
    let mut fold_span = None;
    if let Some(f) = &row.fold {
        let fx = x + 1;
        x = seg_put(&mut l, fx, &f.segs, head_limit);
        fold_span = Some((fx, x));
    }

    let title_x = x + 1;
    let title_style = if row.dotted {
        Style::dim(style::GHOST)
    } else if row.title_dim {
        Style::plain_dim()
    } else {
        Style::fg(style::TEXT)
    }
    .struck(row.struck);
    // narrow panes drop a "kind: " prefix that only repeats the kind
    let title = match row.title.split_once(": ") {
        Some((kind, short)) if w < 96 && kind.eq_ignore_ascii_case(&row.kind) => short,
        _ => row.title.as_str(),
    };
    let title = [Seg(title.to_string(), title_style)];
    let room = text_limit.saturating_sub(title_x);
    let word = title[0].0.split_whitespace().map(style::text_width).max().unwrap_or(0);
    let below = limit.saturating_sub(cap_indent(title_x, head_x + 2, w));
    let beside = seg_width(&title) <= room || (room >= MIN_TITLE && (word <= room || word > below));
    let (indent, title_lines) = if row.title.is_empty() {
        (title_x, Vec::new())
    } else if beside {
        (title_x, wrap_capped(&title, room, room, MAX_FOCUS_BODY_ROWS))
    } else {
        // no room beside the id: the title starts on the next line
        let indent = cap_indent(title_x, head_x + 2, w);
        // it keeps left of the columns while they are still wrapping
        let rest = text_limit.max(indent + MIN_TITLE).min(limit).saturating_sub(indent).max(1);
        let wrapped = wrap_capped(&title, rest, rest, MAX_FOCUS_BODY_ROWS);
        // `MIN_TITLE` can push `rest` past `text_limit`: where the title would
        // then run into the status or model beside it, it starts under them
        let covered = wrapped.iter().enumerate().any(|(i, t)| {
            let status = status_lines.get(i + 1).and(status_x);
            let model = model_lines.get(i + 1).map(|m| limit.saturating_sub(seg_width(m)));
            [status, model].into_iter().flatten().any(|x| indent + seg_width(t) >= x)
        });
        let above = if covered { status_lines.len().max(model_lines.len()) } else { 1 };
        let lines = std::iter::repeat_n(Vec::new(), above).chain(wrapped).collect();
        (indent, lines)
    };

    if let Some(segs) = title_lines.first() {
        if !segs.is_empty() {
            seg_put(&mut l, title_x, segs, text_limit);
        }
    }
    if let (Some(sx), Some(segs)) = (status_x, status_lines.first()) {
        seg_put(&mut l, sx, segs, status_end);
    }
    let model_at = |segs: &[Seg]| limit.saturating_sub(seg_width(segs));
    if let Some(segs) = model_lines.first() {
        seg_put(&mut l, model_at(segs), segs, limit);
    }

    // one note block, in the order of how much each part matters
    let mut note: Vec<Seg> = Vec::new();
    let mut add = |segs: &[Seg]| {
        if segs.is_empty() {
            return;
        }
        if note.last().is_some_and(|Seg(s, _)| !s.ends_with(' ')) {
            note.push(Seg(" ".into(), Style::plain()));
        }
        note.extend(segs.iter().cloned());
    };
    if status_x.is_none() {
        add(&row.status);
        if let Some(pr) = pr_segs(row, w) {
            add(&[Seg("·".into(), Style::fg(style::MUTED))]);
            add(&pr);
        }
    }
    add(&row.status_note);
    add(&row.chips);
    if model_lines.is_empty() && !row.model.is_empty() && cols.model > 0 {
        add(&[Seg(row.model.clone(), meta_style)]);
    }
    let note_x = cap_indent(indent + 2, head_x + 2, w);
    let note_lines = if note.is_empty() {
        Vec::new()
    } else {
        let width = limit.saturating_sub(note_x).max(1);
        wrap_capped(&note, width, width, MAX_FOCUS_BODY_ROWS)
    };

    let stem = child_stem(row, &rail);
    let mut out = vec![l.render(if selected { Some(style::SEL_BG) } else { None }, true)];
    let empty: Vec<Seg> = Vec::new();
    for i in 1..title_lines.len().max(status_lines.len()).max(model_lines.len()) {
        let t = title_lines.get(i).unwrap_or(&empty);
        let s = status_lines.get(i).unwrap_or(&empty);
        let m = model_lines.get(i).unwrap_or(&empty);
        let mut pieces = vec![(indent, t.as_slice(), limit)];
        if let (Some(sx), false) = (status_x, s.is_empty()) {
            pieces.push((sx, s.as_slice(), status_end));
        }
        if !m.is_empty() {
            pieces.push((model_at(m), m.as_slice(), limit));
        }
        out.push(continuation_line(row, &rail, stem, &pieces, w, selected));
    }
    let width = limit.saturating_sub(note_x).max(1);
    let under = row
        .under
        .iter()
        .flat_map(|line| wrap_capped(std::slice::from_ref(line), width, width, MAX_FOCUS_BODY_ROWS));
    for segs in note_lines.into_iter().chain(under) {
        out.push(continuation_line(row, &rail, stem, &[(note_x, &segs, limit)], w, selected));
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

fn task_state<'a>(doc: &'a Doc, id: &str) -> &'a str {
    doc.tasks
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .find(|task| task.id.as_deref() == Some(id))
        .and_then(|task| task.state.as_deref())
        .unwrap_or("queued")
}

/// `after A, B` and `unlocks C`: every link of a task, both ways.
fn link_facts(doc: &Doc, task: &Task) -> Vec<String> {
    let mut out = Vec::new();
    let after = task.links();
    if !after.is_empty() {
        out.push(format!("after {}", after.join(", ")));
    }
    let id = task.id.as_deref().unwrap_or("");
    let unlocks: Vec<&str> = doc
        .tasks
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|t| !id.is_empty() && t.links().contains(&id))
        .filter_map(|t| t.id.as_deref())
        .collect();
    if !unlocks.is_empty() {
        out.push(format!("unlocks {}", unlocks.join(", ")));
    }
    out
}

/// The sessions working on a task: what each is doing, its goal and where.
fn member_facts(team: Option<&TeamView>, task_id: &str) -> Vec<String> {
    let members = team.map(|t| t.members.as_slice()).unwrap_or(&[]);
    let mut out = Vec::new();
    for m in members.iter().filter(|m| m.on.iter().any(|t| t == task_id)) {
        out.extend(member_lines(m));
    }
    out
}

fn member_lines(m: &MemberView) -> Vec<String> {
    let mut out = vec![if m.work.is_empty() { m.role.clone() } else { format!("{}: {}", m.role, m.work) }];
    out.extend(m.goal.as_ref().map(|goal| format!("goal {goal}")));
    out.extend(m.place.clone());
    out
}

/// What proves a finished task: the evidence in words, and how far it got.
fn proof_facts(task: &Task, attempt: Option<&Attempt>) -> Vec<(String, Style)> {
    let mut out = Vec::new();
    if let Some(outcome) = attempt.and_then(|a| a.outcome.as_ref()) {
        if task.state.as_deref() == Some("done") {
            let word = outcome.evidence.as_deref().unwrap_or("asserted");
            let (glyph, color) = style::evidence(word);
            let mut text = format!("{glyph} {word}");
            if let Some(receipt) = outcome.receipt.as_deref().filter(|value| !value.is_empty()) {
                text.push_str(&format!(" · {receipt}"));
            }
            out.push((text, Style::fg(color)));
        }
    }
    if let Some(pr) = task.pr_text() {
        out.push((format!("PR {pr}"), Style::fg(style::MUTED)));
    }
    let delivery = task.delivery();
    let proof: Vec<String> = [
        delivery.merged.map(|p| format!("merged {p}")),
        delivery.installed.map(|p| format!("installed {p}")),
        delivery.needs.map(|n| format!("needs {n}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !proof.is_empty() {
        out.push((proof.join(" · "), Style::fg(style::MUTED)));
    }
    out
}

/// When the attempt ran, and for how long.
fn timing(attempt: Option<&Attempt>, now: Option<i64>) -> Option<String> {
    let a = attempt?;
    let clock = |t: &str| t.get(11..16).unwrap_or(t).to_string();
    let start = a.started_at.as_deref()?;
    let from = parse_min(start)?;
    Some(match a.ended_at.as_deref().and_then(|end| Some((end, parse_min(end)?))) {
        Some((end, to)) if to >= from => format!("{}–{} · {}m", clock(start), clock(end), to - from),
        _ => match now {
            Some(now) if now >= from => format!("since {} · {}m", clock(start), now - from),
            _ => format!("since {}", clock(start)),
        },
    })
}

/// The reasons canceled tasks give, each once.
fn canceled_reasons(tasks: &[&Task]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for task in tasks.iter().filter(|t| t.state.as_deref() == Some("canceled")) {
        if let Some(note) = task.note.as_deref().filter(|n| !n.is_empty()) {
            let line = format!("canceled: {note}");
            if !out.contains(&line) {
                out.push(line);
            }
        }
    }
    out
}

/// What is happening to a task right now that its row only names: why it is
/// stuck or failed, or how far the work is.
fn operational_summary(
    doc: &Doc,
    task: &Task,
    attempt: Option<&Attempt>,
    state: &str,
) -> Option<(String, Style)> {
    if matches!(state, "blocked" | "needs_answer") {
        if let Some(unblock) = task.unblock.as_deref().filter(|value| !value.is_empty()) {
            return Some((format!("needs {unblock}"), Style::bold(style::state_color(state))));
        }
        if let Some(reason) = attempt
            .and_then(|a| a.cause.as_ref())
            .and_then(|cause| cause.reason.as_deref())
            .filter(|value| !value.is_empty())
        {
            return Some((reason.to_string(), Style::bold(style::state_color(state))));
        }
    }

    if matches!(state, "failed" | "rejected" | "lost") {
        if let Some(reason) = attempt
            .and_then(|a| a.outcome.as_ref())
            .and_then(|outcome| outcome.reason.as_deref())
            .filter(|value| !value.is_empty())
        {
            return Some((reason.to_string(), Style::bold(style::state_color(state))));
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
            return Some((text, Style::fg(style::WORKING)));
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
                return Some((parts.join(" · "), Style::dim(style::WORKING)));
            }
        }
    }
    None
}

/// The browse dock's least height: a titled rule and one fact.
pub(crate) const INSPECTOR_ROWS: usize = 2;

/// Where the dock's text starts, past the rule's lead-in.
const DOCK_INDENT: usize = 3;

/// `── id · session · times ───`, then what the row does not show, each fact
/// wrapped in full.
fn render_dock(head: &[String], state: &str, facts: Vec<(String, Style)>, width: usize) -> Vec<String> {
    let color = style::state_color(state);
    let mut title = Vec::new();
    for (i, part) in head.iter().enumerate() {
        if i == 0 {
            title.push(Seg(part.clone(), Style::bold(style::TEXT)));
        } else {
            title.push(Seg(" · ".into(), Style::dim(style::MUTED)));
            title.push(Seg(part.clone(), Style::fg(style::MUTED)));
        }
    }
    let indent = DOCK_INDENT.min(width.saturating_sub(1));
    let room = width.saturating_sub(indent).max(1);
    let title = wrap_capped(&title, room, room, MAX_FOCUS_BODY_ROWS);
    let mut out = Vec::new();
    for (i, segs) in title.iter().enumerate() {
        let mut line = Line::new(width);
        if i == 0 && width > DOCK_INDENT {
            line.put(0, "──", Style::fg(color));
        }
        let end = seg_put(&mut line, indent, segs, width);
        if i + 1 == title.len() && end + 1 < width {
            line.put(end + 1, &"─".repeat(width - end - 1), Style::fg(color));
        }
        out.push(line.render(None, true));
    }
    let facts = if facts.is_empty() {
        vec![("nothing more recorded".to_string(), Style::dim(style::MUTED))]
    } else {
        facts
    };
    for (text, style) in facts {
        for segs in wrap_capped(&[Seg(text, style)], room, room, MAX_FOCUS_BODY_ROWS) {
            let mut line = Line::new(width);
            seg_put(&mut line, indent, &segs, width);
            out.push(line.render(None, true));
        }
    }
    out
}

/// Rows the browse dock takes for `key` in a frame `w` wide.
#[cfg(test)]
pub(crate) fn inspector_rows(doc: &Doc, scene: Option<&Scene>, key: Option<&str>, w: usize) -> usize {
    compact_inspector_lines(doc, scene, key, w.saturating_sub(1)).len()
}

/// The browse dock for the selected row (see [`render_dock`]): what the row
/// itself lacks.
pub(crate) fn compact_inspector_lines(
    doc: &Doc,
    scene: Option<&Scene>,
    key: Option<&str>,
    width: usize,
) -> Vec<String> {
    let team = scene.and_then(|s| s.team.as_ref());
    let muted = Style::fg(style::MUTED);
    let text = Style::fg(style::TEXT);
    let Some(key) = key else {
        return render_dock(&["nothing selected".into()], "queued", vec![("j/k selects a row".into(), muted)], width);
    };

    if let Some(id) = key.strip_prefix("project:") {
        if let Some(project) = doc.projects.iter().find(|project| project.id.as_deref() == Some(id)) {
            let state = crate::model::selection_state(doc, key).unwrap_or_else(|| "queued".into());
            let mut facts = Vec::new();
            let explained = scene.is_some_and(|s| s.rows.iter().any(|r| r.key == key && r.explain.is_some()));
            if !explained {
                facts.extend(project.description_text().map(|d| (d.to_string(), text)));
            }
            facts.extend(project.note.as_deref().filter(|n| !n.is_empty()).map(|n| (n.to_string(), text)));
            let tasks = crate::model::tasks_in(doc, id);
            facts.extend(canceled_reasons(&tasks).into_iter().map(|l| (l, muted)));
            for task in &tasks {
                let who = member_facts(team, task.id.as_deref().unwrap_or(""));
                facts.extend(who.into_iter().map(|l| (l, muted)));
            }
            let mut head = vec![project.title.clone().unwrap_or_else(|| id.to_string())];
            head.extend(project.owner.clone().filter(|o| !o.is_empty()));
            return render_dock(&head, &state, facts, width);
        }
    }

    let Some((task, attempt)) = find_selection(doc, key) else {
        return render_dock(
            &["selection unavailable".into()],
            "blocked",
            vec![("reload or choose another row".into(), muted)],
            width,
        );
    };
    let state = crate::model::selection_state(doc, key).unwrap_or_else(|| "invalid".into());
    let task_id = task.id.as_deref().unwrap_or("");
    let display = attempt.and_then(|a| a.id.as_deref()).unwrap_or(if task_id.is_empty() { key } else { task_id });
    let mut head = vec![display.to_string()];
    head.extend(
        attempt.and_then(|a| a.actor.as_deref()).or(task.owner.as_deref()).filter(|s| !s.is_empty()).map(str::to_string),
    );
    head.extend(timing(attempt, doc.generated_at.as_deref().and_then(parse_min)));

    let mut facts: Vec<(String, Style)> = operational_summary(doc, task, attempt, &state).into_iter().collect();
    facts.extend(task.note.as_deref().filter(|n| !n.is_empty()).map(|n| (n.to_string(), text)));
    facts.extend(task.description_text().map(|d| (d.to_string(), muted)));
    // the row drops the model where it has no room for it
    if width + 1 < MODEL_COLUMN_FROM {
        facts.extend(attempt.and_then(|a| a.model.as_deref()).map(|m| (format!("model {m}"), muted)));
    }
    facts.extend(member_facts(team, task_id).into_iter().map(|l| (l, muted)));
    facts.extend(proof_facts(task, attempt));
    facts.extend(link_facts(doc, task).into_iter().map(|l| (l, muted)));
    facts.extend(
        task.criteria.as_deref().filter(|c| !c.is_empty()).map(|c| (format!("criteria {c}"), muted)),
    );
    render_dock(&head, &state, facts, width)
}

pub fn focus_card(
    doc: &Doc,
    key: &str,
    cw: usize,
    hints: Option<&crate::herdr::Hints>,
    messages: &[crate::message::Summary],
    team: Option<&TeamView>,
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
            let mut body: Vec<(String, Style)> = [
                (project.title.as_deref(), Style::fg(style::TEXT)),
                (project.description_text(), Style::fg(style::TEXT)),
                (project.owner.as_deref(), Style::dim(style::MUTED)),
                (project.note.as_deref(), Style::dim(style::MUTED)),
            ]
            .into_iter()
            .filter_map(|(text, text_style)| {
                text.filter(|text| !text.is_empty())
                    .map(|text| (text.to_string(), text_style))
            })
            .collect();
            let tasks = crate::model::tasks_in(doc, id);
            body.extend(canceled_reasons(&tasks).into_iter().map(|l| (l, Style::dim(style::MUTED))));
            for task in &tasks {
                let who = member_facts(team, task.id.as_deref().unwrap_or(""));
                body.extend(who.into_iter().map(|l| (l, Style::dim(style::MUTED))));
            }
            body.extend(run_line(doc));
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
    if let Some(note) = task.note.as_deref() {
        body.push((format!("note {note}"), Style::fg(style::TEXT)));
    }
    if let Some(description) = task.description_text() {
        body.push((description.to_string(), Style::dim(style::MUTED)));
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
    // how far it got, who is on it, and what it hangs together with
    body.extend(proof_facts(task, None));
    let task_id = task.id.as_deref().unwrap_or("");
    body.extend(member_facts(team, task_id).into_iter().map(|l| (l, Style::dim(style::MUTED))));
    body.extend(link_facts(doc, task).into_iter().map(|l| (l, Style::dim(style::MUTED))));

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

    body.extend(run_line(doc));

    // frame it
    let disp = attempt.and_then(|a| a.id.clone()).unwrap_or_else(|| tid.to_string());
    // The STATE word outlasts the attempt number and then the identity.
    let state_up = crate::model::state_word(&state).to_string();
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

/// The run id is a detail: it ends every card.
fn run_line(doc: &Doc) -> Option<(String, Style)> {
    let id = doc.run.as_ref().and_then(|r| r.id.as_deref()).filter(|id| !id.is_empty())?;
    Some((format!("run {id}"), Style::dim(style::MUTED)))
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

fn relation_rows(label: &str, relations: &[(String, String)], width: usize) -> Vec<String> {
    let mut line = Line::new(width);
    let content_x = if width >= 48 { 14 } else { 9.min(width.saturating_sub(1)) };
    line.put(1.min(width), label, Style::dim(style::MUTED));
    if relations.is_empty() {
        line.put(content_x, "· none", Style::dim(style::MUTED));
        return vec![line.render(None, true)];
    }

    let mut out = Vec::new();
    let mut x = content_x;
    for (id, state) in relations {
        let chip = style::text_width(&style::terminal_safe(id)) + 2;
        if x > content_x {
            if x + 2 + chip >= width {
                out.push(std::mem::replace(&mut line, Line::new(width)).render(None, true));
                x = content_x;
            } else {
                x = line.put(x, "  ", Style::plain());
            }
        }
        x = line.put(x, &style::state_glyph(state).to_string(), Style::bold(style::state_color(state)));
        x = line.put(x + 1, &trunc(id, width.saturating_sub(x + 2)), Style::fg(style::TEXT));
    }
    out.push(line.render(None, true));
    out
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
        let inputs = task
            .links()
            .into_iter()
            .map(|id| (id.to_string(), task_state(doc, id).to_string()))
            .collect::<Vec<_>>();
        let outputs = doc
            .tasks
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|candidate| candidate.links().contains(&tid))
            .map(|candidate| {
                (
                    candidate.id.clone().unwrap_or_else(|| "?".into()),
                    candidate.state.clone().unwrap_or_else(|| "queued".into()),
                )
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
        let mut lens = vec![scope_line.render(None, true)];
        lens.extend(relation_rows("inputs", &inputs, width));
        lens.push(lens_connector(inputs.len(), width));
        let selected = lens.len();
        lens.push(selected_lens_row(display, task.title.as_deref().unwrap_or(""), &state, glyph, width));
        lens.push(lens_connector(usize::from(!outputs.is_empty()), width));
        lens.extend(relation_rows("unlocks", &outputs, width));
        return (lens, selected);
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
            let mut lens = vec![scope_line.render(None, true)];
            lens.extend(relation_rows("parent", &inputs, width));
            lens.push(lens_connector(inputs.len(), width));
            let selected = lens.len();
            lens.push(selected_lens_row(
                id,
                project.title.as_deref().unwrap_or("project"),
                &state,
                style::state_glyph(&state),
                width,
            ));
            lens.push(lens_connector(usize::from(!outputs.is_empty()), width));
            lens.extend(relation_rows("contains", &outputs, width));
            return (lens, selected);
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
/// label too long for its row wraps under itself, in full, and who has it
/// moves under the label when it does not fit beside the first line.
/// `capped`, for a pane that cannot hold that, keeps a label to three lines
/// and cuts the name to the room beside the first.
fn queue_panel_lines(scene: &Scene, qw: usize, capped: bool) -> (Vec<String>, Vec<Option<usize>>) {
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
        let short = match item.label.split_once(": ") {
            Some((kind, short)) if kind.eq_ignore_ascii_case(&item.kind) => short,
            _ => item.label.as_str(),
        };
        let room = qw.saturating_sub(x + 2 + 14);
        // under the label, or back at the mark when a long id leaves no room
        let under = if qw.saturating_sub(x + 2) >= 4 { x + 1 } else { 4 };
        let rest = qw.saturating_sub(1 + under);
        let label = [Seg(short.to_string(), Style::fg(style::TEXT))];
        let mut more = Vec::new();
        // where the text of the first line stops
        let mut end = x;
        if short.width() <= room {
            end = l.put(x + 1, short, Style::fg(style::TEXT));
        } else if room >= 4 {
            let max = if capped { 3 } else { 0 };
            let mut wrapped = wrap_capped(&label, room, rest, max).into_iter();
            if let Some(first) = wrapped.next() {
                end = seg_put(&mut l, x + 1, &first, x + 1 + room);
            }
            more.extend(wrapped);
        } else if capped {
            end = l.put(x + 1, &trunc(short, room), Style::fg(style::TEXT));
        } else {
            more = wrap_segs(&label, rest, rest);
        }
        let right = format!("{} {}m", item.who, item.minutes);
        let rx = qw.saturating_sub(right.width() + 1);
        if rx > end {
            l.put(rx, &right, Style::dim(style::MUTED));
        } else if !capped {
            more.extend(wrap_segs(&[Seg(right, Style::dim(style::MUTED))], rest, rest));
        } else {
            // no line more than the label takes
            let age = format!(" {}m", item.minutes);
            let space = qw.saturating_sub(end + 2);
            if space > age.width() + 1 {
                let cut = trunc(&item.who, space - age.width()) + &age;
                l.put(qw - 1 - cut.width(), &cut, Style::dim(style::MUTED));
            }
        }
        lines.push(l.render(None, true));
        owners.push(Some(i));
        for segs in &more {
            let mut c = Line::new(qw);
            seg_put(&mut c, under, segs, qw.saturating_sub(1));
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

/// Where the team block's lines start, past the "team" label.
const TEAM_INDENT: usize = 7;

/// `✻ Writer on K1`, with what is wrong about it. A member the record gives
/// no task says what it is doing instead. The tasks' open PR follows where
/// the pane is wide enough for it on a row too.
fn team_entry(m: &MemberView, w: usize) -> Vec<Seg> {
    let (mark, color) = match m.state {
        "working" | "blocked" => (style::state_glyph(m.state), style::state_color(m.state)),
        // busy by the record only
        _ => ('○', style::MUTED),
    };
    let mut segs = vec![
        Seg(format!("{mark} "), Style::bold(color)),
        Seg(m.role.clone(), Style::fg(style::TEXT)),
    ];
    if !m.on.is_empty() {
        segs.push(Seg(format!(" on {}", m.on.join(", ")), Style::fg(style::TEXT)));
    } else if !m.work.is_empty() {
        segs.push(Seg(format!(": {}", m.work), Style::fg(style::MUTED)));
    }
    if let Some(pr) = m.pr.as_ref().filter(|_| w >= PR_FROM) {
        segs.push(Seg(format!(" · PR {pr}"), Style::fg(style::MUTED)));
    }
    if m.state == "blocked" {
        segs.push(Seg(" · blocked".into(), Style::bold(style::BLOCKED)));
    }
    if let Some(flag) = m.flag {
        segs.push(Seg(format!(" {flag}"), Style::bold(style::REVIEW)));
    }
    segs
}

/// What follows the first entry: the record-only note and the alerts.
fn team_tail(team: &TeamView) -> Vec<Seg> {
    let mut segs = Vec::new();
    if team.record_only {
        segs.push(Seg("team from record only".into(), Style::dim(style::REVIEW)));
    }
    if let Some(alerts) = &team.alerts {
        let failing = alerts.contains("failed") || alerts.contains("no orchestrator");
        let tone = if failing { Style::fg(style::BLOCKED) } else { Style::dim(style::MUTED) };
        segs.push(Seg(alerts.replacen("alerts on · ", "alerts on, ", 1), tone));
    }
    segs
}

/// `first` and the tail on one run of text, `·` between the parts.
fn with_tail(mut first: Vec<Seg>, tail: Vec<Seg>) -> Vec<Seg> {
    for seg in tail {
        if !first.is_empty() {
            first.push(Seg(" · ".into(), Style::dim(style::MUTED)));
        }
        first.push(seg);
    }
    first
}

/// Items one under another at the team indent, each wrapped in full, the
/// first beside the "team" label.
fn team_block(items: &[Vec<Seg>], w: usize) -> Vec<String> {
    let limit = w.saturating_sub(1);
    let indent = cap_indent(TEAM_INDENT, 1, w);
    let room = limit.saturating_sub(indent).max(1);
    let mut out = Vec::new();
    for item in items {
        for segs in wrap_capped(item, room, room, MAX_FOCUS_BODY_ROWS) {
            let mut l = Line::new(w);
            if out.is_empty() {
                seg_put(&mut l, 1, &[Seg("team".into(), Style::bold(style::ACCENT))], limit);
            }
            seg_put(&mut l, indent, &segs, limit);
            out.push(l.render(None, false));
        }
    }
    out
}

/// The team in at most `budget` rows: one entry per active member, then who
/// is idle. At the least detail, or when that does not fit, counts instead
/// (a lone worker is still named).
pub(crate) fn team_section(team: &TeamView, w: usize, budget: usize, less: bool) -> Vec<String> {
    if team.members.is_empty() || budget == 0 {
        return Vec::new();
    }
    let active: Vec<&MemberView> = team.members.iter().filter(|m| m.active).collect();
    let idle: Vec<&str> =
        team.members.iter().filter(|m| !m.active).map(|m| m.role.as_str()).collect();
    let muted = |text: String| Seg(text, Style::dim(style::MUTED));
    if !less {
        let mut items: Vec<Vec<Seg>> = active.iter().map(|m| team_entry(m, w)).collect();
        let tail = team_tail(team);
        match items.first_mut() {
            Some(first) => *first = with_tail(std::mem::take(first), tail),
            None if !tail.is_empty() => items.push(with_tail(Vec::new(), tail)),
            None => {}
        }
        if !idle.is_empty() {
            items.push(vec![muted(format!("idle: {}", idle.join(", ")))]);
        }
        let full = team_block(&items, w);
        if full.len() <= budget {
            return full;
        }
    }
    let mut head = match active.as_slice() {
        [] => Vec::new(),
        [only] => team_entry(only, w),
        many => {
            let flagged = many.iter().filter(|m| m.flag.is_some()).count();
            let mut segs = vec![Seg(format!("{} working", many.len()), Style::fg(style::TEXT))];
            if flagged > 0 {
                segs.push(Seg(format!(" · ⚠ {flagged} to check"), Style::bold(style::REVIEW)));
            }
            segs
        }
    };
    if !idle.is_empty() {
        head = with_tail(head, vec![muted(format!("{} idle", idle.len()))]);
    }
    let mut brief = team_block(&[with_tail(head, team_tail(team))], w);
    brief.truncate(budget);
    brief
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
    /// The toolbar's buttons: every phase open or closed, and one detail
    /// level down or up.
    OpenAll,
    CloseAll,
    Less,
    More,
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
    /// The line of the toolbar above the first row (none in focus mode).
    /// The interactive view keeps it on screen when the header scrolls away.
    pub toolbar: Option<usize>,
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
    /// End of the sidecar's right column (queue and team); 0 where there is
    /// none.
    pub column_end: usize,
    /// Lines carrying an animated mark: while one is on screen, the view
    /// redraws at the animation's pace.
    pub animated: Vec<usize>,
    /// Clickable regions of this frame (mouse support).
    pub hits: Vec<Hit>,
}

/// Rows the purpose draws for `scene` at width `w` within `scene.band_rows`.
pub(crate) fn band_height(scene: &Scene, w: usize) -> usize {
    summary_band(scene, w).len()
}

/// `run.purpose` under the title and the figures, reflowed and whole. Empty
/// without one, at the least detail, and when `scene.band_rows` is zero
/// (hidden, or a prompt is open). Any other budget never shortens it: it only
/// decides whether the header is pinned.
fn summary_band(scene: &Scene, w: usize) -> Vec<String> {
    if scene.band_rows == Some(0) || scene.detail == Detail::Less {
        return Vec::new();
    }
    scene
        .purpose
        .iter()
        .flat_map(|text| text_block(&[Seg(text.clone(), Style::fg(style::TEXT))], 1, 1, w, MAX_FOCUS_BODY_ROWS))
        .collect()
}

/// The run header's two parts: the title (with the zoom breadcrumb) and
/// the meta line (with the data age).
fn title_segs(scene: &Scene) -> Vec<Seg> {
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
    title
}

/// The header's figures: the clock, the counts, and how old the data is.
fn metric_figures(scene: &Scene, stale_min: Option<i64>) -> Vec<Seg> {
    let mut figures: Vec<Seg> = scene
        .run_meta
        .iter()
        .chain(&scene.run_counts)
        .map(|s| {
            let style = if s.ends_with(" blocked") {
                Style::bold(style::BLOCKED)
            } else {
                Style::dim(style::MUTED)
            };
            Seg(s.clone(), style)
        })
        .collect();
    if let Some(s) = stale_min.filter(|&s| s >= 3) {
        figures.push(Seg(format!("⚠ data {s}m old"), Style::bold(style::REVIEW)));
    }
    figures
}

/// Whole figures on one row, `·` between them.
fn join_figures(figures: &[Seg]) -> Vec<Seg> {
    let mut out = Vec::new();
    for (i, figure) in figures.iter().enumerate() {
        if i > 0 {
            out.push(Seg(" · ".into(), Style::dim(style::MUTED)));
        }
        out.push(figure.clone());
    }
    out
}

/// Figures packed onto as few rows as fit: a row breaks only at a `·`,
/// never inside a figure (unless one is wider than the whole row).
fn figure_rows(figures: &[Seg], width: usize) -> Vec<Vec<Seg>> {
    let mut rows: Vec<Vec<Seg>> = Vec::new();
    for figure in figures {
        let fits = rows
            .last()
            .is_some_and(|row| seg_width(&join_figures(row)) + 3 + seg_width(std::slice::from_ref(figure)) <= width);
        match rows.last_mut() {
            Some(row) if fits => row.push(figure.clone()),
            _ => rows.push(vec![figure.clone()]),
        }
    }
    rows.iter().map(|row| join_figures(row)).collect()
}

/// Safety ceiling for the run title and each metrics row.
const HEADER_LINES: usize = MAX_FOCUS_BODY_ROWS;
const BANNER_LINES: usize = 5;

/// The run header: the title on its own lines, then the figures packed onto
/// as few rows as fit.
pub(crate) fn header_lines(scene: &Scene, stale_min: Option<i64>, w: usize) -> Vec<String> {
    let width = w.saturating_sub(2);
    let mut out = text_block(&title_segs(scene), 1, 1, w, HEADER_LINES);
    for row in figure_rows(&metric_figures(scene, stale_min), width) {
        out.extend(text_block(&row, 1, 1, w, HEADER_LINES));
    }
    out
}

/// A toolbar button: the columns it answers to and what a click does.
type Button = (usize, usize, HitTarget);

/// The row above the first phase: `▾▾` opens and `▸▸` closes every phase, at
/// the column of their arrows, and the detail level with its two buttons at
/// the right. Labels go before anything else does on a narrow pane. Each
/// button takes a column either side of its text.
fn toolbar_line(w: usize, phases: bool, detail: Detail) -> (String, Vec<Button>) {
    let limit = w.saturating_sub(1);
    let level = match detail {
        Detail::Less => "less",
        Detail::Normal => "normal",
        Detail::More => "more",
    };
    let (open, close) = (("▾▾", " open all"), ("▸▸", " close all"));
    let ends = |labels: bool| {
        let width = |(icon, label): (&str, &str)| icon.width() + if labels { label.width() } else { 0 };
        if phases {
            1 + width(open) + 2 + width(close)
        } else {
            0
        }
    };
    let forms = [format!("detail {level} "), format!("{level} "), String::new()];
    let buttons = "[−] [+]".width();
    let fits = |labels: bool, word: &str| ends(labels) + 2 + word.width() + buttons <= limit;
    let (labels, word) = [(true, 0), (true, 1), (false, 0), (false, 1)]
        .into_iter()
        .find(|&(labels, form)| fits(labels, &forms[form]))
        .map_or((false, &forms[2]), |(labels, form)| (labels, &forms[form]));

    let muted = Style::dim(style::MUTED);
    let mut l = Line::new(w);
    let mut hits = Vec::new();
    if phases {
        let mut x = 1;
        for ((icon, label), target) in [(open, HitTarget::OpenAll), (close, HitTarget::CloseAll)] {
            let mut end = l.put(x, icon, Style::bold(style::TEXT));
            if labels {
                end = l.put(end, label, muted);
            }
            hits.push((x - 1, end + 1, target));
            x = end + 2;
        }
    }
    let plus = limit.saturating_sub(3);
    let minus = plus.saturating_sub(4);
    l.put(minus.saturating_sub(word.width()), word, muted);
    let button = |on: bool| if on { Style::bold(style::TEXT) } else { muted };
    l.put(minus, "[−]", button(detail != Detail::Less));
    l.put(plus, "[+]", button(detail != Detail::More));
    hits.push((minus.saturating_sub(1), plus, HitTarget::Less));
    hits.push((plus, plus + 4, HitTarget::More));
    (l.render(None, false), hits)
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

pub(crate) fn resume_lines(recovery: &crate::resume::Recovery, disk_error: Option<&str>, w: usize) -> Vec<String> {
    let heading = [Seg("Resume".into(), Style::bold(style::ACCENT))];
    let mut lines = text_block(&heading, 1, 1, w, usize::MAX);
    if let Some(error) = disk_error {
        let notice = [Seg(format!("Disk copy unavailable. {error}"), Style::bold(style::ACCENT))];
        lines.extend(text_block(&notice, 1, 1, w, usize::MAX));
    }
    for text in recovery.lines() {
        lines.extend(text_block(
            &[Seg(text, Style::fg(style::TEXT))], 1, 1, w, usize::MAX,
        ));
    }
    lines
}

pub(crate) fn resume_hint(recovery: &crate::resume::Recovery, disk_unavailable: bool, w: usize) -> Vec<String> {
    let hint = if disk_unavailable {
        "R Resume · disk copy unavailable"
    } else {
        match recovery {
            crate::resume::Recovery::Ready { .. } => "R Resume · RESUME.txt",
            crate::resume::Recovery::Unavailable { attach: Some(_), .. } => "R Resume · attach only",
            crate::resume::Recovery::Unavailable { .. } => "R Resume unavailable",
        }
    };
    text_block(&[Seg(hint.into(), Style::bold(style::ACCENT))], 1, 1, w, usize::MAX)
}

pub fn compose(input: &FrameInput, w: usize) -> Frame {
    compose_with_inspector(input, w, InspectorMode::Full)
}

pub fn compose_with_inspector(input: &FrameInput, w: usize, inspector: InspectorMode) -> Frame {
    let scene = input.scene;
    let sel_row = input.selected.and_then(|s| {
        let rows = &scene.rows;
        rows.iter().position(|r| r.key == s).or_else(|| rows.iter().position(|r| r.alias.as_deref() == Some(s)))
    });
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
    let mut band = summary_band(scene, w);
    let fits = band.len() <= scene.band_rows.unwrap_or(usize::MAX);
    // Focus mode cannot scroll back to a tall band and needs its rows for
    // the lens and the detail: there it is drawn whole or not at all.
    if inspector == InspectorMode::Focus && !fits {
        band.clear();
    }
    let banded = !band.is_empty();
    out.extend(band);
    if scene.recovery_expanded {
        if let Some(recovery) = &scene.recovery {
            out.push(String::new());
            out.extend(resume_lines(recovery, scene.recovery_disk_error.as_deref(), w));
        }
    }
    out.push(String::new()); // spacer
    let mut hits: Vec<Hit> = Vec::new();
    // focus mode shows no phases to open and has no rows to spare
    let toolbar = (inspector != InspectorMode::Focus).then(|| {
        let at = out.len();
        let phases = !input.doc.projects.is_empty();
        let (line, buttons) = toolbar_line(w, phases, scene.detail);
        hits.extend(buttons.into_iter().map(|(x0, x1, target)| Hit { line: at, x0, x1, target }));
        out.push(line);
        at
    });
    // Only a band within its budget pins the header: a taller one, like a
    // run without a band, scrolls with the graph.
    let header_end = if (banded && fits) || scene.recovery_expanded { out.len() } else { 0 };

    let sel = input.selected;
    let mut animated: Vec<usize> = Vec::new();
    let mut column_end = 0;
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
        // The team panel stacks under the queue and scrolls with it.
        let column = |capped: bool| {
            let (mut right, owners) = queue_panel_lines(scene, right_w, capped);
            if let Some(team) = &scene.team {
                let rows = scene.team_rows.unwrap_or(usize::MAX);
                let lines = team_section(team, right_w, rows, scene.detail == Detail::Less);
                if !lines.is_empty() {
                    right.push(String::new());
                    right.extend(lines);
                }
            }
            (right, owners)
        };
        let base = out.len();
        let (mut right, mut queue_owner) = column(false);
        if scene.column_rows.is_some_and(|rows| base + right.len() > rows) {
            (right, queue_owner) = column(true);
        }
        column_end = base + right.len();
        let mut left: Vec<String> = Vec::new();
        let cols = trace_columns(&scene.rows, left_w);
        for (i, r) in scene.rows.iter().enumerate() {
            let moving = scene.anim.filter(|_| r.animates()).map(|step| r.at_step(step));
            let (lines, fold_span) = trace_row(moving.as_ref().unwrap_or(r), left_w, sel == Some(r.key.as_str()), cols);
            let start = base + left.len();
            if moving.is_some() {
                animated.push(start);
            }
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
        // cockpit: full-width trace
        let cols = trace_columns(&scene.rows, w);
        for (i, r) in scene.rows.iter().enumerate() {
            let moving = scene.anim.filter(|_| r.animates()).map(|step| r.at_step(step));
            let (lines, fold_span) = trace_row(moving.as_ref().unwrap_or(r), w, sel == Some(r.key.as_str()), cols);
            let start = out.len();
            if moving.is_some() {
                animated.push(start);
            }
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
            let lines = team_section(team, w, scene.team_rows.unwrap_or(usize::MAX), scene.detail == Detail::Less);
            if !lines.is_empty() {
                out.push(String::new());
                out.extend(lines);
            }
        }
    }
    if !input.watching {
        if let Some(recovery) = &scene.recovery {
            out.push(String::new());
            out.extend(resume_lines(recovery, scene.recovery_disk_error.as_deref(), w));
        }
    }
    let team_end = out.len();
    let card_w = w.saturating_sub(1);
    if inspector == InspectorMode::Compact {
        let detail_start = out.len();
        out.extend(compact_inspector_lines(input.doc, Some(scene), sel, card_w));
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
        let card = focus_card(input.doc, k, card_w, input.herdr, input.messages, scene.team.as_ref());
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

    // The footer is its own section: a blank line in browse mode, the
    // traditional rule under the full and focus cards.
    if inspector == InspectorMode::Compact {
        out.push(String::new());
    } else {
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
    if input.watching {
        if let Some(recovery) = &scene.recovery {
            out.extend(resume_hint(recovery, scene.recovery_disk_error.is_some(), w));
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
    Frame { lines: out, sel_line, sel_end, row_starts, row_end, header_end, toolbar, graph_end, team_end, detail_end, column_end, animated, hits }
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
/// one), otherwise a legend sized to the pane wrapped onto more lines.
/// Nothing in it is cut. The view budgets its rows from this same function.
pub(crate) fn footer_lines(f: &Footer<'_>, w: usize) -> Vec<String> {
    let herdr = f.herdr.map(|on| {
        if on {
            ("⟂ herdr", Style::dim(style::WORKING))
        } else {
            ("⟂ herdr off", Style::dim(style::MUTED))
        }
    });
    // curated, not complete — `?` holds the full list. Every key has a label;
    // a narrower pane gets fewer keys, never bare ones.
    let [full, short, least] = if f.focus {
        [
            "j/k scroll · ctrl-u/d page · d/esc close · enter focus · m message · ? help · q quit",
            "j/k scroll · d/esc close · enter focus · m message · ? help · q quit",
            "j/k scroll · d/esc close · ? help · q quit",
        ]
    } else {
        [
            "j/k move · ←/→ fold/open · e/c open/close all · -/+ detail · enter focus · d details · m message · ? help · q quit",
            "j/k move · ←/→ fold · e/c open/close · -/+ detail · enter focus · d details · ? help · q quit",
            "j/k move · d details · ? help · q quit",
        ]
    };
    for keys in [full, short] {
        if let Some(line) = footer_one_line(f, keys, herdr, w) {
            return vec![line];
        }
    }
    let wrapped = match w {
        80.. => full,
        40.. => short,
        _ => least,
    };
    footer_wrapped(f, wrapped, herdr, w)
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

pub fn help_lines(w: usize) -> Vec<String> {
    let rows = [
        ("j / k", "move the cursor through the trace"),
        ("→ / l", "zoom the trace to the selected branch (a folded row opens first)"),
        ("← / h", "fold the branch · on a folded or leaf row, jump to its parent"),
        ("z", "fold every settled branch — the trace shows what still needs you · again unfolds"),
        ("e / c", "open every phase · close every phase (▾▾ and ▸▸ above the first phase)"),
        ("- / +", "less or more detail: less, normal, more (= too · [−] [+] on that row)"),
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
        ("p", "hide or show the run purpose and the phase notes (also in details)"),
        ("R", "show manual Lead recovery for this run"),
        ("t", "hide or show the team (who works on what, who is idle)"),
        (
            "mouse",
            "click selects · double-click opens or closes: a phase its tasks, a task its details \
             · one click on an arrow, ▾▾, ▸▸, [−] or [+] · wheel moves or scrolls details",
        ),
        ("drag", "select text · copied to the clipboard when you let go"),
        ("?", "toggle this help"),
        ("q / esc", "quit (esc backs out of help, details, and zoom first)"),
    ];
    // the descriptions stand beside their keys; a narrow pane puts them under
    let at = if w >= 48 { 22 } else { 5 };
    let limit = w.saturating_sub(1);
    let width = limit.saturating_sub(at).max(1);
    let muted = Style::dim(style::MUTED);
    let mut out = vec![paint(" keys", Style::bold(style::ACCENT))];
    for (k, v) in rows {
        let mut text = wrap_segs(&[Seg(v.to_string(), muted)], width, width).into_iter();
        let mut head = Line::new(w);
        seg_put(&mut head, 3, &[Seg(k.to_string(), Style::fg(style::TEXT))], limit);
        if at > 5 {
            if let Some(first) = text.next() {
                seg_put(&mut head, at, &first, limit);
            }
        }
        out.push(head.render(None, false));
        for segs in text {
            let mut l = Line::new(w);
            seg_put(&mut l, at, &segs, limit);
            out.push(l.render(None, false));
        }
    }
    out.push(String::new());
    for legend in [
        "marks: ● finished ✻ working ○ not finished ■ blocked ✗ failed × canceled ↩ re-entry ⟲ loop-stub",
        "evidence (in details): ◆ verified ◇ reported ≈ heuristic ! asserted · dotted rows are futures",
    ] {
        out.extend(text_block(&[Seg(legend.to_string(), muted)], 1, 1, w, 0));
    }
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
    fn a_nested_group_branches_off_its_parent_and_feeds_its_own_rail() {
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
            crate::select::plain(&drawn(&scene, &row.key, width, false)[0])
        };

        for width in [20, 78] {
            let root = plain("project:ROOT", width);
            let root_task = plain("ROOT-TASK", width);
            let child = plain("project:CHILD", width);
            let child_task = plain("CHILD-TASK", width);
            let gate = plain("ROOT-GATE", width);
            assert!(root.starts_with(" ▾ Root"), "width={width}: {root:?}");
            assert!(child.starts_with(" ├ ▾ Child"), "width={width}: {child:?}");

            let column = |line: &str, mark: char| {
                line.chars().position(|c| c == mark).unwrap()
            };
            assert_eq!(
                column(&root, '▾'),
                column(&root_task, '├'),
                "width={width}: a later milestone must keep the root rail open"
            );
            assert_eq!(
                column(&root, '▾'),
                column(&child, '├'),
                "width={width}: a child group branches off the parent rail"
            );
            assert_eq!(
                column(&root, '▾'),
                column(&child_task, '│'),
                "width={width}: the parent continuation survives the nested project"
            );
            assert_eq!(
                column(&child, '▾'),
                column(&child_task, '╰'),
                "width={width}: the nested arrow feeds its task rail"
            );
            assert_eq!(
                column(&root, '▾'),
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
        for (key, signal) in [("U", "unclaimed"), ("Q", "waits you")] {
            let row = scene.rows.iter().find(|row| row.key == key).unwrap();
            let rendered = drawn(&scene, &row.key, 99, false).join("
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
        let card = focus_card(&doc, "R", 48, None, &[], None).join("\n");
        assert!(card.contains("R · unclaimed"), "{card}");
        assert!(!card.contains("attempt 1 · failed"), "{card}");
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

        for (key, signal) in [("R", "unclaimed"), ("W", "waiting"), ("Q", "waits you")] {
            let card = focus_card(&doc, key, 48, None, &[], None).join("\n");
            assert!(card.contains(signal), "{key}: {card}");
        }
        let project = focus_card(&doc, "project:P", 48, None, &[], None).join("\n");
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

        let project = focus_card(&doc, "project:P", 19, None, &[], None)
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

    /// The dock of `key` as the browse view draws it: head and facts.
    fn dock_of(doc: &Doc, key: &str, w: usize) -> (String, Vec<String>) {
        let opened = std::collections::HashSet::new();
        let opts = model::ViewOpts { opened: Some(&opened), ..Default::default() };
        let mut scene = model::build(doc, Some(key), None, None, &opts);
        scene.team = team::view(doc, &Live::default());
        let mut lines = plain_lines(&compact_inspector_lines(doc, Some(&scene), Some(key), w - 1));
        let head = lines.remove(0);
        assert!(head.ends_with('─') && head.width() == w - 1, "w={w}: {head:?}");
        let head = head.trim_start_matches(['─', ' ']).trim_end_matches(['─', ' ']).to_string();
        (head, lines.iter().map(|l| l.trim().to_string()).collect())
    }

    #[test]
    fn the_browse_dock_shows_what_the_row_lacks() {
        let doc: Doc = serde_json::from_value(run_like_doc()).unwrap();
        // a folded phase has its explanation here, an open one under its title
        let (head, facts) = dock_of(&doc, "project:survey", 87);
        assert_eq!(head, "1 Survey");
        assert!(facts.join(" ").starts_with("Cooks tell us which dishes"), "{facts:?}");
        let (_, facts) = dock_of(&doc, "project:beta", 87);
        assert!(!facts.join(" ").contains("A few home cooks search"), "{facts:?}");

        let (head, facts) = dock_of(&doc, "P1·a1", 87);
        assert_eq!(head, "P1·a1 · demo-lead · 14:00–14:30 · 30m");
        assert_eq!(facts, ["◆ verified"], "no state, title or model the row already has");
        assert_eq!(dock_of(&doc, "P1·a1", 68).1, ["model opus5.5", "◆ verified"], "too narrow for the column");

        let (_, facts) = dock_of(&doc, "P3·a1", 87);
        assert_eq!(facts, ["R1 review notes applied (abc1234)", "◆ verified", "after P2", "unlocks P4, R1, P5"]);

        let (_, facts) = dock_of(&doc, "W1·a1", 87);
        let text = facts.join("\n");
        for want in [
            "Writer B: Scaling the original recipe into cups",
            "goal Cups for every recipe",
            "F:/work/demo/recipes-beta · claude/demo-beta",
            "unlocks Q1",
        ] {
            assert!(text.contains(want), "{want:?}: {text}");
        }
        assert_eq!(dock_of(&doc, "B1", 87).1[0], "needs owner decides whether guests may search too");
        let (_, facts) = dock_of(&doc, "project:sync", 87);
        assert!(facts.iter().any(|f| f == "canceled: Superseded by the smaller beta plan"), "{facts:?}");
    }

    #[test]
    fn the_details_keep_the_proof_and_every_link_in_every_state() {
        let doc = model::tests::words_doc();
        for (key, wants) in [
            ("MERGED·a1", &["◆ verified", "merged PR #1"][..]),
            ("LIVE·a1", &["◆ verified", "merged PR #1 · installed 0.4.4"][..]),
            ("APPROVE·a1", &["◆ verified", "merged PR #1 · needs approval"][..]),
            ("WAITS", &["after OPEN, PLAIN, K"][..]),
            ("PLAIN·a1", &["unlocks WAITS"][..]),
        ] {
            let (_, facts) = dock_of(&doc, key, 99);
            for want in wants {
                assert!(facts.iter().any(|f| f == want), "{key}: {want:?} not in {facts:?}");
            }
            let card = focus_card(&doc, key, 90, None, &[], None).iter().map(|l| crate::select::plain(l)).collect::<Vec<_>>().join("\n");
            for want in wants {
                assert!(card.contains(want), "{key}: {want:?} not in the card:\n{card}");
            }
            assert!(card.contains("run words"), "the run id is a detail:\n{card}");
        }
    }

    #[test]
    fn the_lens_names_every_neighbour_however_narrow() {
        let doc = model::tests::words_doc();
        let scene = model::build(&doc, Some("WAITS"), None, None, &model::ViewOpts::default());
        for w in [24usize, 40, 90] {
            let (lens, selected) = focus_lens(&doc, &scene, "WAITS", w);
            let lines = plain_lines(&lens);
            let text = lines.join("\n");
            for id in ["OPEN", "PLAIN", "K"] {
                assert!(lines[..selected].iter().any(|l| l.split_whitespace().any(|word| word == id)), "w={w} {id}:\n{text}");
            }
            assert!(!text.contains('+') && lines[selected].contains("WAITS"), "w={w}:\n{text}");
        }
    }

    #[test]
    fn the_browse_dock_wraps_and_never_cuts() {
        let doc = inspector_doc();
        for width in 0usize..=100 {
            let rendered = compact_inspector_lines(&doc, None, Some("BUILD·a1"), width);
            let lines = rendered.iter().map(|l| crate::select::plain(l)).collect::<Vec<_>>();
            assert!(lines.len() >= INSPECTOR_ROWS, "width={width}");
            assert!(lines.iter().all(|l| l.width() == width && !l.contains('\x1b')), "width={width}: {lines:?}");
            assert!(!lines.iter().any(|l| l.contains('…')), "width={width}: {lines:?}");
            if width >= 12 {
                let dense: String = lines.join("").chars().filter(|c| !c.is_whitespace() && *c != '─').collect();
                for want in ["BUILD", "api-dev", "since10:00·30m", "progress3/7", "handlers", "afterPLAN", "unlocksTEST,SHIP"] {
                    assert!(dense.contains(want), "width={width}: {want:?} missing: {lines:#?}");
                }
            }
        }
        // the rule carries the state's colour
        let first = &compact_inspector_lines(&doc, None, Some("BUILD·a1"), 72)[0];
        assert!(first.contains(&format!("\x1b[38;5;{}m──", style::WORKING)), "{first:?}");
        // the whole dock is a drill-down target
        let scene = model::build(&doc, Some("BUILD·a1"), None, None, &model::ViewOpts::default());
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
        let rows = frame.detail_end - frame.team_end;
        assert_eq!(rows, inspector_rows(&doc, Some(&scene), Some("BUILD·a1"), 72));
        assert_eq!(frame.hits.iter().filter(|h| matches!(h.target, HitTarget::Details)).count(), rows);
    }

    /// One row of `scene` as the trace draws it at `w`.
    fn drawn(scene: &model::Scene, key: &str, w: usize, selected: bool) -> Vec<String> {
        let row = scene.rows.iter().find(|r| r.key == key).unwrap_or_else(|| panic!("no row {key}"));
        trace_row(row, w, selected, trace_columns(&scene.rows, w)).0
    }

    fn column_of(text: &str, needle: &str) -> usize {
        let byte = text.find(needle).unwrap_or_else(|| panic!("missing {needle:?} in {text:?}"));
        text[..byte].width()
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
                model::build(&doc, None, None, None, &model::ViewOpts { zoom: None, folded: Some(&folded), ..Default::default() });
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
    fn the_purpose_follows_the_figures_as_one_reflowed_paragraph() {
        let one = plain_lines(&band_lines(&band_doc(Some("Ship saved searches.")), 120, None));
        assert_eq!(one[..4], [" Band run", " 1 working", " Ship saved searches.", ""]);
        let two = plain_lines(&band_lines(
            &band_doc(Some("Ship saved searches.\r\nAPI first, then the UI.")),
            120,
            None,
        ));
        assert_eq!(two[2], " Ship saved searches. API first, then the UI.", "CRLF joins without a stray \\r");
        let hostile = plain_lines(&band_lines(&band_doc(Some("a\u{1b}[31mb")), 120, None));
        assert_eq!(hostile[2], " a\\x1b[31mb", "purpose is escaped like titles");
    }

    #[test]
    fn the_purpose_wraps_to_width_and_is_never_cut() {
        let doc = band_doc(Some(&"long purpose words ".repeat(20)));
        for w in [20usize, 28, 40, 72, 96] {
            let lines = plain_lines(&band_lines(&doc, w, None));
            let end = lines.iter().position(String::is_empty).expect("spacer");
            let purpose = &lines[2..end];
            assert!(purpose.len() > 1, "w={w}: {purpose:#?}");
            for line in purpose {
                assert!(line.width() <= w - 1 && !line.contains('…'), "w={w}: {line:?}");
                assert!([" long", " purpose", " words"].iter().any(|s| line.starts_with(s)), "w={w}: {line:?}");
            }
        }
    }

    #[test]
    fn a_row_budget_never_shortens_the_purpose_and_zero_hides_it() {
        let doc = band_doc(Some("Why.\nHow."));
        let full = plain_lines(&band_lines(&doc, 120, None));
        for budget in [1, 2, 4, 40] {
            assert_eq!(plain_lines(&band_lines(&doc, 120, Some(budget))), full, "budget={budget}");
        }
        let none = plain_lines(&band_lines(&doc, 120, Some(0)));
        assert_eq!(none[2], "", "a zero budget draws no purpose");
        // without a purpose there is nothing to budget
        let plain = band_doc(None);
        assert_eq!(band_lines(&plain, 120, None), band_lines(&plain, 120, Some(0)));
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
    fn the_team_is_who_works_on_what_then_who_is_idle() {
        let doc = team_doc();
        let live = team_live(&[("w1:p1", "working"), ("w1:p2", "working")]);
        let f = team_frame(&doc, &live, 81, InspectorMode::Compact, None);
        assert_eq!(
            team_plain(&f),
            vec!["", " team  ✻ Lead: Coordinating", "       ✻ Writer on build", "       idle: Verifier"]
        );
        // goal, folder and branch are details, not the list
        let text = team_plain(&f).join("\n");
        assert!(!text.contains("Goal") && !text.contains("claude/writer"), "{text}");

        // Without Herdr the record alone decides: the writer's attempt is
        // working, the others are idle.
        let record = team_plain(&team_frame(&doc, &Live::default(), 81, InspectorMode::Compact, None));
        assert_eq!(record, ["", " team  ✻ Writer on build", "       idle: Lead, Verifier"]);

        let blocked = team_frame(&doc, &team_live(&[("w1:p1", "blocked")]), 81, InspectorMode::Compact, None);
        assert_eq!(team_plain(&blocked)[1], " team  ■ Lead: Coordinating · blocked");
        assert!(blocked.lines[blocked.graph_end + 1].contains("\x1b[1m\x1b[38;5;203m■"));

        // Two failed reads: the first line says the team is from the record.
        let failed = Live { record_only: true, ..Live::default() };
        let f = team_frame(&doc, &failed, 81, InspectorMode::Compact, None);
        assert_eq!(team_plain(&f)[1], " team  ✻ Writer on build · team from record only");
    }

    #[test]
    fn the_first_team_line_carries_the_alert_status_only_when_alerts_are_on() {
        let doc = team_doc();
        let mut view = team::view(&doc, &team_live(&[("w1:p2", "working")])).unwrap();
        let first = |view: &TeamView| plain_lines(&team_section(view, 120, 9, false))[0].clone();
        assert_eq!(first(&view), " team  ✻ Writer on build");
        view.alerts = Some("alerts on · 2 sent · last 22:10 stopped f7274e".into());
        assert_eq!(first(&view), " team  ✻ Writer on build · alerts on, 2 sent · last 22:10 stopped f7274e");
        view.alerts = Some("alerts: no orchestrator".into());
        assert_eq!(first(&view), " team  ✻ Writer on build · alerts: no orchestrator");
        // with nobody working the status still shows
        for member in &mut view.members {
            member.active = false;
        }
        assert_eq!(
            plain_lines(&team_section(&view, 120, 9, false)),
            [" team  alerts: no orchestrator", "       idle: Lead, Writer, Verifier"]
        );
    }

    fn plain_text(frame: &Frame) -> Vec<String> {
        plain_lines(&frame.lines)
    }

    #[test]
    fn team_flags_mismatches_and_keeps_the_flag_whole() {
        let doc = team_doc();
        let live = team_live(&[("w1:p1", "idle"), ("w1:p2", "idle")]);
        let plain = team_plain(&team_frame(&doc, &live, 81, InspectorMode::Compact, None));
        assert_eq!(plain[1], " team  ○ Writer on build ⚠ record says working");
        for w in [20usize, 30, 40] {
            let view = team::view(&doc, &live).unwrap();
            for less in [false, true] {
                let text = flowing(&plain_lines(&team_section(&view, w, 9, less)));
                assert!(text.contains("⚠ record says working"), "w={w} less={less}: {text}");
            }
        }

        let mut raw = team::tests::team_doc();
        raw["team"][2]["pane"] = serde_json::json!("w1:p3");
        let doc: Doc = serde_json::from_value(raw).unwrap();
        let live = team_live(&[("w1:p1", "working"), ("w1:p3", "working")]);
        let plain = team_plain(&team_frame(&doc, &live, 81, InspectorMode::Compact, None));
        assert!(plain.contains(&"       ✻ Verifier ⚠ not in record".to_string()), "{plain:#?}");
        assert!(plain.contains(&" team  ✻ Lead: Coordinating".to_string()), "the lead coordinates: {plain:#?}");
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
            for line in team_section(&view, w, usize::MAX, false) {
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
        assert!(wide.iter().all(|l| !l.contains('…')), "{wide:#?}");
    }

    // ── a task's open PR ────────────────────────────────────────────

    fn pr_raw() -> serde_json::Value {
        serde_json::json!({
            "dagr": 3,
            "run": {"id": "prs", "title": "Pull requests"},
            "tasks": [
                {"id": "W1", "title": "Write the parser", "kind": "impl", "state": "working", "pr": "#42",
                 "attempts": [{"id": "W1·a1", "n": 1, "state": "working", "actor": "w-1", "model": "m·high"}]},
                {"id": "W2", "title": "Write the guide", "kind": "docs", "state": "done",
                 "pr": "https://git.example.com/acme/demo/pull/7", "attempts": [
                    {"id": "W2·a1", "n": 1, "state": "failed", "outcome": {"result": "failed", "evidence": "verified"}},
                    {"id": "W2·a2", "n": 2, "state": "done",
                     "cause": {"type": "followup", "ref": "W2·a1", "reason": "fix the links"},
                     "outcome": {"result": "done", "evidence": "verified"}}]},
                {"id": "M1", "title": "Ship the parser", "kind": "impl", "state": "done", "pr": "#9",
                 "delivery": {"merged": "#9"}, "attempts": [
                    {"id": "M1·a1", "n": 1, "state": "done", "outcome": {"result": "done", "evidence": "verified"}}]},
                {"id": "L1", "title": "Tidy the examples", "kind": "docs", "state": "queued",
                 "pr": "https://git.example.com/acme/a-rather-long-repository-name/merge_requests/1234567"}
            ],
            "team": [
                {"role": "Writer", "agent": "w-1", "task": "W1"},
                {"role": "Editor", "task": "W2"},
                {"role": "Shipper", "task": "M1"}
            ]
        })
    }

    /// The key of the row that stands for task `id`.
    fn task_key(scene: &model::Scene, id: &str) -> String {
        scene.rows.iter().find(|r| r.task_id == id && !r.retry && !r.dotted).expect("task row").key.clone()
    }

    #[test]
    fn a_task_row_shows_its_open_pr_after_the_status_until_merged() {
        let doc: Doc = serde_json::from_value(pr_raw()).unwrap();
        let scene = model::build(&doc, None, None, None, &model::ViewOpts::default());
        let lines = |id: &str| plain_lines(&drawn(&scene, &task_key(&scene, id), 120, false));
        let w1 = lines("W1");
        let at = |needle: &str| w1.iter().find_map(|l| l.contains(needle).then(|| column_of(l, needle)));
        assert!(at("working · Writer").is_some() && at("PR #42").is_some(), "{w1:#?}");
        assert!(at("PR #42") >= at("working"), "the PR follows the status in its column: {w1:#?}");
        assert!(lines("W2").join("\n").contains("PR #7"), "a link ending in /pull/<n> shows as #n");
        let with_pr: Vec<&Row> = scene.rows.iter().filter(|r| r.task_id == "W2" && !r.pr.is_empty()).collect();
        assert_eq!(with_pr.len(), 1, "the PR is on the task's own row, not on its tries");
        assert!(!with_pr[0].retry);
        let m1 = lines("M1").join("\n");
        assert!(m1.contains("merged") && !m1.contains("PR"), "merged shows instead of the PR: {m1}");
    }

    #[test]
    fn a_narrow_pane_drops_the_pr_first_and_keeps_the_row_whole() {
        let doc: Doc = serde_json::from_value(pr_raw()).unwrap();
        let scene = model::build(&doc, None, None, None, &model::ViewOpts::default());
        let mut raw = pr_raw();
        for task in raw["tasks"].as_array_mut().unwrap() {
            task.as_object_mut().unwrap().remove("pr");
        }
        let bare: Doc = serde_json::from_value(raw).unwrap();
        let bare = model::build(&bare, None, None, None, &model::ViewOpts::default());
        let w1 = task_key(&scene, "W1");
        for w in 20..=200 {
            let cols = trace_columns(&scene.rows, w);
            for row in &scene.rows {
                let drawn = plain_lines(&trace_row(row, w, false, cols).0);
                for line in &drawn {
                    assert!(line.trim_end().width() < w, "w={w} {}: writes the last cell: {line:?}", row.key);
                }
                if row.key == w1 {
                    let text = drawn.join("\n");
                    assert!(text.contains("W1") && text.contains("working"), "w={w}: {text}");
                    assert_eq!(text.contains("PR #42"), w >= PR_FROM, "w={w}: {text}");
                }
                if w < PR_FROM {
                    let plain_row = bare.rows.iter().find(|r| r.key == row.key).unwrap();
                    let without = plain_lines(&trace_row(plain_row, w, false, trace_columns(&bare.rows, w)).0);
                    assert_eq!(drawn, without, "w={w} {}: too narrow for the PR, the row is as before", row.key);
                }
            }
        }
    }

    #[test]
    fn the_details_name_the_pr_in_full_and_keep_it_once_merged() {
        let doc: Doc = serde_json::from_value(pr_raw()).unwrap();
        let scene = model::build(&doc, None, None, None, &model::ViewOpts::default());
        for (id, wants) in [
            ("W1", &["PR #42"][..]),
            ("W2", &["PR https://git.example.com/acme/demo/pull/7"][..]),
            ("M1", &["PR #9", "merged #9"][..]),
        ] {
            let key = task_key(&scene, id);
            let (_, facts) = dock_of(&doc, &key, 99);
            let card = focus_card(&doc, &key, 90, None, &[], None)
                .iter()
                .map(|l| crate::select::plain(l))
                .collect::<Vec<_>>()
                .join("\n");
            for want in wants {
                assert!(facts.iter().any(|f| f == want), "{id}: {want:?} not in {facts:?}");
                assert!(card.contains(want), "{id}: {want:?} not in the card:\n{card}");
            }
        }
    }

    #[test]
    fn a_team_line_names_the_open_pr_of_the_member_task() {
        let doc: Doc = serde_json::from_value(pr_raw()).unwrap();
        let view = team::view(&doc, &Live::default()).unwrap();
        assert_eq!(
            plain_lines(&team_section(&view, 120, 9, false)),
            [" team  ✻ Writer on W1 · PR #42", "       idle: Editor, Shipper"]
        );
        let pr = |role: &str| view.members.iter().find(|m| m.role == role).unwrap().pr.clone();
        assert_eq!(pr("Editor"), None, "an idle line names no task, so no PR");
        assert_eq!(pr("Shipper"), None, "a merged task has no open PR");
    }

    #[test]
    fn a_team_line_shows_only_the_pr_of_the_tasks_it_names() {
        let working = |id: &str, actor: &str, pr: Option<&str>| {
            let mut t = serde_json::json!({"id": id, "title": id, "kind": "impl", "state": "working",
                "attempts": [{"id": format!("{id}·a1"), "n": 1, "state": "working", "actor": actor}]});
            if let Some(pr) = pr {
                t["pr"] = pr.into();
            }
            t
        };
        let doc: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 3,
            "run": {"id": "names"},
            "tasks": [
                {"id": "T1", "title": "T1", "kind": "impl", "state": "queued", "pr": "#1"},
                working("T2", "b-1", None),
                working("T3", "c-1", Some("https://git.example.com/acme/demo/pull/3/files")),
                working("T4", "c-1", Some("#3")),
                working("T5", "d-1", Some("#5")),
                working("T6", "d-1", Some("#6"))
            ],
            "team": [
                {"role": "B", "agent": "b-1", "task": "T1"},
                {"role": "C", "agent": "c-1"},
                {"role": "D", "agent": "d-1"}
            ]
        }))
        .unwrap();
        let view = team::view(&doc, &Live::default()).unwrap();
        assert_eq!(
            plain_lines(&team_section(&view, 120, 9, false)),
            [" team  ✻ B on T2", "       ✻ C on T3, T4 · PR #3", "       ✻ D on T5, T6"],
            "B's own task T1 is not on its line; D's two tasks have two PRs"
        );
        // too narrow for a PR on a row, too narrow on the team line
        let narrow = plain_lines(&team_section(&view, 30, 9, false)).join("\n");
        assert!(narrow.contains("C on T3, T4") && !narrow.contains("PR"), "{narrow}");
    }

    #[test]
    fn a_pr_without_a_number_takes_one_short_label_and_the_details_take_it_in_full() {
        let mut raw = pr_raw();
        raw["tasks"][0]["pr"] = " #42 ".into();
        let doc: Doc = serde_json::from_value(raw).unwrap();
        let scene = model::build(&doc, None, None, None, &model::ViewOpts::default());
        let l1 = plain_lines(&drawn(&scene, &task_key(&scene, "L1"), 120, false));
        assert_eq!(l1.len(), 1, "{l1:#?}");
        assert!(l1[0].contains("unclaimed · PR ↗") && !l1[0].contains("git.example"), "{l1:#?}");
        let (_, facts) = dock_of(&doc, &task_key(&scene, "L1"), 120);
        let full = "PR https://git.example.com/acme/a-rather-long-repository-name/merge_requests/1234567";
        assert!(facts.iter().any(|f| f == full), "{facts:?}");
        // spaces around the value are not part of it
        let (_, facts) = dock_of(&doc, &task_key(&scene, "W1"), 99);
        assert!(facts.iter().any(|f| f == "PR #42"), "{facts:?}");
        assert!(plain_lines(&drawn(&scene, &task_key(&scene, "W1"), 120, false)).join("\n").contains("PR #42"));
    }

    fn member(role: &str, active: bool) -> MemberView {
        MemberView {
            role: role.into(),
            agent: String::new(),
            state: if active { "working" } else { "idle" },
            active,
            work: String::new(),
            on: active.then(|| format!("{role}1")).into_iter().collect(),
            flag: None,
            goal: active.then(|| "g".to_string()),
            place: active.then(|| "f · b".to_string()),
            pr: None,
        }
    }

    #[test]
    fn a_team_that_does_not_fit_becomes_counts() {
        let members = vec![member("A", true), member("C", false), member("B", true), member("D", false)];
        let view = TeamView { members, record_only: false, alerts: None };
        let at = |budget, less| plain_lines(&team_section(&view, 60, budget, less));
        let full = [" team  ✻ A on A1", "       ✻ B on B1", "       idle: C, D"];
        let counts = [" team  2 working · 2 idle"];
        assert_eq!(at(9, false), full);
        assert_eq!(at(3, false), full);
        assert_eq!(at(2, false), counts);
        assert_eq!(at(9, true), counts);
        assert!(at(0, false).is_empty());
        // one worker is named even in the short form
        let lone = TeamView { members: vec![member("A", true), member("C", false)], ..view };
        assert_eq!(plain_lines(&team_section(&lone, 60, 1, false)), [" team  ✻ A on A1 · 1 idle"]);
    }

    #[test]
    fn the_attention_queue_wraps_in_full_and_nothing_draws_over_it() {
        let short = "Open the beta to cooks and their families next week";
        let long = [short; 5].join(" ");
        // the id, the title and who unblocks it, short and long
        for id in ["B1", "B1-plum-jam-for-the-whole-street"] {
            for title in ["Pick plums", short, &long] {
                for unblock in ["Ada", "owner decides whether guests may search too", &"quince ".repeat(20)] {
                    let unblock = unblock.trim();
                    let doc: Doc = serde_json::from_value(serde_json::json!({"dagr": 3, "run": {"id": "jam"},
                        "tasks": [{"id": id, "title": title, "kind": "impl", "state": "blocked",
                            "unblock": unblock, "deps": []}]}))
                    .unwrap();
                    for w in [FOLD_WIDTH, 150, 160, 200, 240] {
                        let frame = team_frame(&doc, &Live::default(), w, InspectorMode::Compact, None);
                        let right: Vec<String> = frame.lines[..frame.graph_end]
                            .iter()
                            .map(|l| crate::select::slice(&crate::select::plain(l), w - QUEUE_W, w))
                            .collect();
                        let queue = right.iter().position(|l| l.starts_with(" attention")).expect("queue");
                        let text = flowing(&right[queue..]);
                        let at = format!("w={w} id={id}: {:#?}", &right[queue..]);
                        // every word whole and once: nothing lost, glued or cut
                        let mut drawn: Vec<&str> = text.split_whitespace().collect();
                        let expected = format!("attention 1 need eyes ■ {id} {title} → {unblock} 0m");
                        let mut wanted: Vec<&str> = expected.split_whitespace().collect();
                        // and the label and the name each read in order
                        for part in [title, unblock] {
                            let words: Vec<&str> = part.split_whitespace().collect();
                            let read: Vec<&str> = drawn.iter().copied().filter(|t| words.contains(t)).collect();
                            assert_eq!(read, words, "{at}");
                        }
                        drawn.sort_unstable();
                        wanted.sort_unstable();
                        assert_eq!(drawn, wanted, "{at}");
                    }
                }
            }
        }
    }

    /// The queue's lines of a sidecar frame whose right column may reach
    /// `rows` frame lines, and where that column ends.
    fn queue_at(doc: &Doc, w: usize, rows: Option<usize>) -> (Vec<String>, usize) {
        let mut scene = model::build(doc, None, None, None, &model::ViewOpts::default());
        scene.column_rows = rows;
        let input = FrameInput { doc, scene: &scene, selected: None, banner: None, flash: None, stale_min: None,
            watching: false, herdr: None, herdr_link: None, prompt: None, messages: &[] };
        let frame = compose_with_inspector(&input, w, InspectorMode::Compact);
        let right: Vec<String> = frame.lines[..frame.column_end]
            .iter()
            .map(|l| crate::select::slice(&crate::select::plain(l), w - QUEUE_W, w).trim_end().to_string())
            .collect();
        let queue = right.iter().position(|l| l.starts_with(" attention")).expect("queue");
        (right[queue..].to_vec(), frame.column_end)
    }

    #[test]
    fn a_queue_too_tall_for_the_pane_caps_its_entries_and_still_draws_over_nothing() {
        let title = "Open the beta to cooks and their families next week ".repeat(5);
        let long = "owner decides whether guests may search too";
        let run = |id: &str, title: &str, unblock: &str| -> Doc {
            serde_json::from_value(serde_json::json!({"dagr": 3, "run": {"id": "jam"},
                "tasks": [{"id": id, "title": title.trim(), "kind": "impl", "state": "blocked",
                    "unblock": unblock, "deps": []}]}))
            .unwrap()
        };
        for id in ["B1", "B1-plum-jam-for-the-whole-street"] {
            for title in ["Pick plums", "Open the beta to cooks and their families next week", &title] {
                for w in [FOLD_WIDTH, 160, 240] {
                    let doc = run(id, title, long);
                    let (full, end) = queue_at(&doc, w, None);
                    // a column that fits is drawn in full
                    assert_eq!(queue_at(&doc, w, Some(end)).0, full, "w={w}");
                    let (capped, capped_end) = queue_at(&doc, w, Some(end - 1));
                    let at = format!("w={w} id={id}: {capped:#?}");
                    assert!(capped_end < end, "{at}");
                    // three lines at most, and none added for a long name
                    let (short, _) = queue_at(&run(id, title, "Ada"), w, Some(0));
                    assert_eq!(capped.len(), short.len(), "{at}");
                    assert!(capped.len() <= 1 + 3, "{at}");
                    assert_eq!(capped[2..], short[2..], "{at}");
                    // the label is whole beside the name: the name is cut
                    // to the room that is left, never drawn over the label
                    let label = short[1].split('→').next().unwrap().trim_end();
                    let Some(rest) = capped[1].strip_prefix(label) else { panic!("{at}") };
                    if !rest.is_empty() {
                        assert!(rest.starts_with(' '), "{at}");
                        let name = rest.trim().strip_suffix(" 0m").unwrap_or_else(|| panic!("{at}"));
                        let whole = format!("→ {long}");
                        assert!(name == whole || whole.starts_with(name.trim_end_matches('…')), "{at}");
                    }
                }
            }
        }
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
        let heading = right.iter().position(|l| l == " team  ✻ Lead: Coordinating").expect("team heading");
        assert!(heading > attention + 1, "{right:#?}");
        assert_eq!(right[heading - 1], "", "a blank row separates the queue and the team");
        assert_eq!(right[heading + 1], "       ✻ Writer on build");
        assert_eq!(right[heading + 2], "       idle: Verifier");

        // The team adds rows and no click targets.
        let mut bare = doc;
        bare.team = None;
        let without = team_frame(&bare, &live, w, InspectorMode::Compact, None);
        assert_eq!(with.hits.len(), without.hits.len());
        // Focus mode gives the screen to the selected item.
        let focus = team_frame(&team_doc(), &live, 120, InspectorMode::Focus, None);
        assert_eq!(focus.team_end, focus.graph_end);
        assert!(plain_lines(&focus.lines).iter().all(|l| !l.starts_with(" team  ")));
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
        assert_eq!(section.len(), 4, "blank, Lead, Writer, who is idle");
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
        assert_eq!(team_plain(&record), ["", " team  idle: Lead, Writer, Reviewer"]);
        // Herdr says both panes are working; A1 is still queued, so the
        // writer is not in the record, while the lead is the orchestrator.
        let live = team_live(&[("w2:p1", "working"), ("w2:p2", "working")]);
        let f = team_frame(&doc, &live, 72, InspectorMode::Full, None);
        assert_eq!(
            team_plain(&f),
            [
                "",
                " team  ✻ Lead: Dispatching the API writer",
                "       ✻ Writer: Reading the brief ⚠ not in record",
                "       idle: Reviewer",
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
            // (its row's status sits at the end of the first title line)
            assert!(dense.replace("waitsA1", "").contains("数据迁移计划和验证步骤说明🚀launch"), "w={w}: {dump}");
            for want in [
                "Saved searches for the whole app, shipped in three phases",
                "the file is locked by another process",
                "We add saved searches so people can come back to a query without typing it again.",
                "Phase 1: API",
                "with paging.",
                "We show saved searches in the sidebar and let people rename them.",
                "store saved searches in the database with an owner column",
                "sidebar list with rename and delete actions for every saved search",
            ] {
                // a title shares its first line with the right columns, so
                // its words read in order with the columns between
                let mut rest = all.as_str();
                let found = want.split(' ').all(|word| match rest.find(word) {
                    Some(at) => {
                        rest = &rest[at + word.len()..];
                        true
                    }
                    None => false,
                });
                assert!(found, "w={w}: missing {want:?}\n{dump}");
            }
            for want in [
                "✻ Lead: Coordinating the API writer and the sidebar writer",
                "Writer on A1 ⚠ record says working",
                "✻ Helper: Reading the search page code ⚠ not in record",
                "idle: Verifier",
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
        // a phase's explanation hangs inside its rail, at the task id column
        let at = plain.iter().position(|l| l.contains("We store saved")).expect(&dump);
        for line in &plain[at..at + 2] {
            assert!(line.starts_with(" │   ") && !line[" │   ".len()..].starts_with(' '), "{dump}");
        }
        // the wrapped A1 row: the state on its first line, the title hanging
        // under itself
        let head = plain.iter().position(|l| l.contains("A1 store")).expect(&dump);
        let col = column_of(&plain[head], "store");
        assert!(plain[head].contains("working"), "{dump}");
        assert_eq!(column_of(&plain[head + 1], plain[head + 1].trim_start_matches([' ', '│'])), col, "{dump}");
        // the selected wrapped row is one block for the viewport and clicks
        let frame = wrap_frame(&doc, 37, InspectorMode::Compact, Some("A1·a1"));
        let (first, end) = (frame.sel_line.unwrap(), frame.sel_end.unwrap());
        assert!(end - first >= 3, "A1 wraps: {first}..{end}");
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
                let lines = plain_lines(&team_section(&team, w, budget, false));
                assert!(lines.len() <= budget, "w={w} budget={budget}: {lines:#?}");
                for line in &lines {
                    assert!(line.width() < w, "w={w}: {line:?}");
                }
            }
            let mut scene = model::build(&doc, None, None, None, &model::ViewOpts::default());
            let full = summary_band(&scene, w).len();
            for budget in 0..=full + 1 {
                scene.band_rows = Some(budget);
                let band = plain_lines(&summary_band(&scene, w));
                assert_eq!(band.len(), if budget == 0 { 0 } else { full }, "w={w} budget={budget}: {band:#?}");
                assert_eq!(band.len(), band_height(&scene, w));
                assert!(!band.iter().any(|l| l.contains('…')), "w={w} budget={budget}: {band:#?}");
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
        let more = model::ViewOpts { detail: model::Detail::More, ..Default::default() };
        let doc = f12_doc();
        let task = &doc.tasks.as_ref().unwrap()[1];
        let note = task.note.clone().unwrap();
        let criteria = task.criteria.clone().unwrap();
        let dense = |t: &str| t.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        for w in [37usize, 55] {
            for mode in [InspectorMode::Full, InspectorMode::Compact] {
                let scene = model::build(&doc, Some("F12OWNER·a1"), None, None, &more);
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
                    assert!(plain.iter().any(|l| l.contains("F12OWNER·a1") && l.contains("working")), "w={w}: card label");
                    assert!(plain.iter().any(|l| l.contains("[m] message orchestrator")), "w={w}: action");
                }
                let text = dense(&flowing(graph));
                assert!(text.contains(&dense(&note)), "w={w}: note\n{dump}");
                // the note starts under "after F11" and keeps its column
                let after = graph.iter().position(|l| l.contains("after F11")).expect(&dump);
                let col = column_of(&graph[after], "after");
                for line in &graph[after + 1..] {
                    let text = line.trim_start_matches([' ', '│']);
                    assert_eq!(column_of(line, text), col, "w={w}: {line:?}\n{dump}");
                }
                if mode == InspectorMode::Full {
                    let card = dense(&flowing(&plain[frame.graph_end..]).replace('│', " "));
                    assert!(card.contains(&dense(&criteria)), "w={w}: criteria\n{dump}");
                }
                for line in graph {
                    assert!(line.width() <= w, "w={w}: {line:?}");
                }
            }
        }
    }

    #[test]
    fn the_run_meta_wraps_apart_from_a_long_title() {
        let doc = wrap_doc();
        let mut scene = model::build(&doc, None, None, None, &model::ViewOpts::default());
        scene.run_title = "ProjectLoop sample run 87: dashboard phase 4 with owner filters and saved views".into();
        let figures = |s: &str| s.split(" · ").map(str::to_string).collect::<Vec<_>>();
        scene.run_meta = figures("pl-sample-87 · started 10:36 · now +76m");
        scene.run_counts = figures("wip 0 · blk 0 · rework 0%");
        for w in [37usize, 58] {
            let lines = plain_lines(&header_lines(&scene, Some(5), w));
            let dump = lines.join("\n");
            assert!(!lines.iter().any(|l| l.contains('…')), "w={w}:\n{dump}");
            let text = flowing(&lines);
            let figures: Vec<&str> = scene.run_meta.iter().chain(&scene.run_counts).map(String::as_str).collect();
            for want in figures.into_iter().chain([scene.run_title.as_str(), "⚠ data 5m old"]) {
                assert!(text.contains(want), "w={w}: missing {want:?}\n{dump}");
            }
            assert!(lines.iter().all(|l| l.width() < w), "w={w}:\n{dump}");
        }
        // the figures never share the title's line
        scene.run_title = "Short".into();
        scene.run_meta = figures("run");
        scene.run_counts = figures("blk 0");
        assert_eq!(plain_lines(&header_lines(&scene, None, 37)), vec![" Short", " run · blk 0"]);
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
        let always = ["j/k move", "d details", "? help", "q quit"];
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
                            for item in always {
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
        assert!(
            wide[0].starts_with(" j/k move · ←/→ fold/open · e/c open/close all · -/+ detail · enter focus")
                && wide[0].ends_with("⟂ herdr"),
            "{wide:?}"
        );
        // the shorter legend while that fits (the snapshots' 100 columns)
        let hundred = footer_plain(&browse(false, None, None), 100);
        assert_eq!(
            hundred,
            vec![" j/k move · ←/→ fold · e/c open/close · -/+ detail · enter focus · d details · ? help · q quit"]
        );
        // the live footer of an 87-column pane keeps the message key
        let live = footer_plain(&browse(true, None, Some(false)), 87);
        assert_eq!(live.len(), 2, "{live:?}");
        assert!(live.join(" ").contains("m message") && live[1].ends_with("⟂ herdr off"), "{live:?}");
        // narrow panes wrap a shorter legend still, entries whole
        let narrow = footer_plain(&browse(true, None, Some(false)), 37).join("\n");
        for item in ["j/k move", "d details", "? help", "q quit"] {
            assert!(narrow.contains(item), "{narrow}");
        }
        let mid = footer_plain(&browse(true, None, Some(false)), 68);
        assert_eq!(mid.len(), 2, "{mid:?}");
    }

    #[test]
    fn every_key_in_the_footer_has_its_label() {
        for focus in [false, true] {
            for w in 20..=200usize {
                let f = Footer { focus, watching: false, flash: None, herdr: None };
                for line in footer_plain(&f, w) {
                    for entry in line.trim().split(" · ") {
                        let (_, label) = entry.split_once(' ').unwrap_or_else(|| panic!("w={w}: {entry:?} alone"));
                        assert!(!label.is_empty(), "w={w}: {entry:?}");
                    }
                }
            }
        }
        let at_68 = footer_plain(&Footer { focus: false, watching: false, flash: None, herdr: None }, 68).join(" ");
        for key in ["j/k ", "←/→ ", "e/c ", "-/+ ", "enter ", "d ", "? ", "q "] {
            assert!(at_68.contains(key), "{key:?}: {at_68}");
        }
    }

    #[test]
    fn the_help_wraps_and_is_never_cut() {
        let words = |lines: &[String]| lines.join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
        let wide = words(&plain_lines(&help_lines(200)));
        for w in [24usize, 40, 68, 87, 160] {
            let lines = plain_lines(&help_lines(w));
            for l in &lines {
                assert!(l.width() < w, "w={w}: {l:?}");
            }
            assert_eq!(words(&lines), wide, "w={w}");
        }
    }

    #[test]
    fn the_help_names_the_toolbar_and_only_the_marks_drawn() {
        let text = plain_lines(&help_lines(160)).join("\n");
        for want in ["e / c", "- / +", "▾▾", "▸▸", "[−] [+]", "double-click", "● finished", "✻ working"] {
            assert!(text.contains(want), "{want:?}:\n{text}");
        }
        for gone in ["◎", "◈", "»", "click inspector"] {
            assert!(!text.contains(gone), "{gone:?}:\n{text}");
        }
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

    /// An invented recipe-box run: five phases, a gate, notes at
    /// several depths, a canceled phase, working and blocked pieces, a team.
    pub(crate) fn run_like_doc() -> serde_json::Value {
        let attempt = |id: &str, actor: &str, model: &str, state: &str, evidence: &str| {
            let mut a = serde_json::json!({"id": format!("{id}\u{b7}a1"), "n": 1, "actor": actor, "model": model,
                "state": state, "started_at": "2026-01-05T14:00:00Z"});
            if state == "done" {
                a["ended_at"] = serde_json::json!("2026-01-05T14:30:00Z");
                a["outcome"] = serde_json::json!({"evidence": evidence});
            }
            serde_json::json!([a])
        };
        let task = |id: &str, title: &str, project: &str, state: &str, deps: &[&str]| {
            serde_json::json!({"id": id, "title": title, "kind": "impl", "project": project,
                "state": state, "deps": deps, "attempts": [], "owner": "demo-lead"})
        };
        let done = |id: &str, title: &str, project: &str, deps: &[&str], actor: &str, model: &str, note: &str| {
            let mut t = task(id, title, project, "done", deps);
            t["attempts"] = attempt(id, actor, model, "done", "verified");
            if !note.is_empty() {
                t["note"] = serde_json::json!(note);
            }
            t
        };
        let mut gate = done("P5", "Try twenty everyday searches on a real, small phone", "check", &["P3", "R1"],
            "demo-lead", "opus5.5", "Nineteen of twenty found; leftovers still need a better word list");
        gate["kind"] = serde_json::json!("gate");
        let mut working = task("W1", "Scale the original recipe into cups", "beta", "working", &[]);
        working["attempts"] = attempt("W1", "demo-writer-b", "sonnet5.5", "working", "");
        let mut lead = task("W2", "Coordinate the beta kitchen", "beta", "working", &[]);
        lead["attempts"] = attempt("W2", "demo-lead", "opus5.5", "working", "");
        let mut blocked = task("B1", "Open the beta to cooks", "beta", "blocked", &[]);
        blocked["unblock"] = serde_json::json!("owner decides whether guests may search too");
        let mut canceled = task("T1", "Share pantry records", "sync", "canceled", &[]);
        canceled["note"] = serde_json::json!("Superseded by the smaller beta plan");
        serde_json::json!({
            "dagr": 3,
            "generated_at": "2026-01-06T12:35:00Z",
            "run": {"id": "recipes-run-v3", "started_at": "2026-01-05T13:25:00Z",
                    "title": "Recipe box release 5: add search over recipes and shopping lists",
                    "purpose": "Add search so cooks can find a dish by its name or by an ingredient on hand,\nwith both screens reading one search index, and nothing else changes for them today."},
            "projects": [
                {"id": "survey", "title": "1 Survey", "description": "Cooks tell us which dishes they could not find last week, and we keep that list for later."},
                {"id": "index", "title": "2 Index", "description": "Every recipe gets a list of its ingredients, so that a search for leeks also finds the soup."},
                {"id": "check", "title": "3 Verify", "description": "Two cooks try twenty everyday searches by hand and write down each dish that is missed."},
                {"id": "sync", "title": "4 Pantry Sync", "description": "The search page marks the dishes that can be cooked from what is already in the pantry."},
                {"id": "beta", "title": "5 Beta kitchen", "description": "A few home cooks search from their own kitchens for one week and tell us what they missed."}
            ],
            "tasks": [
                done("P1", "Collect the searches that cooks could not finish", "survey", &[], "demo-lead", "opus5.5", ""),
                done("P2", "Port the query parser to understand plurals", "index", &[], "demo-writer-a", "sonnet5.5", ""),
                done("P3", "Search results on the home screen", "index", &["P2"], "demo-writer-a", "sonnet5.5", "R1 review notes applied (abc1234)"),
                done("P4", "Keep the ingredient index on the phone", "index", &["P3"], "demo-writer-b", "opus5.5",
                    "Rebuilding the index takes two seconds on an old phone; photo search is left for later"),
                done("R1", "Recook P2 + P3", "check", &["P3"], "demo-reviewer", "sonnet5.5", "Two plural rules were wrong, both fixed"),
                gate,
                canceled,
                task("T2", "Search reads the shared pantry", "sync", "canceled", &["T1"]),
                lead,
                working,
                task("Q1", "Review the photo layout", "beta", "queued", &["W1"]),
                blocked,
            ],
            "team": [
                {"role": "Lead", "agent": "demo-lead", "pane": "w1:p1", "doing": "Planning the beta week while the sample recipes are being typed in",
                 "goal": "Beta kitchen: ten cooks for one week, every missed search written down",
                 "worktree": "F:/work/demo/recipes-index", "branch": "claude/demo-index"},
                {"role": "Writer A", "agent": "demo-writer-a", "pane": "w1:p2", "doing": "Done; waiting for sample recipes"},
                {"role": "Writer B", "agent": "demo-writer-b", "pane": "w1:p3", "doing": "Scaling the original recipe into cups before the beta starts",
                 "goal": "Cups for every recipe", "worktree": "F:/work/demo/recipes-beta", "branch": "claude/demo-beta"},
                {"role": "Reviewer", "agent": "demo-reviewer", "pane": "w1:p4", "doing": "Passed; idle"},
                {"role": "Auditor", "agent": "demo-auditor", "pane": "w1:p5", "doing": "Passed; idle"}
            ]
        })
    }

    #[test]
    fn every_team_line_hangs_at_one_indent() {
        let doc = wrap_doc();
        let live = team_live(&[("w1:p1", "working"), ("w1:p2", "working"), ("w1:p3", "working")]);
        let team = team::view(&doc, &live).unwrap();
        for w in [37usize, 68, 87] {
            let lines = plain_lines(&team_section(&team, w, usize::MAX, false));
            assert!(lines[0].starts_with(" team  "), "w={w}: {lines:#?}");
            for line in &lines[1..] {
                assert_eq!(line.len() - line.trim_start().len(), 7, "w={w}: {line:?}\n{lines:#?}");
            }
        }
    }

    // ── working animation ───────────────────────────────────────────

    /// `doc` composed at `w` on animation step `anim`.
    fn animated(doc: &Doc, w: usize, anim: Option<usize>, folded: &[&str]) -> (Frame, model::Scene) {
        let folded: std::collections::HashSet<String> = folded.iter().map(|k| k.to_string()).collect();
        let opts = model::ViewOpts { zoom: None, folded: Some(&folded), ..Default::default() };
        let mut scene = model::build(doc, None, None, None, &opts);
        scene.anim = anim;
        let f = compose_with_inspector(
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
            InspectorMode::Compact,
        );
        (f, scene)
    }

    fn row_line<'a>(f: &'a Frame, scene: &model::Scene, key: &str) -> &'a str {
        let i = scene.rows.iter().position(|r| r.key == key).unwrap_or_else(|| panic!("no row {key}"));
        &f.lines[f.row_starts[i]]
    }

    #[test]
    fn only_the_working_tasks_mark_cycles_and_in_the_working_blue() {
        let doc: Doc = serde_json::from_value(run_like_doc()).unwrap();
        let (still, scene) = animated(&doc, 87, None, &[]);
        assert!(crate::select::plain(row_line(&still, &scene, "W1·a1")).contains("✻ W1"), "one fixed frame");
        assert!(still.animated.is_empty());
        for step in 0..16 {
            let (f, scene) = animated(&doc, 87, Some(step), &[]);
            let glyph = model::SPINNER[step % model::SPINNER.len()];
            assert_eq!(unicode_width::UnicodeWidthChar::width(glyph), Some(1));
            for key in ["W1·a1", "W2·a1"] {
                let line = row_line(&f, &scene, key);
                assert!(line.contains(&format!("\x1b[1m\x1b[38;5;{}m{glyph}", style::WORKING)), "step {step}: {line:?}");
            }
            for row in scene.rows.iter().filter(|r| !r.project && r.state != "working") {
                assert_eq!(row_line(&f, &scene, &row.key), row_line(&still, &scene, &row.key), "step {step}: {}", row.key);
            }
        }
    }

    #[test]
    fn every_group_holding_working_work_blinks_its_arrow_and_nothing_else() {
        let blue = |arrow: char| format!("\x1b[1m\x1b[38;5;{}m{arrow} ", style::WORKING);
        let grey = |arrow: char| format!("\x1b[1m\x1b[38;5;{}m{arrow} ", style::MUTED);
        // APP > API > BUILD (working): both levels, open and folded
        let doc = inspector_doc();
        for (folded, keys, arrow) in [
            (vec![], vec!["project:APP", "project:API"], '▾'),
            (vec!["project:API"], vec!["project:API"], '▸'),
            (vec!["project:APP"], vec!["project:APP"], '▸'),
        ] {
            let (still, scene) = animated(&doc, 87, None, &folded);
            for key in &keys {
                assert!(row_line(&still, &scene, key).contains(&grey(arrow)), "{key}");
                let (on, scene) = animated(&doc, 87, Some(0), &folded);
                let (off, _) = animated(&doc, 87, Some(3), &folded);
                assert!(row_line(&on, &scene, key).contains(&blue(arrow)), "{key} {folded:?}");
                assert!(row_line(&off, &scene, key).contains(&grey(arrow)), "{key} {folded:?}");
                assert_eq!(
                    crate::select::plain(row_line(&on, &scene, key)),
                    crate::select::plain(row_line(&still, &scene, key)),
                    "no dot, and the arrow never disappears"
                );
            }
        }
        // a group without working work never moves
        let doc: Doc = serde_json::from_value(run_like_doc()).unwrap();
        let (still, scene) = animated(&doc, 87, None, &[]);
        let (on, _) = animated(&doc, 87, Some(0), &[]);
        assert_eq!(row_line(&on, &scene, "project:index"), row_line(&still, &scene, "project:index"));
        assert_ne!(row_line(&on, &scene, "project:beta"), row_line(&still, &scene, "project:beta"));
    }

    // ── group headers ───────────────────────────────────────────────

    #[test]
    fn a_group_header_is_its_arrow_and_name_with_no_state_dot() {
        let doc: Doc = serde_json::from_value(run_like_doc()).unwrap();
        let folded: std::collections::HashSet<String> = ["project:index".to_string()].into();
        for zoomed in [false, true] {
            let opts = model::ViewOpts { zoom: None, folded: zoomed.then_some(&folded), ..Default::default() };
            let scene = model::build(&doc, None, None, None, &opts);
            for w in [24usize, 68, 87, 160] {
                for row in scene.rows.iter().filter(|r| r.project) {
                    let lines = plain_lines(&drawn(&scene, &row.key, w, false));
                    let arrow = if row.fold.is_some() { "▸" } else { "▾" };
                    assert!(lines[0].starts_with(&format!(" {arrow} {}", &row.title[..4])), "w={w}: {lines:#?}");
                }
            }
        }
        let opts = model::ViewOpts { zoom: None, folded: Some(&folded), ..Default::default() };
        let scene = model::build(&doc, None, None, None, &opts);
        let shut = plain_lines(&drawn(&scene, "project:index", 87, false));
        assert_eq!(shut, [phase_line('▸', "2 Index", "3 done", 87)]);
        assert!(shut[0].ends_with("3 done"), "{shut:#?}");
    }

    #[test]
    fn a_groups_tree_hangs_from_its_arrows_column() {
        let doc: Doc = serde_json::from_value(run_like_doc()).unwrap();
        let (f, scene) = frame(&doc, 87);
        let plain = plain_lines(&f.lines);
        for (row, start) in scene.rows.iter().zip(&f.row_starts) {
            if row.project && row.has_kids {
                let arrow = column_of(&plain[*start], "▾");
                let below: Vec<char> = plain[start + 1].chars().collect();
                // a branch into the first child, or the header's own wrapped
                // line on the way down to it
                assert!(matches!(below.get(arrow), Some('├' | '╰' | '│')), "{}:\n{}", row.name, plain[*start..start + 2].join("\n"));
                assert!(below[..arrow].iter().all(|c| *c == ' '), "{below:?}");
            }
        }
    }

    // ── one row per piece, two fixed columns ────────────────────────

    /// The run-like trace at `w`: each row's key with its plain lines.
    fn trace_blocks(w: usize) -> Vec<(model::Row, Vec<String>)> {
        let doc: Doc = serde_json::from_value(run_like_doc()).unwrap();
        let (f, scene) = frame(&doc, w);
        let plain = plain_lines(&f.lines);
        let mut ends = f.row_starts[1..].to_vec();
        ends.push(f.row_end);
        scene.rows.iter().cloned().zip(f.row_starts.iter().zip(ends).map(|(a, b)| plain[*a..b].to_vec())).collect()
    }

    fn pieces(w: usize) -> Vec<(model::Row, Vec<String>)> {
        trace_blocks(w).into_iter().filter(|(r, _)| !r.project).collect()
    }

    fn status_text(row: &model::Row) -> String {
        row.status.iter().map(|s| s.0.as_str()).collect::<String>().trim().to_string()
    }

    #[test]
    fn status_and_model_sit_in_two_fixed_columns_on_the_title_row() {
        for w in [68usize, 75, 76, 87, 120] {
            let mut status_starts = std::collections::BTreeSet::new();
            for (row, lines) in pieces(w) {
                let head = &lines[0];
                let status = status_text(&row);
                let word = status.split_whitespace().next().unwrap();
                assert!(head.contains(&row.name) && head.contains(word), "w={w}: {lines:#?}");
                status_starts.insert(column_of(head, word));
                if w < 76 {
                    assert!(row.model.is_empty() || !lines.iter().any(|l| l.contains(&row.model)), "w={w}: {lines:#?}");
                } else if !row.model.is_empty() {
                    assert!(head.ends_with(&row.model), "w={w}: the model ends the title row: {lines:#?}");
                    assert_eq!(head.width(), w - 1, "w={w}: one column of padding: {head:?}");
                }
                for line in &lines[1..] {
                    assert!(!line.contains(&row.model) || row.model.is_empty(), "w={w}: {lines:#?}");
                }
                assert!(!lines.iter().any(|l| l.contains("demo-")), "w={w}: no session name in the tree: {lines:#?}");
                assert!(!lines.iter().any(|l| l.contains('…')), "w={w}: {lines:#?}");
            }
            assert_eq!(status_starts.len(), 1, "w={w}: status column: {status_starts:?}");
        }
    }

    #[test]
    fn a_piece_is_one_title_block_and_one_note_hung_two_columns_in() {
        for w in [48usize, 68, 87] {
            for (row, lines) in pieces(w) {
                let title = row.title.split_whitespace().next().unwrap().to_string();
                let title_x = column_of(&lines[0], &format!("{} {title}", row.name)) + row.name.width() + 1;
                let body = |l: &String| l.chars().take_while(|c| " │├╰┄─▍".contains(*c)).count();
                let indents: Vec<usize> = lines[1..].iter().map(body).collect();
                // title continuation lines first, then the note block
                let note_at = indents.iter().position(|&x| x == title_x + 2).unwrap_or(indents.len());
                assert!(indents[..note_at].iter().all(|&x| x == title_x), "w={w} {}: {lines:#?}", row.name);
                assert!(indents[note_at..].iter().all(|&x| x == title_x + 2), "w={w} {}: {lines:#?}", row.name);
                assert_eq!(note_at < indents.len(), !row.chips.is_empty() || !row.status_note.is_empty(), "w={w} {}: {lines:#?}", row.name);
            }
        }
    }

    #[test]
    fn a_long_status_keeps_its_word_in_the_column_and_the_rest_in_the_note() {
        for w in [37usize, 68, 87] {
            let (row, lines) = pieces(w).into_iter().find(|(r, _)| r.task_id == "B1").unwrap();
            assert!(lines[0].contains("blocked"), "w={w}: {lines:#?}");
            assert!(!lines[0].contains('→'), "w={w}: {lines:#?}");
            assert_eq!(status_text(&row), "blocked");
            assert!(flowing(&lines).contains("→ owner decides whether guests may search too"), "w={w}: {lines:#?}");
        }
    }

    #[test]
    fn narrow_panes_leave_the_model_to_the_details_and_never_cut() {
        for w in [20usize, 28, 37, 47] {
            for (row, lines) in pieces(w) {
                let text = flowing(&lines).replace(' ', "");
                let status = status_text(&row);
                for want in row.title.split_whitespace().chain(status.split_whitespace()) {
                    assert!(text.contains(want), "w={w}: {want:?} missing: {lines:#?}");
                }
                assert!(row.model.is_empty() || !text.contains(&row.model), "w={w}: {lines:#?}");
                assert!(lines.iter().all(|l| l.width() < w && !l.contains('…')), "w={w}: {lines:#?}");
            }
        }
    }

    #[test]
    fn a_title_under_its_id_is_never_drawn_over_by_the_columns() {
        let title = "Pick a basket of ripe plums";
        let words: Vec<&str> = title.split(' ').collect();
        // top level and ever deeper in groups: the title starts further right
        for depth in 0..=40 {
            let projects: Vec<_> = (0..depth)
                .map(|i| serde_json::json!({"id": format!("G{i}"), "title": "Jam",
                    "parent": (i > 0).then(|| format!("G{}", i - 1))}))
                .collect();
            let mut task = serde_json::json!({"id": "T1", "title": title, "state": "working", "deps": [],
                "attempts": [{"id": "T1·a1", "n": 1, "state": "working", "actor": "w-b",
                    "model": "sonnet5.5-long-context"}]});
            if depth > 0 {
                task["project"] = format!("G{}", depth - 1).into();
            }
            let doc: Doc = serde_json::from_value(serde_json::json!({"dagr": 3, "run": {"id": "jam"},
                "projects": projects, "team": [{"role": "Writer B", "agent": "w-b"}], "tasks": [task]}))
            .unwrap();
            let scene = model::build(&doc, None, None, None, &model::ViewOpts::default());
            for w in 20..=200 {
                let lines = plain_lines(&drawn(&scene, "T1·a1", w, false));
                let text = flowing(&lines).replace('·', " ");
                let read: Vec<&str> = text.split_whitespace().filter(|t| words.contains(t)).collect();
                assert_eq!(read, words, "depth={depth} w={w}: {lines:#?}");
            }
        }
    }

    // ── canceled ink and readable greys ─────────────────────────────

    /// Every visible cell of a painted line: (char, fg, faint, struck).
    fn inked(line: &str) -> Vec<(char, Option<u8>, bool, bool)> {
        let (mut fg, mut faint, mut struck) = (None, false, false);
        let mut out = Vec::new();
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            if c != '\x1b' {
                out.push((c, fg, faint, struck));
                continue;
            }
            let code: String =
                chars.by_ref().skip(1).take_while(|c| !c.is_ascii_alphabetic()).collect();
            match code.as_str() {
                "0" => (fg, faint, struck) = (None, false, false),
                "2" => faint = true,
                "22" => faint = false,
                "9" => struck = true,
                "29" => struck = false,
                "39" => fg = None,
                c => {
                    if let Some(n) = c.strip_prefix("38;5;") {
                        fg = n.parse::<u8>().ok();
                    }
                }
            }
        }
        out
    }

    /// The unbroken stretches of struck-through text, in frame order.
    fn struck_runs(lines: &[String]) -> Vec<String> {
        let mut runs = Vec::new();
        for line in lines {
            let mut run = String::new();
            for (c, _, _, struck) in inked(line) {
                if struck {
                    run.push(c);
                } else if !run.is_empty() {
                    runs.push(std::mem::take(&mut run));
                }
            }
            if !run.is_empty() {
                runs.push(run);
            }
        }
        runs
    }

    fn struck_words(lines: &[String]) -> String {
        struck_runs(lines).join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Three phases: all canceled, done mixed with canceled, and live.
    fn canceled_doc() -> Doc {
        serde_json::from_value(serde_json::json!({
            "dagr": 2,
            "run": {"id": "cx", "title": "Canceled ink", "purpose": "Show what was dropped."},
            "projects": [
                {"id": "OLD", "title": "Price List", "description": "We price each dish."},
                {"id": "MIX", "title": "Mixed", "description": "Done and dropped."},
                {"id": "NOW", "title": "Now"}
            ],
            "tasks": [
                {"id": "T1", "title": "unit cost", "kind": "impl", "owner": "dev", "project": "OLD",
                 "state": "canceled", "note": "dropped by owner", "criteria": "costs add up",
                 "deps": [], "attempts": []},
                {"id": "T2", "title": "tax rounding", "kind": "impl", "owner": "dev", "project": "OLD",
                 "state": "canceled", "deps": [], "attempts": []},
                {"id": "D1", "title": "shipped", "kind": "impl", "owner": "dev", "project": "MIX",
                 "state": "done", "deps": [], "attempts": []},
                {"id": "X1", "title": "extra", "kind": "impl", "owner": "dev", "project": "MIX",
                 "state": "canceled", "deps": [], "attempts": []},
                {"id": "W1", "title": "building", "kind": "impl", "owner": "dev", "project": "NOW",
                 "state": "working", "deps": [], "attempts": []},
                {"id": "Q1", "title": "next", "kind": "impl", "owner": "dev", "project": "NOW",
                 "state": "queued", "deps": ["W1"], "attempts": []}
            ]
        }))
        .unwrap()
    }

    fn canceled_scene(folded: &[&str]) -> model::Scene {
        let folded: std::collections::HashSet<String> =
            folded.iter().map(|k| k.to_string()).collect();
        let opts = model::ViewOpts { zoom: None, folded: Some(&folded), ..Default::default() };
        model::build(&canceled_doc(), None, None, None, &opts)
    }

    fn row_of<'a>(scene: &'a model::Scene, key: &str) -> &'a Row {
        scene.rows.iter().find(|r| r.key == key).unwrap_or_else(|| panic!("no row {key}"))
    }

    #[test]
    fn canceled_task_rows_are_struck_through_and_no_other_state_is() {
        let scene = canceled_scene(&[]);
        let wide = |key| struck_runs(&drawn(&scene, key, 140, false));
        // the words, never the rail, the glyph, the state word or padding
        assert_eq!(wide("T1"), ["T1", "unit cost"]);
        assert_eq!(wide("T2"), ["T2", "tax rounding"]);
        assert_eq!(wide("X1"), ["X1", "extra"]);
        for key in ["D1", "W1", "Q1"] {
            assert_eq!(wide(key), Vec::<String>::new(), "{key}");
        }
        assert_eq!(struck_words(&drawn(&scene, "T2", 80, false)), "T2 tax rounding");
        // a narrow pane, selected or not, keeps the line through every part
        for (w, selected) in [(18usize, false), (30, false), (24, true)] {
            let wrapped = drawn(&scene, "T1", w, selected);
            assert!(wrapped.len() > 1, "w={w} wraps");
            assert_eq!(struck_words(&wrapped), "T1 unit cost", "w={w}");
        }
        // the note, shown at the most detail, is struck with its task
        let opts = model::ViewOpts { detail: model::Detail::More, ..Default::default() };
        let more = model::build(&canceled_doc(), None, None, None, &opts);
        assert_eq!(struck_runs(&drawn(&more, "T1", 140, false)), ["T1", "unit cost", "dropped by owner"]);
    }

    #[test]
    fn only_an_all_canceled_project_row_is_struck_folded_or_open() {
        let open = canceled_scene(&[]);
        let shut = canceled_scene(&["project:OLD", "project:MIX", "project:NOW"]);
        let runs = |scene: &model::Scene, key, w| struck_runs(&drawn(scene, key, w, false));
        assert_eq!(runs(&shut, "project:OLD", 140), ["Price List"]);
        assert_eq!(runs(&open, "project:OLD", 140), ["Price List"]);
        for w in [24usize, 40] {
            assert_eq!(
                struck_words(&drawn(&shut, "project:OLD", w, false)),
                "Price List",
                "w={w}"
            );
        }
        // MIX reads `canceled` as its strongest signal, but one task is done
        assert_eq!(row_of(&shut, "project:MIX").state, "canceled");
        for scene in [&open, &shut] {
            for key in ["project:MIX", "project:NOW"] {
                assert_eq!(runs(scene, key, 140), Vec::<String>::new(), "{key}");
            }
        }
    }

    #[test]
    fn no_grey_text_is_drawn_faint() {
        let states: Doc =
            serde_json::from_str(include_str!("../samples/states.json")).unwrap();
        let mut lines = Vec::new();
        for w in [40usize, 80, 120, 200] {
            lines.extend(frame(&states, w).0.lines);
            lines.extend(frame(&canceled_doc(), w).0.lines);
            lines.extend(team_frame(&team_doc(), &Live::default(), w, InspectorMode::Compact, None).lines);
        }
        let mut grey = 0usize;
        for line in &lines {
            for (c, fg, faint, _) in inked(line) {
                if c != ' ' && fg.is_none_or(|n| n >= 232) {
                    grey += 1;
                    assert!(!faint, "faint {fg:?} {c:?} in {line:?}");
                }
            }
        }
        assert!(grey > 1000, "the frames carry grey text: {grey}");
    }

    /// The recipe-box run with a sixth phase that nothing has started.
    pub(crate) fn phased_doc() -> Doc {
        let mut v = run_like_doc();
        v["projects"].as_array_mut().unwrap().push(serde_json::json!(
            {"id": "launch", "title": "6 Launch", "description": "We open search to every cook once the owner agrees."}
        ));
        v["tasks"].as_array_mut().unwrap().push(serde_json::json!(
            {"id": "L1", "title": "Announce search", "kind": "impl", "project": "launch",
             "state": "queued", "deps": ["B1"], "attempts": [], "owner": "demo-lead"}
        ));
        serde_json::from_value(v).unwrap()
    }

    /// A browse frame as the view first shows it, with these view choices.
    fn viewed(doc: &Doc, w: usize, opts: model::ViewOpts) -> Vec<String> {
        let chip = crate::stats::header_chip(doc);
        let scene = model::build(doc, None, None, chip.as_deref(), &opts);
        let input = FrameInput {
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
        };
        plain_lines(&compose_with_inspector(&input, w, InspectorMode::Compact).lines)
    }

    /// The browse frame of `doc`, its plain lines and the toolbar's hits.
    fn toolbar_of(doc: &Doc, w: usize, detail: model::Detail) -> (Vec<String>, Option<usize>, Vec<(usize, usize, &'static str)>) {
        let scene = model::build(doc, None, None, None, &model::ViewOpts { detail, ..Default::default() });
        let input = FrameInput {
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
        };
        let frame = compose_with_inspector(&input, w, InspectorMode::Compact);
        let hits = frame
            .hits
            .iter()
            .filter(|h| Some(h.line) == frame.toolbar)
            .map(|h| {
                let name = match h.target {
                    HitTarget::OpenAll => "open all",
                    HitTarget::CloseAll => "close all",
                    HitTarget::Less => "less",
                    HitTarget::More => "more",
                    _ => "other",
                };
                (h.x0, h.x1, name)
            })
            .collect();
        (plain_lines(&frame.lines), frame.toolbar, hits)
    }

    fn two_ends(left: &str, right: &str, w: usize) -> String {
        format!("{left}{}{right}", " ".repeat(w - 1 - left.width() - right.width()))
    }

    #[test]
    fn the_row_above_the_first_phase_opens_closes_and_sets_the_detail() {
        let doc = phased_doc();
        let labelled = " ▾▾ open all  ▸▸ close all";
        let icons = " ▾▾  ▸▸";
        for (w, left, right) in [
            (160, labelled, "detail normal [−] [+]"),
            (68, labelled, "detail normal [−] [+]"),
            (44, labelled, "normal [−] [+]"),
            (40, icons, "detail normal [−] [+]"),
            (28, icons, "normal [−] [+]"),
            (20, icons, "[−] [+]"),
        ] {
            let (lines, at, hits) = toolbar_of(&doc, w, model::Detail::Normal);
            let at = at.expect("a toolbar");
            assert_eq!(lines[at], two_ends(left, right, w), "w={w}");
            assert!(lines[at + 1].starts_with(" ▾ 1 Survey"), "w={w}: {:?}", lines[at + 1]);
            assert_eq!(lines[at - 1], "", "w={w}");
            let (open, close) = if left == labelled { ((0, 13), (13, 27)) } else { ((0, 4), (4, 8)) };
            assert_eq!(
                hits,
                [
                    (open.0, open.1, "open all"),
                    (close.0, close.1, "close all"),
                    (w - 9, w - 4, "less"),
                    (w - 4, w, "more"),
                ],
                "w={w}"
            );
        }
        for (detail, word) in [(model::Detail::Less, "less"), (model::Detail::More, "more")] {
            let (lines, at, _) = toolbar_of(&doc, 68, detail);
            assert_eq!(lines[at.unwrap()], two_ends(labelled, &format!("detail {word} [−] [+]"), 68));
        }
    }

    #[test]
    fn a_run_without_phases_has_only_the_detail_buttons_and_focus_has_no_row() {
        let flat: Doc = serde_json::from_value(serde_json::json!({
            "dagr": 3,
            "run": {"id": "flat"},
            "tasks": [{"id": "A", "title": "One task", "state": "queued", "deps": [], "attempts": []}]
        }))
        .unwrap();
        let (lines, at, hits) = toolbar_of(&flat, 68, model::Detail::Normal);
        assert_eq!(lines[at.unwrap()], two_ends("", "detail normal [−] [+]", 68));
        assert_eq!(hits.iter().map(|h| h.2).collect::<Vec<_>>(), ["less", "more"]);

        let doc = phased_doc();
        let scene = model::build(&doc, Some("W1"), None, None, &model::ViewOpts::default());
        let input = FrameInput {
            doc: &doc,
            scene: &scene,
            selected: Some("W1"),
            banner: None,
            flash: None,
            stale_min: None,
            watching: false,
            herdr: None,
            herdr_link: None,
            prompt: None,
            messages: &[],
        };
        let focus = compose_with_inspector(&input, 68, InspectorMode::Focus);
        assert_eq!(focus.toolbar, None);
        assert!(!plain_lines(&focus.lines).iter().any(|l| l.contains("[−]")));
    }

    fn phase_line(arrow: char, title: &str, counts: &str, w: usize) -> String {
        let head = format!(" {arrow} {title}");
        let pad = (w - 1).saturating_sub(head.width() + counts.width());
        format!("{head}{}{counts}", " ".repeat(pad))
    }

    #[test]
    fn the_header_is_the_title_the_clock_and_the_purpose_in_one_flow() {
        let doc = phased_doc();
        let none = std::collections::HashSet::new();
        let lines = viewed(&doc, 68, model::ViewOpts { opened: Some(&none), ..Default::default() });
        assert_eq!(lines[0], " Recipe box release 5: add search over recipes and shopping lists");
        assert_eq!(lines[1], " started 13:25 · running 23h 10m · 2 working · 1 blocked · eta ~60m");
        assert_eq!(lines[2], " Add search so cooks can find a dish by its name or by an");
        let text = lines.join("\n");
        for gone in ["recipes-run-v3", "wip", "blk", "now +", "rework", "COMPLETE", "CURRENT", "RETIRED", "WAITING"] {
            assert!(!text.contains(gone), "{gone}: {text}");
        }
    }

    #[test]
    fn each_phase_is_one_section_that_opens_by_where_it_stands() {
        let doc = phased_doc();
        let none = std::collections::HashSet::new();
        let w = 68;
        let lines = viewed(&doc, w, model::ViewOpts { opened: Some(&none), ..Default::default() });
        let at = |line: &str| lines.iter().position(|l| l == line).unwrap_or_else(|| panic!("{line:?}\n{lines:#?}"));
        let first = at(&phase_line('▸', "1 Survey", "1 done", w));
        // finished and canceled phases are one line each
        assert_eq!(lines[first + 1], phase_line('▸', "2 Index", "3 done", w));
        assert_eq!(lines[first + 2], phase_line('▸', "3 Verify", "2 done", w));
        assert_eq!(lines[first + 3], phase_line('▸', "4 Pantry Sync", "2 canceled", w));
        // the current one is open, its explanation at the task id column
        assert_eq!(lines[first + 4], phase_line('▾', "5 Beta kitchen", "1 blocked · 2 working · 1 waiting", w));
        assert_eq!(lines[first + 5], " │   A few home cooks search from their own kitchens for one week");
        assert_eq!(lines[first + 6], " │   and tell us what they missed.");
        assert!(lines[first + 7].starts_with(" ├ "), "{lines:#?}");
        assert_eq!(lines[first + 7].chars().position(|c| c == 'W'), Some(5), "{lines:#?}");
        // one not started is folded and still explains itself
        let launch = at(&phase_line('▸', "6 Launch", "not started · 1 waiting", w));
        assert_eq!(lines[launch + 1], "     We open search to every cook once the owner agrees.");
        let text = lines.join("\n");
        for gone in ["survey ·", "Cooks tell us", "Every recipe gets", "The search page marks", "P2 ", "L1 ", "hidden"] {
            assert!(!text.contains(gone), "{gone}: {text}");
        }
    }

    #[test]
    fn an_opened_phase_shows_its_explanation_and_a_canceled_one_keeps_it_in_the_details() {
        let doc = phased_doc();
        let opened: std::collections::HashSet<String> =
            ["project:index", "project:sync"].map(String::from).into();
        let text = viewed(&doc, 87, model::ViewOpts { opened: Some(&opened), ..Default::default() }).join("\n");
        assert!(text.contains(" ▾ 2 Index"), "{text}");
        assert!(text.contains(" │   Every recipe gets a list"), "{text}");
        assert!(text.contains("P2 "), "{text}");
        assert!(text.contains(" ▾ 4 Pantry Sync"), "{text}");
        assert!(text.contains("Share pantry records"), "{text}");
        assert!(!text.contains("The search page marks"), "{text}");
    }

    #[test]
    fn the_detail_level_decides_how_much_the_view_shows() {
        let doc = phased_doc();
        let opened: std::collections::HashSet<String> = ["project:index"].map(String::from).into();
        let at = |detail| {
            viewed(&doc, 87, model::ViewOpts { opened: Some(&opened), detail, ..Default::default() }).join("\n")
        };
        let less = at(model::Detail::Less);
        for gone in ["Add search so cooks", "A few home cooks search", "Every recipe gets", "We open search", "after ", "R1 review notes"] {
            assert!(!less.contains(gone), "{gone}: {less}");
        }
        assert!(less.contains("Recipe box release 5") && less.contains("started 13:25"), "{less}");
        assert!(less.contains("Port the query parser") && less.contains("5 Beta kitchen"), "{less}");
        let normal = at(model::Detail::Normal);
        assert!(normal.contains("Every recipe gets") && !normal.contains("R1 review notes"), "{normal}");
        assert!(!normal.contains("after "), "{normal}");
        let more = at(model::Detail::More);
        assert!(more.contains("R1 review notes applied (abc1234)"), "{more}");
        assert!(more.contains("after P2"), "{more}");
        assert!(more.contains("Superseded by") == false, "a folded phase stays folded: {more}");
    }
}
