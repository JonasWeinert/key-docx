//! Incremental pagination (Key): a layout after an edit lays out again only from a little before
//! the first edited block, and stops as soon as its page breaks are those of the layout before.
//!
//! A full pass records a [`Checkpoint`] at the first block boundary of each page: the walk state
//! (the page builder with the page it is filling, and the walk state of [`Ctx`]) as it was before
//! that block was placed. The next layout of the same document with the same options and inputs
//! ([`Walk`]) finds the edited blocks by their shared pointers, starts from the last checkpoint
//! [`LOOKAHEAD`] blocks or more before them, and after the edited blocks compares each checkpoint
//! it records with the old one at that block: when they are the same, the rest of the walk would
//! be the old one, so its pages are taken from the old layout. Anything this doesn't model (other
//! views, linked text boxes, floats placed above their anchors, balanced columns, turned
//! sections, blocks added or removed) lays the document out in full, as before.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock};

use wordcraft_doc::numbering::Counters;
use wordcraft_doc::props::TextDirection;
use wordcraft_doc::{Block, Document, Part};

use super::cache::Totals;
use super::ctx::{Ctx, Joining};
use super::fields::{FieldCtx, NoteNum};
use super::floats::{EarlyFloats, WrapArea};
use super::notes::{NoteBox, NoteSeps};
use super::page::PageBuilder;
use super::placed::Placed;
use super::{HideDeleted, LayoutOptions, Page, SectionProps, ViewMode, para};

/// Blocks placed before an edited one can depend on it: keep with next looks this far ahead
/// (`next_first_line` follows a chain of up to 9 paragraphs). A resumed walk starts at least this
/// many blocks before the first edited block.
pub(crate) const LOOKAHEAD: usize = 12;

/// The pages a detached [`PageBuilder`] points at until it is attached again.
static NO_SECT: LazyLock<SectionProps> = LazyLock::new(SectionProps::default);
static NO_EARLY: LazyLock<EarlyFloats> = LazyLock::new(EarlyFloats::new);

/// Where a section's pages start and end (`pass::Tops`), kept with a checkpoint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Tops {
    pub(crate) body: f32,
    pub(crate) first: f32,
    pub(crate) foot: f32,
    pub(crate) first_foot: f32,
}

/// The walk state of [`Ctx`] between blocks: everything a pass changes as it goes, but its caches
/// (pure, so a resumed pass starts them empty) and what it collects (floats placed above their
/// anchors, kept by block in [`End`]).
#[derive(Clone)]
pub(crate) struct CtxState {
    counters: Counters,
    fields: FieldCtx,
    eq_count: u32,
    /// Text boxes laid out so far in the whole walk (`Ctx::boxes` counts from where the pass
    /// started: see [`Run::boxes_from`]).
    pub(crate) boxes: usize,
    grid: para::Grid,
    hide_deleted: HideDeleted,
    uses_totals: bool,
    track_totals: bool,
    pct_base: Option<f32>,
    joined: Option<Joining>,
    pub(crate) header_repeats: usize,
}

impl CtxState {
    /// The state of `ctx`; `None` while something is half done (a header's pin, a joined copy).
    pub(crate) fn of(ctx: &Ctx, boxes_from: usize) -> Option<CtxState> {
        // Every field is named, so a field added upstream has to be thought about here.
        let Ctx {
            doc: _,
            cache: _,
            opts: _,
            counters,
            fields,
            notes_hash: _,
            numbers: _,
            eq_count,
            boxes,
            chains: _,
            grid,
            hide_deleted,
            uses_totals,
            track_totals,
            pct_base,
            quiet_marks: _,
            joined,
            stacked_marks: _,
            mirror: _,
            table_keys: _,
            pin,
            footer_wraps: _,
            header_tables: _,
            fitted: _,
            floats_above: _,
            hf: _,
            alphas: _,
            header_repeats,
        } = ctx;
        if pin.is_some() || boxes.inside() || fields.styleref.is_some() || !fields.page_from.is_empty() {
            return None;
        }
        Some(CtxState {
            counters: counters.clone(),
            fields: fields.clone(),
            eq_count: *eq_count,
            boxes: boxes_from.saturating_add(boxes.total()),
            grid: *grid,
            hide_deleted: *hide_deleted,
            uses_totals: *uses_totals,
            track_totals: *track_totals,
            pct_base: *pct_base,
            joined: *joined,
            header_repeats: *header_repeats,
        })
    }

    /// Puts the state back into `ctx`, whose text box count starts again from zero: the
    /// walk's count goes on from `self.boxes`.
    pub(crate) fn restore(&self, ctx: &mut Ctx) {
        ctx.counters = self.counters.clone();
        ctx.fields = self.fields.clone();
        ctx.eq_count = self.eq_count;
        ctx.boxes = wordcraft_doc::BoxBudget::default();
        ctx.grid = self.grid;
        ctx.hide_deleted = self.hide_deleted;
        ctx.uses_totals = self.uses_totals;
        ctx.track_totals = self.track_totals;
        ctx.pct_base = self.pct_base;
        ctx.joined = self.joined;
        ctx.header_repeats = self.header_repeats;
    }

    /// The same state, but for what only counts (text boxes laid out, header rows repeated).
    fn same(&self, o: &CtxState) -> bool {
        let (a, b) = (&self.fields, &o.fields);
        self.counters == o.counters
            && a.page == b.page
            && a.page_format == b.page_format
            && a.pages == b.pages
            && a.section_pages == b.section_pages
            && a.section == b.section
            && a.bookmarks_key == b.bookmarks_key
            && a.output == b.output
            && self.eq_count == o.eq_count
            && self.grid == o.grid
            && self.hide_deleted == o.hide_deleted
            && self.uses_totals == o.uses_totals
            && self.track_totals == o.track_totals
            && self.pct_base.map(f32::to_bits) == o.pct_base.map(f32::to_bits)
            && self.joined.is_none()
            && o.joined.is_none()
    }
}

/// The walk state before a block that is the first to start on its page (or the first of the
/// document).
pub(crate) struct Checkpoint {
    pub(crate) block: usize,
    /// The section being laid out, with its page geometry.
    pub(crate) si: usize,
    pub(crate) tops: Tops,
    /// Pages so far, the last being filled: [`Checkpoint::page`].
    pub(crate) pages: usize,
    pub(crate) page: Page,
    /// The page builder without its pages.
    pub(crate) pb: PageBuilder<'static>,
    pub(crate) ctx: CtxState,
    pub(crate) prev_turn: TextDirection,
    pub(crate) boxes_discarded: usize,
    pub(crate) endnotes: VecDeque<(u32, usize)>,
}

/// The walk state when the walk ended (after the endnotes and the pages' finishing).
pub(crate) struct End {
    pub(crate) ctx: CtxState,
    /// [`Ctx::floats_above`], by block.
    pub(crate) floats: HashMap<(usize, usize), Option<(usize, WrapArea)>>,
    pub(crate) boxes_discarded: usize,
}

impl End {
    /// The state `ctx` ended the walk of `run` with.
    pub(crate) fn of(ctx: &Ctx, run: &Run, boxes_discarded: usize) -> Option<End> {
        Some(End { ctx: CtxState::of(ctx, run.boxes_base())?, floats: ctx.floats_above.clone(), boxes_discarded })
    }
}

/// A finished pass, kept to lay the next version of its document out from.
pub(crate) struct Walk {
    /// The document laid out (its blocks shared with the one edited since).
    pub(crate) doc: Document,
    pub(crate) opts: LayoutOptions,
    pub(crate) env: u64,
    pub(crate) totals: Totals,
    pub(crate) note_pages: HashMap<u32, usize>,
    pub(crate) notes: Arc<HashMap<u32, NoteNum>>,
    /// `Ctx::stacked_marks` and `Ctx::quiet_marks`.
    pub(crate) marks: (Vec<usize>, Vec<usize>),
    pub(crate) checkpoints: Vec<Checkpoint>,
    /// The pages as the walk left them (before headers and footers).
    pub(crate) raw: Vec<Arc<Page>>,
    pub(crate) end: End,
    /// Its headers and footers, by page.
    pub(crate) hf: Vec<HfPage>,
    /// Key: revisions of paragraphs to lay out again although unchanged (their spelling answers
    /// came in: [`super::LayoutCache::drop_answered_proofing`]).
    pub(crate) reproof: Vec<u64>,
}

/// How a pass goes on from a [`Walk`]: from checkpoint `resume`, comparing checkpoints from block
/// `clean` on, the old walk's blocks after the edit `shift`ed to where they are now.
pub(crate) struct Plan {
    pub(crate) walk: Box<Walk>,
    pub(crate) resume: usize,
    pub(crate) clean: usize,
    pub(crate) shift: Shift,
    /// The blocks edited (by pointer): from `.0`, to `shift.from` in the old walk and to `.1` now.
    pub(crate) edited: (usize, usize),
}

impl Plan {
    /// The old walk's checkpoint at what is now block `block`, after the edited blocks.
    fn old_checkpoint(&self, block: usize) -> Option<usize> {
        let old = block.checked_add_signed(-self.shift.by)?;
        if old < self.shift.from {
            return None;
        }
        self.walk.checkpoints.binary_search_by_key(&old, |c| c.block).ok()
    }
}

/// Where the old walk's blocks are now: those from `from` on (after the edited ones) moved by
/// `by` (blocks put in or taken out), those before it where they were.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Shift {
    pub(crate) from: usize,
    pub(crate) by: isize,
}

impl Shift {
    pub(crate) fn block(self, b: usize) -> usize {
        if b >= self.from { b.saturating_add_signed(self.by) } else { b }
    }
    fn none(self) -> bool {
        self.by == 0
    }
    fn path(self, p: &mut wordcraft_doc::Path) {
        if let Some(b) = p.0.first_mut() {
            *b = u32::try_from(self.block(*b as usize)).unwrap_or(*b);
        }
    }
    fn items(self, items: &mut [Placed]) {
        for it in items {
            match it {
                Placed::Lines { story: wordcraft_doc::StoryRef::Body, path, .. }
                | Placed::Image { story: wordcraft_doc::StoryRef::Body, path, .. }
                | Placed::Graphic { story: wordcraft_doc::StoryRef::Body, path, .. }
                | Placed::Object { story: wordcraft_doc::StoryRef::Body, path, .. }
                | Placed::Cell { story: wordcraft_doc::StoryRef::Body, table: path, .. } => self.path(path),
                Placed::Shape { object: Some(pos), .. } if pos.story == wordcraft_doc::StoryRef::Body => self.path(&mut pos.path),
                Placed::Clip { items, .. } => self.items(items),
                _ => {}
            }
        }
    }
    /// The old walk's page `p` with its blocks where they are now.
    pub(crate) fn page(self, p: &mut Page) {
        if self.none() {
            return;
        }
        p.first_block = self.block(p.first_block);
        for t in &mut p.float_tables {
            self.path(t);
        }
        self.items(&mut p.items);
    }
    /// An old checkpoint with its blocks where they are now.
    fn checkpoint(self, c: &mut Checkpoint) {
        if self.none() {
            return;
        }
        c.block = self.block(c.block);
        self.page(&mut c.page);
        if let Some(j) = c.pb.joint.as_mut() {
            j.next = self.block(j.next);
        }
        if let Some(l) = c.pb.column_lines.as_mut() {
            l.first_block = self.block(l.first_block);
        }
        for n in c.pb.notes.iter_mut().chain(c.pb.carry.iter_mut()) {
            self.items(&mut n.items);
        }
    }
    /// The old walk's marks (block indices) outside the edited blocks, where they are now.
    fn marks(self, v: &[usize], edited: std::ops::Range<usize>) -> Vec<usize> {
        v.iter().filter(|b| !edited.contains(b)).map(|b| self.block(*b)).collect()
    }
}

/// Whether passes of this layout record checkpoints.
pub(crate) fn records(doc: &Document, opts: &LayoutOptions, early: &EarlyFloats) -> bool {
    static OFF: LazyLock<bool> = LazyLock::new(|| std::env::var_os("WORDCRAFT_NO_INCREMENTAL").is_some_and(|v| !v.is_empty()));
    !*OFF
        && opts.view == ViewMode::Print
        && !opts.output_page_refs
        && !opts.comment_balloons
        && early.is_empty()
        && !doc.parts.values().any(|p| p.body.next.is_some())
        && !doc.sections().iter().any(|(_, s)| s.text_direction.is_turned())
}

/// The plan for laying `doc` out from `walk`, if it applies: same options (but the word being
/// typed), environment and pass inputs, the same document outside the body, and the same
/// number of blocks.
pub(crate) fn plan(
    walk: Box<Walk>,
    doc: &Document,
    opts: &LayoutOptions,
    env: u64,
    (totals, note_pages): (&Totals, &HashMap<u32, usize>),
) -> Option<Plan> {
    let w = walk;
    if w.env != env || !same_opts(&w.opts, opts) || w.totals != *totals || w.note_pages != *note_pages || !same_besides_body(&w.doc, doc) {
        return None;
    }
    // The blocks before and after the edited ones are the same blocks (shared).
    let (old, new) = (&w.doc.body, &doc.body);
    let before = old.iter().zip(new.iter()).take_while(|(a, b)| Arc::ptr_eq(a, b)).count();
    let after = old.iter().rev().zip(new.iter().rev()).take_while(|(a, b)| Arc::ptr_eq(a, b)).count().min(old.len().min(new.len()) - before);
    let by = new.len() as isize - old.len() as isize;
    let mut shift = Shift { from: old.len() - after, by };
    let mut edited = (before, new.len() - after);
    // The edited blocks, now: `lo..hi`.
    let (mut lo, mut hi) = (before, new.len() - after);
    if lo == hi && by == 0 {
        // Nothing in the body changed.
        (lo, hi) = (new.len(), new.len());
    }
    // The word being typed shows no squiggle: its paragraph, and the one it left, look different.
    if w.opts.typing_word != opts.typing_word {
        for t in [w.opts.typing_word, opts.typing_word].into_iter().flatten() {
            // A paragraph gone from the body was edited, and its block is among those changed;
            // one outside it (a note, a header) can't be told apart here.
            match block_with_rev(doc, t.rev) {
                Some(b) => (lo, hi) = (lo.min(b), hi.max(b + 1)),
                None if block_with_rev(&w.doc, t.rev).is_some() => {}
                None => return None,
            }
        }
    }
    // Paragraphs whose spelling answers came in are laid out again; outside the body (a header,
    // a note) the plan can't place them, so everything is.
    let mut reproof: Option<(usize, usize)> = None;
    for &rev in &w.reproof {
        // A footnote's paragraph is placed with the block holding its reference; a header's, an
        // endnote's or a text box's can't be placed here, so everything is laid out (from the
        // cached paragraph layouts).
        let block = block_with_rev(doc, rev).or_else(|| {
            let (id, _) = doc.parts.iter().find(|(_, p)| has_rev(&p.blocks, rev))?;
            Some(if doc.parts.get(id).is_some_and(|p| p.kind == wordcraft_doc::PartKind::Footnote) { block_with_note(doc, *id)? } else { usize::MAX })
        });
        match block {
            Some(usize::MAX) => return None,
            Some(b) => reproof = Some(reproof.map_or((b, b + 1), |(a, c)| (a.min(b), c.max(b + 1)))),
            None => {}
        }
    }
    if let Some((a, c)) = reproof {
        if (lo, hi) == (new.len(), new.len()) && by == 0 {
            // Nothing else changed: just those blocks, as if they were edited (the old walk's
            // pages after them are met again at once).
            (lo, hi) = (a, c);
            shift = Shift { from: c, by: 0 };
            edited = (a, c);
        } else {
            (lo, hi) = (lo.min(a), hi.max(c));
        }
    }
    let resume = w.checkpoints.iter().rposition(|c| resumable(c) && (c.block == 0 || c.block + LOOKAHEAD <= lo))?;
    // A block reads the one before it (whether it follows a section break, its borders): the
    // first one after the edit can't meet the old walk yet.
    Some(Plan { walk: w, resume, clean: hi.saturating_add(1), shift, edited })
}

/// The top-level block holding the paragraph with revision `rev` (in a table's cells too).
fn block_with_rev(doc: &Document, rev: u64) -> Option<usize> {
    doc.body.iter().position(|b| has_rev(std::slice::from_ref(b), rev))
}

/// The top-level block holding the reference to note part `id` (in a table's cells too).
fn block_with_note(doc: &Document, id: u32) -> Option<usize> {
    fn has(blocks: &[Arc<Block>], id: u32) -> bool {
        blocks.iter().any(|b| match &**b {
            Block::Para(p) => p.objects.iter().any(|o| matches!(o, wordcraft_doc::InlineObject::NoteRef { id: n, .. } if *n == id)),
            Block::Table(t) => t.rows.iter().any(|r| r.cells.iter().any(|c| has(&c.blocks, id))),
        })
    }
    doc.body.iter().position(|b| has(std::slice::from_ref(b), id))
}

/// Whether one of `blocks` holds the paragraph with revision `rev` (in a table's cells too).
fn has_rev(blocks: &[Arc<Block>], rev: u64) -> bool {
    blocks.iter().any(|b| match &**b {
        Block::Para(p) => p.rev == rev,
        Block::Table(t) => t.rows.iter().any(|r| r.cells.iter().any(|c| has_rev(&c.blocks, rev))),
    })
}

fn same_opts(a: &LayoutOptions, b: &LayoutOptions) -> bool {
    LayoutOptions { typing_word: None, ..a.clone() } == LayoutOptions { typing_word: None, ..b.clone() }
}

/// Whether `a` and `b` differ at most in their body's blocks (shared parts compared by pointer), and
/// in revisions `b` adds.
fn same_besides_body(a: &Document, b: &Document) -> bool {
    let part = |(ka, pa): (&u32, &Part), (kb, pb): (&u32, &Part)| {
        ka == kb
            && pa.kind == pb.kind
            && pa.body == pb.body
            && pa.blocks.len() == pb.blocks.len()
            && pa.blocks.iter().zip(&pb.blocks).all(|(x, y)| Arc::ptr_eq(x, y))
    };
    let media = a.media.len() == b.media.len() && a.media.iter().zip(&b.media).all(|((ka, va), (kb, vb))| ka == kb && Arc::ptr_eq(va, vb));
    a.last_section == b.last_section
        && a.parts.len() == b.parts.len()
        && a.parts.iter().zip(&b.parts).all(|(x, y)| part(x, y))
        && (Arc::ptr_eq(&a.styles, &b.styles) || a.styles == b.styles)
        && (Arc::ptr_eq(&a.numbering, &b.numbering) || a.numbering == b.numbering)
        && media
        && a.settings == b.settings
        && a.core == b.core
        && a.comments == b.comments
        // Layout looks revisions up by index (whether a deletion is a move's): new ones added at
        // the end (typing with Track Changes on) change none of what it found.
        && b.revisions.starts_with(&a.revisions)
        && a.sources == b.sources
        && a.custom_props == b.custom_props
        && a.footnote_separators == b.footnote_separators
        && a.endnote_separators == b.endnote_separators
        && a.glossary == b.glossary
        && a.fit_state == b.fit_state
}

/// `pb` without its pages, pointing nowhere: a checkpoint's copy.
pub(crate) fn detach(pb: &PageBuilder<'_>) -> PageBuilder<'static> {
    // Every field is named, so a field added upstream has to be thought about here.
    let PageBuilder {
        pages: _,
        sect: _,
        page_format,
        sect_idx,
        col,
        cols,
        y,
        top,
        page_top,
        bottom,
        number,
        web,
        notes,
        carry,
        orig_bottom,
        prev,
        after_break_mark,
        joint,
        next_starts_page,
        restart_at,
        excl,
        float_tables,
        line_no,
        page_items_start,
        block_marks,
        page_valign,
        seps,
        para_end,
        behind,
        max_y,
        content_bottom,
        balance,
        relaxed,
        col_break_page,
        sect_beneath,
        beneath,
        foot_top,
        early: _,
        seeded,
        settle,
        column_lines,
    } = pb;
    PageBuilder {
        pages: Vec::new(),
        sect: &NO_SECT,
        page_format: *page_format,
        sect_idx: *sect_idx,
        col: *col,
        cols: cols.clone(),
        y: *y,
        top: *top,
        page_top: *page_top,
        bottom: *bottom,
        number: *number,
        web: *web,
        notes: notes.clone(),
        carry: carry.clone(),
        orig_bottom: *orig_bottom,
        prev: prev.clone(),
        after_break_mark: *after_break_mark,
        joint: *joint,
        next_starts_page: *next_starts_page,
        restart_at: *restart_at,
        excl: excl.clone(),
        float_tables: float_tables.clone(),
        line_no: *line_no,
        page_items_start: *page_items_start,
        block_marks: block_marks.clone(),
        page_valign: *page_valign,
        seps: seps.clone(),
        para_end: *para_end,
        behind: behind.clone(),
        max_y: *max_y,
        content_bottom: *content_bottom,
        balance: *balance,
        relaxed: *relaxed,
        col_break_page: *col_break_page,
        sect_beneath: *sect_beneath,
        beneath: *beneath,
        foot_top: *foot_top,
        early: &NO_EARLY,
        seeded: *seeded,
        settle: *settle,
        column_lines: column_lines.clone(),
    }
}

/// Whether two page builders (without their pages and references) are in the same state.
fn same_builder(a: &PageBuilder<'_>, b: &PageBuilder<'_>) -> bool {
    let f = |x: f32, y: f32| x.to_bits() == y.to_bits();
    let PageBuilder {
        pages: _,
        sect: _,
        page_format,
        sect_idx,
        col,
        cols,
        y,
        top,
        page_top,
        bottom,
        number,
        web,
        notes,
        carry,
        orig_bottom,
        prev,
        after_break_mark,
        joint,
        next_starts_page,
        restart_at,
        excl,
        float_tables,
        line_no,
        page_items_start,
        block_marks,
        page_valign,
        seps,
        para_end,
        behind,
        max_y,
        content_bottom,
        balance,
        relaxed,
        col_break_page,
        sect_beneath,
        beneath,
        foot_top,
        early: _,
        seeded,
        settle,
        column_lines,
    } = a;
    *page_format == b.page_format
        && *sect_idx == b.sect_idx
        && *col == b.col
        && *cols == b.cols
        && f(*y, b.y)
        && f(*top, b.top)
        && f(*page_top, b.page_top)
        && f(*bottom, b.bottom)
        && *number == b.number
        && *web == b.web
        && same_notes(notes, &b.notes)
        && same_notes(carry, &b.carry)
        && f(*orig_bottom, b.orig_bottom)
        && *prev == b.prev
        && *after_break_mark == b.after_break_mark
        && format!("{joint:?}") == format!("{:?}", b.joint)
        && *next_starts_page == b.next_starts_page
        && *restart_at == b.restart_at
        && excl.len() == b.excl.len()
        && excl.iter().zip(&b.excl).all(|(x, y)| same_area(x, y))
        && *float_tables == b.float_tables
        && *line_no == b.line_no
        && *page_items_start == b.page_items_start
        && *block_marks == b.block_marks
        && *page_valign == b.page_valign
        && same_seps(seps, &b.seps)
        && *para_end == b.para_end
        && behind.last() == b.behind.last()
        && behind.len() == b.behind.len()
        && f(*max_y, b.max_y)
        && f(*content_bottom, b.content_bottom)
        && *balance == b.balance
        && *relaxed == b.relaxed
        && *col_break_page == b.col_break_page
        && *sect_beneath == b.sect_beneath
        && *beneath == b.beneath
        && f(*foot_top, b.foot_top)
        && *seeded == b.seeded
        && *settle == b.settle
        && format!("{column_lines:?}") == format!("{:?}", b.column_lines)
}

fn same_notes(a: &[NoteBox], b: &[NoteBox]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| x.id == y.id && x.h.to_bits() == y.h.to_bits() && x.cont == y.cont && same_items(&x.items, &y.items))
}

fn same_seps(a: &NoteSeps, b: &NoteSeps) -> bool {
    let one = |x: &Option<(Vec<Placed>, f32)>, y: &Option<(Vec<Placed>, f32)>| match (x, y) {
        (None, None) => true,
        (Some((xi, xh)), Some((yi, yh))) => xh.to_bits() == yh.to_bits() && same_items(xi, yi),
        _ => false,
    };
    one(&a.sep, &b.sep) && one(&a.cont, &b.cont) && one(&a.notice, &b.notice)
}

fn same_area(a: &WrapArea, b: &WrapArea) -> bool {
    a.0 == b.0
        && a.1 == b.1
        && match (&a.2, &b.2) {
            (None, None) => true,
            (Some(x), Some(y)) => Arc::ptr_eq(x, y) || **x == **y,
            _ => false,
        }
        && a.3 == b.3
        && a.4 == b.4
}

/// Whether two pages are the same (paragraph layouts compared by pointer: the cache hands out the
/// same one for the same paragraph in the same place).
pub(crate) fn same_page(a: &Page, b: &Page) -> bool {
    a.w.to_bits() == b.w.to_bits()
        && a.h.to_bits() == b.h.to_bits()
        && a.section == b.section
        && a.number == b.number
        && a.body == b.body
        && a.header_story == b.header_story
        && a.footer_story == b.footer_story
        && a.hf_slot == b.hf_slot
        && a.first_block == b.first_block
        && a.markup.to_bits() == b.markup.to_bits()
        && a.float_tables == b.float_tables
        && same_items(&a.items, &b.items)
        && same_items(&a.header, &b.header)
        && same_items(&a.footer, &b.footer)
}

pub(crate) fn same_items(a: &[Placed], b: &[Placed]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_item(x, y))
}

fn same_item(a: &Placed, b: &Placed) -> bool {
    let f = |x: &f32, y: &f32| x.to_bits() == y.to_bits();
    match (a, b) {
        (
            Placed::Lines { story, path, para, l0, l1, x, y, turn },
            Placed::Lines { story: s2, path: p2, para: a2, l0: m0, l1: m1, x: x2, y: y2, turn: t2 },
        ) => story == s2 && path == p2 && Arc::ptr_eq(para, a2) && l0 == m0 && l1 == m1 && f(x, x2) && f(y, y2) && turn == t2,
        (Placed::Fill { rect, color }, Placed::Fill { rect: r2, color: c2 }) => rect == r2 && color == c2,
        (Placed::Rule { x0, y0, x1, y1, border }, Placed::Rule { x0: a0, y0: b0, x1: a1, y1: b1, border: c }) => {
            f(x0, a0) && f(y0, b0) && f(x1, a1) && f(y1, b1) && border == c
        }
        (
            Placed::Image { rect, media, crop, story, path, off, spin, fx },
            Placed::Image { rect: r2, media: m2, crop: c2, story: s2, path: p2, off: o2, spin: sp2, fx: fx2 },
        ) => rect == r2 && media == m2 && crop == c2 && story == s2 && path == p2 && off == o2 && spin == sp2 && fx == fx2,
        (
            Placed::Shape { rect, kind, fill, stroke, stroke_width, freeform, effects, spin, extra, object, alt },
            Placed::Shape {
                rect: r2,
                kind: k2,
                fill: f2,
                stroke: s2,
                stroke_width: w2,
                freeform: ff2,
                effects: e2,
                spin: sp2,
                extra: x2,
                object: o2,
                alt: a2,
            },
        ) => {
            rect == r2
                && kind == k2
                && fill == f2
                && stroke == s2
                && f(stroke_width, w2)
                && match (freeform, ff2) {
                    (None, None) => true,
                    (Some(x), Some(y)) => Arc::ptr_eq(x, y) || **x == **y,
                    _ => false,
                }
                && effects == e2
                && spin == sp2
                && extra == x2
                && object == o2
                && alt == a2
        }
        (
            Placed::Graphic { rect, graphic, story, path, off, spin },
            Placed::Graphic { rect: r2, graphic: g2, story: s2, path: p2, off: o2, spin: sp2 },
        ) => rect == r2 && Arc::ptr_eq(graphic, g2) && story == s2 && path == p2 && off == o2 && spin == sp2,
        (Placed::Clip { rect, spin, items }, Placed::Clip { rect: r2, spin: s2, items: i2 }) => rect == r2 && spin == s2 && same_items(items, i2),
        (
            Placed::Cell { rect, covered, table, row, cell, story, clip },
            Placed::Cell { rect: r2, covered: c2, table: t2, row: w2, cell: e2, story: s2, clip: k2 },
        ) => rect == r2 && covered == c2 && table == t2 && row == w2 && cell == e2 && story == s2 && clip == k2,
        (
            Placed::Object { rect, spin, story, path, off, text_box, wrap, origin, group_boxes },
            Placed::Object { rect: r2, spin: s2, story: t2, path: p2, off: o2, text_box: b2, wrap: w2, origin: g2, group_boxes: gb2 },
        ) => rect == r2 && spin == s2 && story == t2 && path == p2 && off == o2 && text_box == b2 && wrap == w2 && origin == g2 && group_boxes == gb2,
        _ => false,
    }
}

/// Recording and resuming within one pass.
#[derive(Default)]
pub(crate) struct Run {
    /// Whether this pass records checkpoints.
    pub(crate) record: bool,
    plan: Option<Plan>,
    /// Whether the walk has resumed from the plan's checkpoint.
    resumed: bool,
    /// Checkpoints recorded by this pass.
    checkpoints: Vec<Checkpoint>,
    /// Pages when the last checkpoint was recorded.
    last_pages: usize,
    /// The first page this pass laid out (the ones before are the old layout's).
    pub(crate) fresh_from: usize,
    /// Text boxes the walk had laid out before this pass started, and after it stopped (the old
    /// walk's rest): `Ctx::boxes` counts this pass's.
    boxes_from: usize,
    boxes_rest: usize,
    /// The old checkpoint this pass met again (the rest is the old walk's), and the counts of
    /// the walk when it did: text boxes, header items repeated, text boxes discarded.
    converged: Option<(usize, (usize, usize, usize))>,
}

/// What the pass is at when a checkpoint is taken.
#[derive(Clone, Copy)]
pub(crate) struct Here<'s> {
    pub(crate) si: usize,
    pub(crate) sect: &'s SectionProps,
    pub(crate) tops: Tops,
    pub(crate) prev_turn: TextDirection,
    pub(crate) boxes_discarded: usize,
    pub(crate) endnotes: &'s VecDeque<(u32, usize)>,
}

/// Where a resumed walk goes on from.
pub(crate) struct Resumed {
    pub(crate) block: usize,
    pub(crate) tops: Tops,
    pub(crate) prev_turn: TextDirection,
    pub(crate) boxes_discarded: usize,
    pub(crate) endnotes: VecDeque<(u32, usize)>,
}

impl Run {
    /// How a pass of `doc` goes: recording checkpoints if they apply, from the cache's last walk
    /// if it does too.
    pub(crate) fn new(
        doc: &Document,
        cache: &mut super::LayoutCache,
        opts: &LayoutOptions,
        (early, marks): (&EarlyFloats, bool),
        inputs: (&Totals, &HashMap<u32, usize>),
    ) -> Run {
        if !records(doc, opts, early) || marks {
            return Run::default();
        }
        let plan = cache.walk.take().and_then(|w| plan(w, doc, opts, cache.env, inputs));
        Run { record: true, plan, ..Default::default() }
    }

    /// Drops the plan when what the pass works out from the whole document differs from the old
    /// walk's: the notes' numbers, the marks taking no room, the sections.
    pub(crate) fn check(&mut self, ctx: &Ctx, sections: &[(usize, &SectionProps)]) {
        let Some(p) = &self.plan else { return };
        let (w, shift) = (&p.walk, p.shift);
        // The blocks edited, in the old walk and now: their marks and section ends are new.
        let (edited_old, edited_new) = (p.edited.0..shift.from, p.edited.0..p.edited.1);
        let kept = |v: &[usize]| v.iter().filter(|b| !edited_new.contains(b)).copied().collect::<Vec<_>>();
        let old = w.doc.sections();
        let same = *w.notes == *ctx.fields.notes
            && shift.marks(&w.marks.0, edited_old.clone()) == kept(&ctx.stacked_marks)
            && shift.marks(&w.marks.1, edited_old.clone()) == kept(&ctx.quiet_marks)
            && old.len() == sections.len()
            && old
                .iter()
                .zip(sections)
                .all(|((ea, sa), (eb, sb))| *sa == *sb && (shift.block(*ea) == *eb || (edited_old.contains(ea) && edited_new.contains(eb))));
        if !same {
            self.plan = None;
        }
    }

    /// The section the walk resumes in.
    pub(crate) fn resume_section(&self) -> Option<usize> {
        let p = self.plan.as_ref()?;
        p.walk.checkpoints.get(p.resume).map(|c| c.si)
    }

    /// Resumes the walk at the plan's checkpoint (once): `pb` and `ctx` as they were there.
    pub(crate) fn resume<'p>(&mut self, ctx: &mut Ctx, pb: &mut PageBuilder<'p>, sect: &'p SectionProps, early: &'p EarlyFloats) -> Option<Resumed> {
        if self.resumed {
            return None;
        }
        let p = self.plan.as_ref()?;
        let c = p.walk.checkpoints.get(p.resume)?;
        self.resumed = true;
        let mut b: PageBuilder<'p> = c.pb.clone();
        b.sect = sect;
        b.early = early;
        let before = c.pages.saturating_sub(1);
        b.pages = stand_ins(p.walk.raw.get(..before).unwrap_or_default());
        b.pages.push(c.page.clone());
        *pb = b;
        c.ctx.restore(ctx);
        ctx.floats_above = p.walk.end.floats.iter().filter(|((blk, _), _)| *blk < c.block).map(|(k, v)| (*k, v.clone())).collect();
        self.fresh_from = before;
        self.last_pages = before;
        self.boxes_from = c.ctx.boxes;
        Some(Resumed { block: c.block, tops: c.tops, prev_turn: c.prev_turn, boxes_discarded: c.boxes_discarded, endnotes: c.endnotes.clone() })
    }

    /// Before block `block` is placed: record a checkpoint if it is the first to start on its
    /// page, and see whether the walk is back on the old one's. True when it is: stop.
    pub(crate) fn at_block(&mut self, ctx: &Ctx, pb: &PageBuilder<'_>, block: usize, here: Here<'_>) -> bool {
        if !self.record || pb.pages.len() <= self.last_pages || !std::ptr::eq(pb.sect, here.sect) || pb.balance.is_some() {
            return false;
        }
        let (Some(page), Some(state)) = (pb.pages.last(), CtxState::of(ctx, self.boxes_from)) else { return false };
        self.last_pages = pb.pages.len();
        let ck = Checkpoint {
            block,
            si: here.si,
            tops: here.tops,
            pages: pb.pages.len(),
            page: page.clone(),
            pb: detach(pb),
            ctx: state,
            prev_turn: here.prev_turn,
            boxes_discarded: here.boxes_discarded,
            endnotes: here.endnotes.clone(),
        };
        if let Some(plan) = &self.plan
            && self.resumed
            && block >= plan.clean
            && let Some(k) = plan.old_checkpoint(block)
            && let Some(old) = plan.walk.checkpoints.get(k)
            && if plan.shift.none() { same_checkpoint(old, &ck) } else { same_checkpoint(&shifted(old, plan.shift), &ck) }
        {
            self.converged = Some((k, (ck.ctx.boxes, ck.ctx.header_repeats, ck.boxes_discarded)));
            return true;
        }
        self.checkpoints.push(ck);
        false
    }

    pub(crate) fn converged(&self) -> bool {
        self.converged.is_some()
    }

    /// The walk stopped where the old one went on the same: its pages so far (the one being
    /// filled left out: the old walk's is the same) and the old walk's after them, with `ctx` and
    /// `boxes_discarded` as the old walk ended.
    pub(crate) fn splice(&mut self, ctx: &mut Ctx, mut pages: Vec<Page>, boxes_discarded: &mut usize) -> Vec<Arc<Page>> {
        let (Some(p), Some((k, (boxes, repeats, discarded)))) = (&self.plan, self.converged) else { return Vec::new() };
        let w = &p.walk;
        let Some(c) = w.checkpoints.get(k) else { return Vec::new() };
        let mut raw: Vec<Arc<Page>> = w.raw.get(..self.fresh_from).unwrap_or_default().to_vec();
        pages.truncate(c.pages.saturating_sub(1));
        raw.extend(pages.drain(self.fresh_from.min(pages.len())..).map(Arc::new));
        let shift = p.shift;
        raw.extend(w.raw.get(c.pages.saturating_sub(1)..).unwrap_or_default().iter().map(|pg| {
            if shift.none() {
                pg.clone()
            } else {
                let mut pg = (**pg).clone();
                shift.page(&mut pg);
                Arc::new(pg)
            }
        }));
        // The old walk's end, but for what this one counted.
        let own_boxes = std::mem::take(&mut ctx.boxes);
        w.end.ctx.restore(ctx);
        ctx.boxes = own_boxes;
        let (rest_boxes, rest_repeats, rest_discarded) = (
            w.end.ctx.boxes.saturating_sub(c.ctx.boxes),
            w.end.ctx.header_repeats.saturating_sub(c.ctx.header_repeats),
            w.end.boxes_discarded.saturating_sub(c.boxes_discarded),
        );
        ctx.header_repeats = repeats.saturating_add(rest_repeats);
        *boxes_discarded = discarded.saturating_add(rest_discarded);
        self.boxes_rest = rest_boxes;
        let _ = boxes;
        ctx.floats_above.extend(w.end.floats.iter().filter(|((blk, _), _)| *blk >= c.block).map(|((b, o), v)| ((shift.block(*b), *o), v.clone())));
        raw
    }

    /// The text boxes the walk laid out that `Ctx::boxes` doesn't count: before it resumed, and
    /// the old walk's after it stopped.
    pub(crate) fn boxes_base(&self) -> usize {
        self.boxes_from.saturating_add(self.boxes_rest)
    }

    /// The old walk's first `n` pages (a resumed walk goes on after them).
    pub(crate) fn old_pages(&self, n: usize) -> Vec<Arc<Page>> {
        match &self.plan {
            Some(p) if self.resumed => p.walk.raw.get(..n).unwrap_or_default().to_vec(),
            _ => Vec::new(),
        }
    }

    /// Whether this pass started from an old walk (its cache's `used` set is only what it laid
    /// out again).
    pub(crate) fn resumed(&self) -> bool {
        self.resumed
    }

    /// Keeps this pass's walk in the cache for the next layout: `raw` its pages before headers
    /// and footers, `end` its state when it ended.
    /// The last layout's headers and footers, if the walk ended as the last one did (headers
    /// see the walk's state: list numbers going on, say).
    pub(crate) fn hf_memo(&mut self, end: Option<&End>) -> HfMemo {
        let mut memo = HfMemo { usable: self.record, ..Default::default() };
        if let (Some(p), Some(end)) = (self.plan.as_mut(), end)
            && p.walk.end.ctx.same(&end.ctx)
        {
            memo.old = std::mem::take(&mut p.walk.hf);
        }
        memo
    }

    pub(crate) fn keep(mut self, ctx: &mut Ctx, (raw, hf): (Vec<Arc<Page>>, Vec<HfPage>), end: End, inputs: (&Totals, &HashMap<u32, usize>)) {
        if !self.record {
            return;
        }
        let mut checkpoints = Vec::new();
        if let Some(p) = self.plan.take() {
            let mut old = p.walk.checkpoints;
            let rest = match self.converged {
                Some((k, counts)) if k < old.len() => {
                    let mut rest = old.split_off(k);
                    // The old walk's counts after the meeting point go on from this walk's.
                    if let Some(first) = rest.first() {
                        let d = (
                            counts.0 as i64 - first.ctx.boxes as i64,
                            counts.1 as i64 - first.ctx.header_repeats as i64,
                            counts.2 as i64 - first.boxes_discarded as i64,
                        );
                        let add = |v: usize, d: i64| (v as i64).saturating_add(d).max(0) as usize;
                        for c in &mut rest {
                            p.shift.checkpoint(c);
                            c.ctx.boxes = add(c.ctx.boxes, d.0);
                            c.ctx.header_repeats = add(c.ctx.header_repeats, d.1);
                            c.boxes_discarded = add(c.boxes_discarded, d.2);
                        }
                    }
                    rest
                }
                _ => Vec::new(),
            };
            old.truncate(if self.resumed { p.resume } else { 0 });
            checkpoints = old;
            checkpoints.append(&mut self.checkpoints);
            checkpoints.extend(rest);
        } else {
            checkpoints.append(&mut self.checkpoints);
        }
        if checkpoints.is_empty() {
            return;
        }
        let walk = Walk {
            doc: ctx.doc.clone(),
            opts: ctx.opts.clone(),
            env: ctx.cache.env,
            totals: inputs.0.clone(),
            note_pages: inputs.1.clone(),
            notes: ctx.fields.notes.clone(),
            marks: (ctx.stacked_marks.clone(), ctx.quiet_marks.clone()),
            checkpoints,
            raw,
            end,
            hf,
            reproof: Vec::new(),
        };
        ctx.cache.walk = Some(Box::new(walk));
    }
}

/// A copy of old checkpoint `c` with its blocks where they are now (its counts left out).
fn shifted(c: &Checkpoint, shift: Shift) -> Checkpoint {
    let mut c = Checkpoint {
        block: c.block,
        si: c.si,
        tops: c.tops,
        pages: c.pages,
        page: c.page.clone(),
        pb: c.pb.clone(),
        ctx: c.ctx.clone(),
        prev_turn: c.prev_turn,
        boxes_discarded: c.boxes_discarded,
        endnotes: c.endnotes.clone(),
    };
    shift.checkpoint(&mut c);
    c
}

fn same_checkpoint(a: &Checkpoint, b: &Checkpoint) -> bool {
    a.block == b.block
        && a.si == b.si
        && a.tops == b.tops
        && a.pages == b.pages
        && a.prev_turn == b.prev_turn
        && a.endnotes == b.endnotes
        && a.ctx.same(&b.ctx)
        && same_builder(&a.pb, &b.pb)
        && same_page(&a.page, &b.page)
}

/// Pages standing in for the old layout's before a resumed walk's first: what the walk reads of
/// the pages before the one it fills (their section), the rest empty.
fn stand_ins(raw: &[Arc<Page>]) -> Vec<Page> {
    raw.iter().map(|p| Page { w: p.w, h: p.h, section: p.section, number: p.number, first_block: p.first_block, ..Default::default() }).collect()
}

/// Whether a walk can resume from `c`: the first page or one already holding text, which a walk
/// going on from it never takes back (only an empty page is: `take_back_break_page`).
fn resumable(c: &Checkpoint) -> bool {
    c.pages == 1 || c.page.items.len() > c.pb.page_items_start
}

/// The pass inputs the last walk settled on (page totals, footnotes numbered per page), when the
/// next layout has its options: a layout going on from it starts with them.
pub(crate) fn seed(cache: &super::LayoutCache, opts: &LayoutOptions) -> Option<(Totals, HashMap<u32, usize>)> {
    cache.walk.as_ref().filter(|w| same_opts(&w.opts, opts)).map(|w| (w.totals.clone(), w.note_pages.clone()))
}

/// Paragraph layouts a run of incremental layouts may add (each keystroke adds its paragraph's
/// new revision) before the ones of revisions gone are dropped ([`sweep`]).
const SWEEP_AFTER: usize = 64;

/// After a resumed pass: drop the cached layouts of paragraph revisions the document no longer
/// has, once the cache holds [`SWEEP_AFTER`] more than after the last full pass or sweep.
pub(crate) fn sweep(cache: &mut super::LayoutCache, doc: &Document) {
    if cache.paras.len() <= cache.kept_after_full.saturating_add(SWEEP_AFTER) {
        return;
    }
    fn revs(blocks: &[Arc<Block>], out: &mut std::collections::HashSet<u64>) {
        for b in blocks {
            match &**b {
                Block::Para(p) => {
                    out.insert(p.rev);
                }
                Block::Table(t) => {
                    for r in &t.rows {
                        for c in &r.cells {
                            revs(&c.blocks, out);
                        }
                    }
                }
            }
        }
    }
    let mut live = std::collections::HashSet::new();
    revs(&doc.body, &mut live);
    for p in doc.parts.values() {
        revs(&p.blocks, &mut live);
    }
    cache.paras.retain(|k, _| live.contains(&k.rev));
    cache.measures.retain(|k, _| live.contains(&k.rev));
    cache.kept_after_full = cache.paras.len();
}

/// Whether every incremental layout is checked against a full one (`WORDCRAFT_VERIFY_INCREMENTAL`
/// set, or [`verify_in_tests`]): a difference panics, naming the first page that differs.
pub(crate) fn verifying() -> bool {
    static ENV: LazyLock<bool> = LazyLock::new(|| std::env::var_os("WORDCRAFT_VERIFY_INCREMENTAL").is_some_and(|v| !v.is_empty()));
    #[cfg(test)]
    if VERIFY.with(std::cell::Cell::get) {
        return true;
    }
    *ENV || VERIFY_ALL.load(std::sync::atomic::Ordering::Relaxed)
}

static VERIFY_ALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Check every incremental layout against a full one from now on, in the whole process (tests
/// of the engine and the hosts on real documents): a difference panics.
pub fn verify_incremental(on: bool) {
    VERIFY_ALL.store(on, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
thread_local! {
    static VERIFY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Checks the incremental layouts `f` makes on this thread against full ones.
#[cfg(test)]
pub(crate) fn verify_in_tests<T>(f: impl FnOnce() -> T) -> T {
    let before = VERIFY.with(|v| v.replace(true));
    let out = f();
    VERIFY.with(|v| v.set(before));
    out
}

/// Panics if `l`, laid out incrementally, isn't the layout of `doc` laid out in full.
pub(crate) fn verify(doc: &Document, opts: &LayoutOptions, l: &super::DocLayout) {
    let full = super::layout(doc, &mut super::LayoutCache::new(), opts);
    if let Some(d) = difference(l, &full) {
        #[allow(clippy::panic)]
        {
            panic!("incremental layout differs from the full one: {d}");
        }
    }
}

/// Where layout `a` differs from `b` (paragraph layouts compared by their lines, so layouts from
/// different caches compare), `None` when they don't.
pub(crate) fn difference(a: &super::DocLayout, b: &super::DocLayout) -> Option<String> {
    if a.pages.len() != b.pages.len() {
        return Some(format!("{} pages, not {}", a.pages.len(), b.pages.len()));
    }
    for (i, (pa, pb)) in a.pages.iter().zip(&b.pages).enumerate() {
        let (fa, fb) = (page_print(pa), page_print(pb));
        if fa != fb {
            let k = fa.iter().zip(&fb).position(|(x, y)| x != y).unwrap_or(fa.len().min(fb.len()));
            return Some(format!(
                "page {i}, line {k}:\n  incremental {}\n  full        {}",
                fa.get(k).map_or("(none)", String::as_str),
                fb.get(k).map_or("(none)", String::as_str)
            ));
        }
    }
    if a.text_boxes != b.text_boxes {
        return Some(format!("{} text boxes laid out, not {}", a.text_boxes, b.text_boxes));
    }
    let index = |l: &super::DocLayout| {
        let mut v: Vec<_> = l.index.iter().map(|(k, v)| format!("{k:?} {v:?}")).collect();
        v.sort();
        v
    };
    (index(a) != index(b)).then(|| "the line index differs".to_string())
}

/// A page as text: its geometry and each item, a paragraph's by its lines.
fn page_print(p: &Page) -> Vec<String> {
    let mut out = vec![format!(
        "{} x {} section {} number {} body {:?} first {} slot {:?} hf {:?}/{:?} tables {:?}",
        p.w, p.h, p.section, p.number, p.body, p.first_block, p.hf_slot, p.header_story, p.footer_story, p.float_tables
    )];
    for (list, name) in [(&p.items, "item"), (&p.header, "header"), (&p.footer, "footer")] {
        for it in list {
            out.push(match it {
                Placed::Lines { story, path, para, l0, l1, x, y, turn } => format!(
                    "{name} lines {story:?} {path:?} {l0}..{l1} at {x},{y} {turn:?} height {} lines {:?} label {:?} issues {:?}",
                    para.height, para.lines, para.label, para.issues
                ),
                other => format!("{name} {other:?}"),
            });
        }
    }
    out
}

/// What a page's header and footer are laid out from, besides the document and the walk's end
/// state: which ones, the page's section, number and body, and the page totals.
#[derive(Clone, PartialEq)]
pub(crate) struct HfKey {
    stories: (Option<u32>, Option<u32>),
    section: usize,
    number: u32,
    slot: super::HfSlot,
    body: wordcraft_geom::Rect,
    pages: u32,
    section_pages: u32,
}

impl HfKey {
    pub(crate) fn new(stories: (Option<u32>, Option<u32>), page: &Page, pages: u32, section_pages: u32) -> HfKey {
        HfKey { stories, section: page.section, number: page.number, slot: page.hf_slot, body: page.body, pages, section_pages }
    }
}

/// A page's header and footer as laid out (before mirrored margins move them), and whether laying
/// them out changed nothing else (list numbers, equation numbers, text boxes counted): only
/// those are handed back.
pub(crate) struct HfPage {
    key: HfKey,
    header: Vec<Placed>,
    footer: Vec<Placed>,
    stories: (Option<u32>, Option<u32>),
    pure: bool,
}

/// The last layout's headers and footers by page, and this one's.
#[derive(Default)]
pub(crate) struct HfMemo {
    old: Vec<HfPage>,
    pub(crate) new: Vec<HfPage>,
    /// Off when headers show page references (their bookmarks' pages are the body's).
    pub(crate) usable: bool,
}

/// What laying out a header can change besides its page: see [`HfPage::pure`].
pub(crate) struct Watch {
    counters: Counters,
    eq_count: u32,
    boxes: usize,
    header_repeats: usize,
}

impl HfMemo {
    /// Sets page `i`'s header and footer to the last layout's if it had the same `key` (and
    /// laying them out changed nothing else); true if it did.
    pub(crate) fn reuse(&mut self, i: usize, key: &HfKey, page: &mut Page) -> bool {
        let Some(old) = self.old.get(i).filter(|o| self.usable && o.pure && o.key == *key) else { return false };
        page.header = old.header.clone();
        page.footer = old.footer.clone();
        (page.header_story, page.footer_story) = old.stories;
        self.new.push(HfPage { key: key.clone(), header: old.header.clone(), footer: old.footer.clone(), stories: old.stories, pure: true });
        true
    }

    pub(crate) fn watch(&self, ctx: &Ctx) -> Watch {
        Watch { counters: ctx.counters.clone(), eq_count: ctx.eq_count, boxes: ctx.boxes.total(), header_repeats: ctx.header_repeats }
    }

    pub(crate) fn unchanged(&self, ctx: &Ctx, w: Watch) -> bool {
        ctx.counters == w.counters && ctx.eq_count == w.eq_count && ctx.boxes.total() == w.boxes && ctx.header_repeats == w.header_repeats
    }

    pub(crate) fn keep(&mut self, key: HfKey, page: &Page, pure: bool) {
        self.new.push(HfPage {
            key,
            header: page.header.clone(),
            footer: page.footer.clone(),
            stories: (page.header_story, page.footer_story),
            pure,
        });
    }
}
