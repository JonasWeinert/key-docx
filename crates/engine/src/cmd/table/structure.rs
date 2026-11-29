use super::cells::{cell, selected_cells};
use super::clear::{cell_prefix, guard_delete, text_spans};
use super::layout::{fix_caret, sync_cell_widths};
use super::{Block, CmdError, CmdResult, Paragraph, Pos, Selection, Session, Value, json, p, sel_result};
use wordcraft_doc::Path;

/// Insert Above / Below: rows like the caret's, as many as the selection spans; the caret goes into the first.
pub(in crate::cmd) fn row(s: &mut Session, below: bool) -> CmdResult {
    let (tp, r, c) = cell(s)?;
    let cells = selected_cells(s);
    let n = cells.iter().map(|x| x.0).collect::<std::collections::BTreeSet<_>>().len().max(1);
    let t = s.doc.table_mut(s.sel.focus.story, &tp)?;
    for _ in 0..n {
        t.insert_row(if below { r + 1 } else { r }, r);
    }
    fix_caret(s, &tp, if below { r + 1 } else { r }, c)
}

/// Insert Left / Right: a column beside the caret's cell; the caret goes into it.
pub(in crate::cmd) fn col(s: &mut Session, right: bool) -> CmdResult {
    let (tp, r, c) = cell(s)?;
    let t = s.doc.table_mut(s.sel.focus.story, &tp)?;
    let g = t.grid_col(r, c);
    let span = t.rows.get(r).and_then(|x| x.cells.get(c)).map(|x| x.span()).unwrap_or(1);
    t.insert_col(if right { g + span } else { g });
    // Keep the table within its width: shrink all columns proportionally.
    let total: f32 = t.grid.iter().sum();
    let before: f32 = total - t.grid.get(if right { g + span } else { g }).copied().unwrap_or(0.0);
    if before > 0.0 {
        let k = before / total;
        t.grid.iter_mut().for_each(|w| *w *= k);
    }
    // The inserted cells carry the pre-scale column width, and the layout prefers a cell width
    // over the grid: sync them, or the shrink never reaches the layout or the saved `w:tcW`.
    sync_cell_widths(t);
    fix_caret(s, &tp, r, if right { c + 1 } else { c })
}

pub(super) fn del_row(s: &mut Session, _: &Value) -> CmdResult {
    let (tp, r, _) = cell(s)?;
    let rows: std::collections::BTreeSet<usize> = selected_cells(s).into_iter().map(|x| x.0).collect();
    let story = s.sel.focus.story;
    if rows.len() >= s.doc.table(story, &tp).map_or(0, |t| t.rows.len()) {
        return del_table(s, &Value::Null);
    }
    let prefixes: Vec<Vec<u32>> = rows.iter().map(|rr| tp.0.iter().copied().chain([*rr as u32]).collect()).collect();
    let spans = text_spans(s, story, &prefixes);
    if let Some(done) = guard_delete(s, &spans)? {
        return Ok(done);
    }
    let t = s.doc.table_mut(story, &tp)?;
    for rr in rows.iter().rev() {
        t.delete_row(*rr);
    }
    fix_caret(s, &tp, r, 0)
}

pub(super) fn del_col(s: &mut Session, _: &Value) -> CmdResult {
    let (tp, r, c) = cell(s)?;
    let cells = selected_cells(s);
    let story = s.sel.focus.story;
    let Some(t) = s.doc.table(story, &tp) else { return Err(CmdError::Failed("no table".into())) };
    if t.grid.len() <= 1 {
        return del_table(s, &Value::Null);
    }
    // Every grid column a selected cell covers goes (the caret's alone without a selection).
    let mut cols = std::collections::BTreeSet::new();
    for (rr, cc) in cells {
        let g = t.grid_col(rr, cc);
        let span = t.rows.get(rr).and_then(|x| x.cells.get(cc)).map_or(1, wordcraft_doc::Cell::span);
        cols.extend(g..g.saturating_add(span).min(t.grid.len()));
    }
    if cols.is_empty() {
        cols.insert(t.grid_col(r, c));
    }
    if cols.len() >= t.grid.len() {
        return del_table(s, &Value::Null);
    }
    // The cells that go with those columns, and their text: those all of whose columns go
    // (a merged cell that also spans a kept column just narrows, keeping its text).
    let mut prefixes = Vec::new();
    for (rr, row) in t.rows.iter().enumerate() {
        for (cc, x) in row.cells.iter().enumerate() {
            let g = t.grid_col(rr, cc);
            let covered = g..g.saturating_add(x.span()).min(t.grid.len());
            if !covered.is_empty() && covered.clone().all(|k| cols.contains(&k)) {
                prefixes.push(cell_prefix(&tp, rr, cc));
            }
        }
    }
    let spans = text_spans(s, story, &prefixes);
    if let Some(done) = guard_delete(s, &spans)? {
        return Ok(done);
    }
    let t = s.doc.table_mut(story, &tp)?;
    for g in cols.iter().rev() {
        t.delete_col(*g);
    }
    // Rows left without cells are dropped; if that was every row, no table is left.
    if t.rows.is_empty() {
        return del_table(s, &Value::Null);
    }
    fix_caret(s, &tp, r, c.saturating_sub(1))
}

pub(super) fn del_table(s: &mut Session, _: &Value) -> CmdResult {
    let (tp, _, _) = cell(s)?;
    delete_table_at(s, &tp)
}

/// The table the selection covers whole (Select Table, a drag over all of it), if it does (#1744).
pub(in crate::cmd) fn selected_table(s: &Session) -> Option<Path> {
    if let Some(r) = s.cell_range()
        && let Some(t) = s.doc.table(r.story, &r.table)
        && r.rows == (0, t.rows.len().saturating_sub(1))
        && r.cols == (0, t.cols().saturating_sub(1))
    {
        return Some(r.table.clone());
    }
    let (a, b) = s.sel.ordered();
    s.doc.whole_table(&a, &b)
}

/// Delete Table for the table at `tp` (in the selection's story): tracked when Track Changes is on.
pub(in crate::cmd) fn delete_table_at(s: &mut Session, tp: &Path) -> CmdResult {
    let tp = tp.clone();
    let story = s.sel.focus.story;
    let spans = text_spans(s, story, std::slice::from_ref(&tp.0));
    if let Some(done) = guard_delete(s, &spans)? {
        return Ok(done);
    }
    s.doc.remove_block(story, &tp)?;
    s.sel = Selection::caret(s.doc.clamp(&Pos { story, path: tp, off: 0 }));
    sel_result(s)
}

pub(super) fn merge(s: &mut Session, _: &Value) -> CmdResult {
    let (tp, _, _) = cell(s)?;
    let cells = selected_cells(s);
    if cells.len() < 2 {
        return Err(CmdError::Failed("select two or more cells to merge".into()));
    }
    let story = s.sel.focus.story;
    let (r0, r1) = (cells.iter().map(|x| x.0).min().unwrap_or(0), cells.iter().map(|x| x.0).max().unwrap_or(0));
    let t = s.doc.table_mut(story, &tp)?;
    let c0 = cells.iter().map(|x| x.1).min().unwrap_or(0);
    let c1 = cells.iter().map(|x| x.1).max().unwrap_or(0);
    let g0 = t.grid_col(r0, c0);
    let g1 = t.grid_col(r0, c1) + t.rows.get(r0).and_then(|r| r.cells.get(c1)).map(|c| c.span()).unwrap_or(1) - 1;
    t.merge(r0, r1, g0, g1);
    fix_caret(s, &tp, r0, c0)
}

/// The selected cells as Split Cells sees them: one entry per cell, a vertically merged cell
/// once (its top row), each as (top row, grid column).
pub fn split_targets(s: &Session) -> Vec<(usize, usize)> {
    let Ok((tp, _, _)) = cell(s) else { return Vec::new() };
    let Some(t) = s.doc.table(s.sel.focus.story, &tp) else { return Vec::new() };
    let mut v: Vec<(usize, usize)> = selected_cells(s)
        .into_iter()
        .filter(|&(r, c)| t.rows.get(r).is_some_and(|row| c < row.cells.len()))
        .map(|(r, c)| (t.vertical_extent(r, c).map_or(r, |(top, _)| top), t.grid_col(r, c)))
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Split Cells: the caret's cell, or the selected cells (merged first unless `mergeFirst` is
/// false), into `columns` × `rows` cells.
pub(super) fn split(s: &mut Session, v: &Value) -> CmdResult {
    let cols = p::u64(v, "columns").unwrap_or(2).clamp(1, 63) as usize;
    let rows = p::u64(v, "rows").unwrap_or(1).clamp(1, 63) as usize;
    let mut cells = split_targets(s);
    let merge_first = cells.len() > 1 && p::bool(v, "mergeFirst").unwrap_or(true);
    if merge_first {
        // As in Word: the merged cell splits into at most the rows it covered.
        let mut sel_rows: Vec<usize> = selected_cells(s).iter().map(|&(r, _)| r).collect();
        sel_rows.sort_unstable();
        sel_rows.dedup();
        if rows > sel_rows.len() {
            return Err(CmdError::Params(format!("The number must be between 1 and {}.", sel_rows.len())));
        }
        merge(s, &json!({}))?;
        cells.clear();
    } else if cells.len() > 1 && rows > 1 {
        // Word greys out the row count when the cells split one by one.
        return Err(CmdError::Params("several cells split one by one keep their rows: `rows` must be 1".into()));
    }
    let (tp, r, c) = cell(s)?;
    let t = s.doc.table_mut(s.sel.focus.story, &tp)?;
    if cells.is_empty() {
        cells.push((t.vertical_extent(r, c).map_or(r, |(top, _)| top), t.grid_col(r, c)));
    }
    // As in Word: a merged cell splits into 1 to its height rows; it never adds rows.
    if let [(top, g)] = cells[..]
        && let Some((_, k)) = t.cell_at_grid(top, g).and_then(|ci| t.vertical_extent(top, ci))
        && k > 1
        && rows > k
    {
        return Err(CmdError::Params(format!("The number must be between 1 and {k}.")));
    }
    // Rightmost grid column first, bottom up: a split only adds grid columns inside the cell it
    // splits, so the cells still to split keep their grid places. Each is found again by its grid
    // column when its turn comes.
    let first = cells.first().copied();
    cells.sort_unstable_by_key(|&(top, g)| std::cmp::Reverse((g, top)));
    for &(top, g) in &cells {
        let Some(ci) = t.cell_at_grid(top, g) else { continue };
        // 1 × 1 on a cell that was already merged down changes nothing in Word, at any height; a
        // cell just merged by Merge cells before split stays one cell.
        let height = t.vertical_extent(top, ci).map_or(1, |(_, k)| k);
        if !merge_first && cols == 1 && rows == 1 && height > 1 {
            continue;
        }
        if height > 1 && rows > 1 && !height.is_multiple_of(rows) {
            return Err(CmdError::Params(format!("The number must be a divisor of {height}.")));
        }
        if !t.split_cell_grid(top, ci, cols, rows) {
            return Err(CmdError::Failed(format!("can't split into {rows} rows: the table would get too many rows")));
        }
    }
    // The caret goes to the first part of the first cell (the top of a merged cell).
    let (top, g) = first.unwrap_or((r, 0));
    let c = t.cell_at_grid(top, g).unwrap_or(c);
    fix_caret(s, &tp, top, c)
}

pub(super) fn split_table(s: &mut Session, _: &Value) -> CmdResult {
    let (tp, r, _) = cell(s)?;
    if r == 0 {
        return Err(CmdError::Failed("can't split at the first row".into()));
    }
    let story = s.sel.focus.story;
    let t = s.doc.table_mut(story, &tp)?;
    let tail = t.split_off(r);
    let after = tp.with_last(tp.last() + 1);
    s.doc.insert_block(story, &after, Block::Para(Paragraph::new()))?;
    s.doc.insert_block(story, &after.with_last(after.last() + 1), Block::Table(tail))?;
    s.sel = Selection::caret(Pos { story, path: after, off: 0 });
    sel_result(s)
}

/// Insert Cells (Word's dialog): `shift: "right"` puts as many empty cells before the selected
/// cells of each row as are selected there, and the row's cells from there move right, keeping
/// their widths (the row then runs past the table's right edge, as in Word); `"down"` and
/// `"row"` insert entire rows above, as Word's Shift cells down does; `"column"` entire columns
/// to the left. The caret goes into the first new cell.
pub(super) fn insert_cells(s: &mut Session, v: &Value) -> CmdResult {
    match p::str(v, "shift").unwrap_or("down") {
        "down" | "row" => return row(s, false),
        "column" => return col(s, false),
        "right" => {}
        other => return Err(CmdError::Params(format!("`shift` is right, down, row or column, not `{other}`"))),
    }
    let (tp, r, _) = cell(s)?;
    // Per row: the first selected cell and how many are selected there.
    let mut rows: std::collections::BTreeMap<usize, (usize, usize)> = std::collections::BTreeMap::new();
    for (rr, cc) in selected_cells(s) {
        let e = rows.entry(rr).or_insert((cc, 0));
        e.0 = e.0.min(cc);
        e.1 += 1;
    }
    let story = s.sel.focus.story;
    let t = s.doc.table_mut(story, &tp)?;
    if rows.iter().any(|(rr, (_, n))| t.rows.get(*rr).is_none_or(|row| row.cells.len() + n > wordcraft_doc::table::MAX_COLS)) {
        return Err(CmdError::Failed("a row can't have more cells".into()));
    }
    shift_cells_right(t, &rows);
    sync_cell_widths(t);
    // A table with a width of its own grows with the row: the layout would squeeze it back.
    if t.props.width.is_some() || t.props.width_pct.is_some() {
        t.props.width = Some(t.grid.iter().sum());
        t.props.width_pct = None;
    }
    let first = rows.get(&r).map_or(0, |(c, _)| *c);
    fix_caret(s, &tp, r, first)
}

/// [`insert_cells`]'s table edit: the new cells go in and the grid is rebuilt from where every
/// row's cells now start and end. Rows left alone keep their cells' places; a vertical merge
/// the shift breaks ends there.
fn shift_cells_right(t: &mut wordcraft_doc::Table, rows: &std::collections::BTreeMap<usize, (usize, usize)>) {
    use wordcraft_doc::props::VMerge;
    let n = t.cols().max(1);
    let fallback = t.grid.last().copied().filter(|w| *w > 0.0).unwrap_or(72.0);
    let mut grid = t.grid.clone();
    grid.resize(n, fallback);
    let mut xs = vec![0.0f32];
    for w in &grid {
        xs.push(xs.last().copied().unwrap_or(0.0) + w.max(1.0));
    }
    let at = |g: usize| xs.get(g.min(n)).copied().unwrap_or(0.0);
    // Every row's cells as (start, end) x, with the new cells in.
    let mut spans: Vec<Vec<(f32, f32)>> = Vec::with_capacity(t.rows.len());
    for (ri, row) in t.rows.iter_mut().enumerate() {
        let mut g = row.first_grid();
        let mut cells: Vec<(f32, f32)> = row
            .cells
            .iter()
            .map(|c| {
                let x = (at(g), at(g + c.span()));
                g += c.span();
                x
            })
            .collect();
        if let Some(&(first, count)) = rows.get(&ri) {
            let start = cells.get(first).map_or_else(|| cells.last().map_or(at(row.first_grid()), |c| c.1), |c| c.0);
            let widths: Vec<f32> = cells.iter().map(|(a, b)| b - a).collect();
            let mut fresh = Vec::with_capacity(count);
            for k in 0..count {
                let like = row.cells.get(first + k).or(row.cells.last());
                let mut nc = wordcraft_doc::Cell::empty();
                if let Some(l) = like {
                    nc.props = l.props.clone();
                }
                nc.props.span = 1;
                nc.props.vmerge = VMerge::None;
                fresh.push((nc, widths.get(first + k).or(widths.last()).copied().unwrap_or(fallback)));
            }
            for c in row.cells.iter_mut().skip(first) {
                c.props.vmerge = VMerge::None;
            }
            let mut ws: Vec<f32> = widths[..first.min(widths.len())].to_vec();
            ws.extend(fresh.iter().map(|(_, w)| *w));
            ws.extend(widths.iter().skip(first));
            for (k, (nc, _)) in fresh.into_iter().enumerate() {
                row.cells.insert(first + k, nc);
            }
            let mut x = cells.first().map_or(start, |c| c.0);
            cells = ws
                .iter()
                .map(|w| {
                    let c = (x, x + w);
                    x += w;
                    c
                })
                .collect();
        }
        spans.push(cells);
    }
    // The grid: every place a cell starts or ends.
    let mut lines: Vec<f32> = std::iter::once(0.0).chain(spans.iter().flatten().flat_map(|(a, b)| [*a, *b])).collect();
    lines.sort_by(f32::total_cmp);
    lines.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    let line = |x: f32| lines.iter().enumerate().min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())).map_or(0, |(i, _)| i);
    let cols = lines.len().saturating_sub(1);
    t.grid = lines.windows(2).map(|w| w[1] - w[0]).collect();
    for (row, cells) in t.rows.iter_mut().zip(&spans) {
        let Some((first, last)) = cells.first().zip(cells.last()) else { continue };
        row.props.grid_before = u32::try_from(line(first.0)).unwrap_or(0);
        row.props.grid_after = u32::try_from(cols.saturating_sub(line(last.1))).unwrap_or(0);
        for (c, (a, b)) in row.cells.iter_mut().zip(cells) {
            c.props.span = u32::try_from(line(*b).saturating_sub(line(*a)).max(1)).unwrap_or(1);
        }
    }
    // A merge continued from a cell that isn't above it any more ends.
    for ri in 1..t.rows.len() {
        for ci in 0..t.rows[ri].cells.len() {
            if t.rows[ri].cells[ci].props.vmerge != VMerge::Continue {
                continue;
            }
            let g = t.grid_col(ri, ci);
            let span = t.rows[ri].cells[ci].span();
            let above = t.cell_at_grid(ri - 1, g).filter(|&cj| t.grid_col(ri - 1, cj) == g).and_then(|cj| t.rows[ri - 1].cells.get(cj));
            if !above.is_some_and(|a| a.span() == span && a.props.vmerge != VMerge::None) {
                t.rows[ri].cells[ci].props.vmerge = VMerge::None;
            }
        }
    }
}
