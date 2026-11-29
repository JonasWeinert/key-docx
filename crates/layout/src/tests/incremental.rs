//! Key: incremental pagination ([`crate::incr`]) lays a document out after an edit exactly as a
//! full layout does. Each test lays a long document out, edits it a little at a time with the
//! same cache, and checks every incremental layout against a full one ([`verify_in_tests`]).

use super::*;
use crate::incr::verify_in_tests;
use wordcraft_doc::para::{Anchor, Float, Wrap};
use wordcraft_doc::props::NumRef;
use wordcraft_doc::section::{Columns, SectionStart};
use wordcraft_doc::{Paragraph, PartKind, para_block};

const WORDS: &[&str] = &[
    "layout",
    "pagination",
    "the",
    "of",
    "incremental",
    "document",
    "and",
    "a",
    "paragraph",
    "keeps",
    "footnote",
    "column",
    "with",
    "table",
    "section",
    "is",
    "page",
    "breaks",
    "converge",
    "again",
    "quickly",
];

/// Some text of `n` words, from `seed`.
fn words(seed: usize, n: usize) -> String {
    (0..n).map(|i| WORDS[(seed * 7 + i * 13 + i * i) % WORDS.len()]).collect::<Vec<_>>().join(" ")
}

fn page_field(instr: &str) -> InlineObject {
    InlineObject::Field { instr: instr.into(), result: "1".into(), locked: false, dirty: false, code: false, form: String::new() }
}

/// A table of `rows` rows of two cells, its first row repeated on each page.
fn table(seed: usize, rows: usize) -> Block {
    let mut t = Table::new(rows, 2, 468.0);
    for (r, row) in t.rows.iter_mut().enumerate() {
        row.props.header = r == 0;
        for (c, cell) in row.cells.iter_mut().enumerate() {
            cell.blocks = vec![para_block(Paragraph::with_text(&words(seed + r * 3 + c, 4 + (r + c) % 9), Default::default()))];
        }
    }
    Block::Table(t)
}

/// A long document with most of what pagination deals with: headings kept with the next
/// paragraph, widow control, footnotes, lists, tables split across pages with header rows,
/// floats beside text, page breaks, page fields in the body, headers and footers with page
/// numbers, and sections (one in two columns, one continuous).
fn rich_doc(blocks: usize) -> Document {
    let mut d = Document::new();
    let list = Arc::make_mut(&mut d.numbering).add_list(wordcraft_doc::ListKind::Numbered);
    let mut body = Vec::new();
    for i in 0..blocks {
        if i % 37 == 20 {
            body.push(Arc::new(table(i, 3 + i % 23)));
            continue;
        }
        let mut p = Paragraph::with_text(&words(i, if i % 11 == 0 { 6 } else { 15 + (i * 17) % 90 }), Default::default());
        if i % 11 == 0 {
            p.props.keep_next = Some(true);
            p.props.keep_lines = Some(true);
            p.props.space_before = Some(18.0);
        }
        if i % 5 == 1 {
            p.props.widow_control = Some(true);
        }
        if i % 13 == 4 {
            p.props.numbering = Some(NumRef { num: list, level: 0 });
        }
        if i % 53 == 30 {
            p.props.page_break_before = Some(true);
        }
        if i == blocks / 3 {
            p.section = Some(Box::new(SectionProps { start: SectionStart::NextPage, ..Default::default() }));
        }
        if i == blocks / 2 {
            let columns = Columns { count: 2, space: 36.0, separator: true, widths: Vec::new() };
            p.section = Some(Box::new(SectionProps { columns, ..Default::default() }));
        }
        if i == 2 * blocks / 3 {
            p.section = Some(Box::new(SectionProps { start: SectionStart::Continuous, ..Default::default() }));
        }
        body.push(para_block(p));
    }
    d.body = body;
    // Footnotes, floats and page fields in the body.
    for i in (3..blocks).step_by(7) {
        if d.body[i].as_para().is_some() {
            let n = d.body[i].as_para().map_or(0, |p| p.len());
            footnote(&mut d, &Pos::body(i, n / 2), &words(i, 5 + i % 40));
        }
    }
    for i in (9..blocks).step_by(29) {
        if d.body[i].as_para().is_some() {
            let f = Float { wrap: Wrap::Square, h_rel: Anchor::Column, v_rel: Anchor::Paragraph, dist: 9.0, ..Default::default() };
            d.insert_object(&Pos::body(i, 0), rect_shape(120.0, 60.0 + (i % 5) as f32 * 20.0, f), &Default::default()).unwrap();
        }
    }
    for i in (15..blocks).step_by(61) {
        if d.body[i].as_para().is_some() {
            d.insert_object(&Pos::body(i, 0), page_field("PAGE"), &Default::default()).unwrap();
        }
    }
    let mut header = Paragraph::with_text("Page ", Default::default());
    header.insert_object(5, page_field("PAGE"), &Default::default()).unwrap();
    let hid = d.add_part(PartKind::Header, vec![para_block(header)]);
    let fid = d.add_part(PartKind::Footer, vec![para_block(Paragraph::with_text("Footer text", Default::default()))]);
    d.last_section.headers.default = Some(hid);
    d.last_section.footers.default = Some(fid);
    d
}

/// The body paragraphs of `d` (not in tables).
fn paras(d: &Document) -> Vec<usize> {
    (0..d.body.len()).filter(|&i| d.body[i].as_para().is_some()).collect()
}

/// Applies each edit to `d` and lays it out with one cache, checking each layout against a full
/// one. Returns how many of them were incremental.
fn edit_and_check(d: &mut Document, opts: &LayoutOptions, edits: &[&dyn Fn(&mut Document)]) -> usize {
    let mut cache = LayoutCache::new();
    layout(d, &mut cache, opts);
    let mut incremental = 0;
    for e in edits {
        e(d);
        verify_in_tests(|| layout(d, &mut cache, opts));
        incremental += usize::from(cache.last_was_incremental());
    }
    incremental
}

/// A character boundary about `k`/`of` of the way into paragraph `block`'s text.
fn at(d: &Document, block: usize, k: usize, of: usize) -> usize {
    let t = d.body[block].as_para().map_or("", |p| p.text.as_str());
    (t.len() * k / of..=t.len()).find(|&i| t.is_char_boundary(i)).unwrap_or(t.len())
}

fn insert(block: usize, text: &'static str) -> impl Fn(&mut Document) {
    move |d: &mut Document| {
        let o = at(d, block, 1, 2);
        d.insert_text(&Pos::body(block, o), text, &Default::default()).unwrap();
    }
}

fn delete(block: usize, len: usize) -> impl Fn(&mut Document) {
    move |d: &mut Document| {
        let t = d.body[block].as_para().map_or("", |p| p.text.as_str());
        let a = at(d, block, 1, 3);
        let b = (a + len..=t.len()).find(|&i| t.is_char_boundary(i)).unwrap_or(t.len());
        if b > a {
            d.delete_range(&Pos::body(block, a), &Pos::body(block, b)).unwrap();
        }
    }
}

#[test]
fn typing_through_a_long_document_lays_it_out_as_a_full_layout_does() {
    crate::test_fonts();
    let mut d = rich_doc(400);
    let ps = paras(&d);
    let pick: Vec<usize> = (0..24).map(|k| ps[(k * 37 + 5) % ps.len()]).collect();
    let mut edits: Vec<Box<dyn Fn(&mut Document)>> = Vec::new();
    for &b in &pick {
        // A letter, a few words (a line more, sometimes), and taking them out again.
        edits.push(Box::new(insert(b, "x")));
        edits.push(Box::new(insert(b, " more words that make the paragraph longer by a line or so, ")));
        edits.push(Box::new(delete(b, 40)));
    }
    let refs: Vec<&dyn Fn(&mut Document)> = edits.iter().map(|e| &**e as &dyn Fn(&mut Document)).collect();
    let n = edit_and_check(&mut d, &LayoutOptions::default(), &refs);
    assert!(n * 2 > refs.len(), "most edits are laid out incrementally: {n} of {}", refs.len());
}

#[test]
fn growing_a_paragraph_by_pages_lays_it_out_as_a_full_layout_does() {
    crate::test_fonts();
    let mut d = rich_doc(160);
    let b = paras(&d)[40];
    let long: &'static str = Box::leak(format!(" {} ", words(3, 400)).into_boxed_str());
    let refs: [&dyn Fn(&mut Document); 4] = [&insert(b, long), &insert(b, long), &delete(b, 3000), &delete(b, 3000)];
    edit_and_check(&mut d, &LayoutOptions::default(), &refs);
}

#[test]
fn edits_in_tables_footnoted_and_kept_paragraphs_lay_out_as_a_full_layout_does() {
    crate::test_fonts();
    let mut d = rich_doc(240);
    let tables: Vec<usize> = (0..d.body.len()).filter(|&i| matches!(*d.body[i], Block::Table(_))).collect();
    let mut edits: Vec<Box<dyn Fn(&mut Document)>> = Vec::new();
    for &t in tables.iter().take(5) {
        edits.push(Box::new(move |d: &mut Document| {
            let at = Pos { story: StoryRef::Body, path: Path(vec![t as u32, 1, 0, 0]), off: 0 };
            d.insert_text(&at, "cell text growing the row onto more lines than it had before ", &Default::default()).unwrap();
        }));
    }
    // A heading kept with the next paragraph, and the paragraph after it.
    for h in (11..d.body.len()).step_by(11).take(6) {
        if d.body[h].as_para().is_some() {
            edits.push(Box::new(insert(h, " and a longer heading")));
        }
        if d.body.get(h + 1).is_some_and(|b| b.as_para().is_some()) {
            edits.push(Box::new(delete(h + 1, 200)));
        }
    }
    // Paragraphs with footnotes.
    for f in (3..d.body.len()).step_by(7).take(6) {
        if d.body[f].as_para().is_some() {
            edits.push(Box::new(insert(f, " text before the note reference moves it on ")));
        }
    }
    let refs: Vec<&dyn Fn(&mut Document)> = edits.iter().map(|e| &**e as &dyn Fn(&mut Document)).collect();
    let n = edit_and_check(&mut d, &LayoutOptions::default(), &refs);
    assert!(n * 2 > refs.len(), "most edits are laid out incrementally: {n} of {}", refs.len());
}

#[test]
fn edits_with_markup_options_lay_out_as_a_full_layout_does() {
    crate::test_fonts();
    let mut d = rich_doc(200);
    let ps = paras(&d);
    let opts = LayoutOptions { proofing: true, show_hidden: true, ..Default::default() };
    let refs: [&dyn Fn(&mut Document); 4] = [&insert(ps[10], "Teh "), &insert(ps[60], "wrold "), &delete(ps[60], 3), &insert(ps[100], "x")];
    edit_and_check(&mut d, &opts, &refs);
}

#[test]
fn the_word_being_typed_moves_its_squiggle_as_a_full_layout_does() {
    crate::test_fonts();
    let mut d = rich_doc(120);
    let ps = paras(&d);
    let mut cache = LayoutCache::new();
    let mut opts = LayoutOptions { proofing: true, ..Default::default() };
    layout(&d, &mut cache, &opts);
    for (k, &b) in ps.iter().skip(20).step_by(9).take(5).enumerate() {
        let n = d.body[b].as_para().map_or(0, |p| p.len());
        d.insert_text(&Pos::body(b, n), " wrold", &Default::default()).unwrap();
        let p = d.body[b].as_para().unwrap();
        opts.typing_word = Some(TypingWord { rev: p.rev, start: p.len() - 5, end: p.len() });
        verify_in_tests(|| layout(&d, &mut cache, &opts));
        assert!(cache.last_was_incremental() || k == 0, "edit {k} is laid out incrementally");
    }
}

fn split(block: usize) -> impl Fn(&mut Document) {
    move |d: &mut Document| {
        let o = at(d, block, 2, 3);
        d.split_paragraph(&Pos::body(block, o)).unwrap();
    }
}

/// Joins paragraph `block` with the next one (Delete at its end), when both are paragraphs.
fn join(block: usize) -> impl Fn(&mut Document) {
    move |d: &mut Document| {
        if d.body.get(block + 1).is_some_and(|b| b.as_para().is_some()) {
            let n = d.body[block].as_para().map_or(0, |p| p.len());
            d.delete_range(&Pos::body(block, n), &Pos::body(block + 1, 0)).unwrap();
        }
    }
}

#[test]
fn splitting_and_joining_paragraphs_lays_them_out_as_a_full_layout_does() {
    crate::test_fonts();
    let mut d = rich_doc(400);
    let ps = paras(&d);
    let mut edits: Vec<Box<dyn Fn(&mut Document)>> = Vec::new();
    for k in 0..12 {
        let b = ps[(k * 53 + 17) % (ps.len() - 40)];
        // Enter in the middle, Enter again, then Delete at the end of the first part twice.
        edits.push(Box::new(split(b)));
        edits.push(Box::new(split(b + 1)));
        edits.push(Box::new(insert(b + 1, "typed into the new paragraph ")));
        edits.push(Box::new(join(b)));
        edits.push(Box::new(join(b)));
    }
    // Blocks put in and taken out: an empty paragraph, a table, and a run of blocks deleted.
    let at_b = ps[ps.len() / 2];
    edits.push(Box::new(move |d: &mut Document| {
        d.insert_block(StoryRef::Body, &Path::top(at_b), Block::Para(Paragraph::new())).unwrap();
    }));
    edits.push(Box::new(move |d: &mut Document| {
        d.insert_block(StoryRef::Body, &Path::top(at_b), table(5, 12)).unwrap();
    }));
    edits.push(Box::new(move |d: &mut Document| {
        d.delete_range(&Pos::body(at_b - 6, 0), &Pos::body(at_b + 3, 0)).unwrap();
    }));
    let refs: Vec<&dyn Fn(&mut Document)> = edits.iter().map(|e| &**e as &dyn Fn(&mut Document)).collect();
    let n = edit_and_check(&mut d, &LayoutOptions::default(), &refs);
    assert!(n * 2 > refs.len(), "most edits are laid out incrementally: {n} of {}", refs.len());
}

/// [`rich_doc`] with the page setups that change pagination from page to page: footnotes numbered
/// again on each page, page totals in the body, endnotes, line numbers, page borders, mirrored
/// margins with even and odd headers, a first-page header, centred and justified pages, and
/// balanced columns before a continuous section break.
fn page_setup_doc(blocks: usize) -> Document {
    use wordcraft_doc::section::{LineNumbering, NoteProps, NoteRestart, PageVAlign};
    let mut d = rich_doc(blocks);
    d.settings.footnote_pr = NoteProps { num_restart: Some(NoteRestart::EachPage), ..Default::default() };
    d.settings.even_odd_headers = true;
    d.settings.mirror_margins = true;
    let even = d.add_part(PartKind::Header, vec![para_block(Paragraph::with_text("Even page header", Default::default()))]);
    let first = d.add_part(PartKind::Header, vec![para_block(Paragraph::with_text("First page header", Default::default()))]);
    d.last_section.headers.even = Some(even);
    d.last_section.headers.first = Some(first);
    d.last_section.title_page = true;
    d.last_section.line_numbers = Some(LineNumbering { count_by: 5, ..Default::default() });
    d.last_section.page_borders = Some(Borders { top: Some(Border::single(1.0)), bottom: Some(Border::single(1.0)), ..Default::default() });
    for (i, valign) in [(blocks / 3, PageVAlign::Center), (blocks / 2, PageVAlign::Justify)] {
        if let Some(Block::Para(p)) = d.body.get_mut(i).map(Arc::make_mut)
            && let Some(s) = p.section.as_mut()
        {
            s.valign = valign;
        }
    }
    for i in (25..blocks).step_by(71) {
        if d.body[i].as_para().is_some() {
            d.insert_object(&Pos::body(i, 0), page_field("NUMPAGES"), &Default::default()).unwrap();
        }
    }
    for i in (8..blocks).step_by(43) {
        if d.body[i].as_para().is_some() {
            let id = d.add_part(PartKind::Endnote, vec![para_block(Paragraph::with_text(&words(i, 30), Default::default()))]);
            d.insert_object(
                &Pos::body(i, 0),
                InlineObject::NoteRef { kind: wordcraft_doc::para::NoteKind::Endnote, id, custom: String::new() },
                &Default::default(),
            )
            .unwrap();
        }
    }
    d
}

#[test]
fn edits_under_unusual_page_setups_lay_out_as_a_full_layout_does() {
    crate::test_fonts();
    let mut d = page_setup_doc(360);
    let ps = paras(&d);
    let mut edits: Vec<Box<dyn Fn(&mut Document)>> = Vec::new();
    for k in 0..16 {
        let b = ps[(k * 41 + 7) % (ps.len() - 5)];
        edits.push(Box::new(insert(b, "x")));
        edits.push(Box::new(insert(b, " a few more words to wrap onto a new line of the paragraph ")));
        edits.push(Box::new(split(b)));
        edits.push(Box::new(join(b)));
    }
    let refs: Vec<&dyn Fn(&mut Document)> = edits.iter().map(|e| &**e as &dyn Fn(&mut Document)).collect();
    let n = edit_and_check(&mut d, &LayoutOptions::default(), &refs);
    assert!(n * 2 > refs.len(), "most edits are laid out incrementally: {n} of {}", refs.len());
}
