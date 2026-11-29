use super::ctx::Outlines;
use super::placed::Placed;
use super::{
    Arc, Blocks, Document, Hash, HashMap, HashSet, Hasher, HideDeleted, InlineObject, LayoutOptions, Page, ParaLayout, Paragraph, SectionProps,
    StoryRef, ViewMode, fields, styleref,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    pub(crate) rev: u64,
    pub(crate) width: u32,
    pub(crate) label: Option<String>,
    pub(crate) page: Option<(u32, u32, u32, u32, u64, wordcraft_doc::section::NumFormat)>,
    /// The pages a split paragraph's fields are on after its first (`FieldCtx::page_from`).
    pub(crate) page_from: u64,
    pub(crate) table: u64,
    pub(crate) notes: u64,
    pub(crate) excl: u64,
    pub(crate) eq: u32,
    pub(crate) read_spacing: Option<u32>,
    pub(crate) grid: (u32, u32, u32, bool),
    pub(crate) fit: bool,
    /// Heights of the paragraph's inline boxes that resize to fit their text.
    pub(crate) fitted: u64,
    pub(crate) hide_deleted: HideDeleted,
    /// STYLEREF results in headers and footers ([`FieldCtx::styleref_key`]).
    pub(crate) sref: u64,
    /// The word being typed in this paragraph, left without a spelling squiggle.
    pub(crate) typing: Option<(usize, usize)>,
    /// A copy of the paragraph going on from the line of the one before (`ctx::Joining`): its
    /// space before and whether it shares that line ([`ParaEnv::joined`](crate::para::ParaEnv)).
    pub(crate) joined: Option<(u32, bool)>,
}

/// The styles and numbering last hashed for [`env_hash_with`], and their hash.
pub(crate) type StylesMemo = (Arc<wordcraft_doc::StyleSheet>, Arc<wordcraft_doc::numbering::Numbering>, u64);

/// Memoised paragraph layouts.
#[derive(Default)]
pub struct LayoutCache {
    pub(crate) paras: HashMap<Key, Arc<ParaLayout>>,
    /// Narrowest and widest content of paragraphs measured for table autofit ([`Ctx::para_measured`]).
    pub(crate) measures: HashMap<Key, (f32, f32)>,
    /// Outlines of pictures' opaque pixels (Tight and Through wrapping), by media key, the
    /// media's bytes (address and length) and crop. Kept from one layout to the next, so each
    /// entry holds a weak reference to its bytes: their allocation isn't freed while the entry is
    /// kept, so no other picture's bytes can come to have its address ([`Outlines`]).
    pub(crate) outlines: Outlines,
    pub(crate) env: u64,
    pub(crate) used: HashSet<Key>,
    /// The STYLEREF style index of the last pass and what it was built from: the body blocks
    /// (shared, so an edited block is a different pointer) and `env` (styles and numbering). Kept
    /// while both are unchanged, so headers using STYLEREF don't rebuild it on every pass.
    pub(crate) styleref: Option<(Blocks, u64, Arc<styleref::StyleIndex>)>,
    pub hits: u64,
    pub misses: u64,
    /// Key: the last pass, for laying the next version of its document out from it
    /// ([`crate::incr`]).
    pub(crate) walk: Option<Box<crate::incr::Walk>>,
    /// Whether the last layout's final pass went on from the one before ([`crate::incr`]), and
    /// how many paragraph layouts were kept after the last full pass's eviction.
    pub(crate) resumed: bool,
    pub(crate) kept_after_full: usize,
    /// Key: the styles' hash for the environment, while they are shared ([`env_hash_with`]).
    pub(crate) styles_memo: Option<StylesMemo>,
}

impl LayoutCache {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn len(&self) -> usize {
        self.paras.len()
    }
    pub fn is_empty(&self) -> bool {
        self.paras.is_empty()
    }
    /// Whether the last layout laid out only what changed since the one before (Key).
    pub fn last_was_incremental(&self) -> bool {
        self.resumed
    }
    /// Key: gives the paragraph layouts whose words waited for the spelling provider
    /// ([`crate::spelling`]), and are all answered now, their marks: the layout is kept (marks
    /// move no line) with its proofing done again, and the next incremental layout places just
    /// those paragraphs again. Layouts of paragraphs `doc` no longer has are dropped. How many
    /// paragraphs there were.
    pub fn reproof_answered(&mut self, doc: &Document) -> usize {
        let ready: Vec<Key> = self
            .paras
            .iter()
            .filter(|(_, p)| p.proof_waiting.as_ref().is_some_and(|w| crate::spelling::answered(&w.words)))
            .map(|(k, _)| k.clone())
            .collect();
        if ready.is_empty() {
            return 0;
        }
        let paras = paragraphs_by_rev(doc);
        let mut revs: Vec<u64> = Vec::new();
        for k in ready {
            let (Some(p), Some(pl)) = (paras.get(&k.rev), self.paras.get_mut(&k)) else { continue };
            let Some(w) = pl.proof_waiting.as_deref() else { continue };
            let (issues, words) = crate::para::proof_issues(p, &w.runs, &w.opts, w.typing, w.list_item);
            let waiting = crate::spelling::Waiting::of(words, &w.runs, w.opts, w.typing, w.list_item);
            let mut again = (**pl).clone();
            again.issues = issues;
            again.proof_waiting = waiting;
            *pl = Arc::new(again);
            revs.push(k.rev);
        }
        self.paras.retain(|k, p| p.proof_waiting.is_none() || paras.contains_key(&k.rev));
        revs.sort_unstable();
        revs.dedup();
        if let Some(w) = &mut self.walk {
            w.reproof.extend(revs.iter().copied());
        }
        revs.len()
    }
    pub fn clear(&mut self) {
        self.paras.clear();
        self.measures.clear();
        self.outlines.clear();
        self.styleref = None;
        self.walk = None;
    }

    /// The STYLEREF style index for `doc`, rebuilt only when the body or the styles changed.
    pub(crate) fn style_index(&mut self, doc: &Document) -> Arc<styleref::StyleIndex> {
        if let Some((body, env, ix)) = &self.styleref
            && *env == self.env
            && body.len() == doc.body.len()
            && body.iter().zip(doc.body.iter()).all(|(a, b)| Arc::ptr_eq(a, b))
        {
            return ix.clone();
        }
        let ix = Arc::new(styleref::StyleIndex::build(doc));
        self.styleref = Some((doc.body.to_vec(), self.env, ix.clone()));
        ix
    }
}

/// Every paragraph of `doc` (body, tables, headers, notes, text boxes), by revision.
fn paragraphs_by_rev(doc: &Document) -> HashMap<u64, &Paragraph> {
    fn walk<'a>(blocks: &'a [Arc<wordcraft_doc::Block>], out: &mut HashMap<u64, &'a Paragraph>) {
        for b in blocks {
            match &**b {
                wordcraft_doc::Block::Para(p) => {
                    out.insert(p.rev, p);
                }
                wordcraft_doc::Block::Table(t) => {
                    for r in &t.rows {
                        for c in &r.cells {
                            walk(&c.blocks, out);
                        }
                    }
                }
            }
        }
    }
    let mut out = HashMap::new();
    walk(&doc.body, &mut out);
    for p in doc.parts.values() {
        walk(&p.blocks, &mut out);
    }
    out
}

pub(crate) fn hash_of<T: Hash>(t: &T) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.hash(&mut h);
    h.finish()
}

/// What cached paragraph layouts were made for: the styles, numbering and options that change
/// them. The styles and numbering are hashed once while they stay the same (shared:
/// `memo` holds the ones last hashed).
pub(crate) fn env_hash_with(doc: &Document, opts: &LayoutOptions, memo: &mut Option<StylesMemo>) -> u64 {
    let styles = match memo {
        Some((s, n, h)) if Arc::ptr_eq(s, &doc.styles) && Arc::ptr_eq(n, &doc.numbering) => *h,
        _ => {
            let h = hash_of(&serde_json::to_string(&(&doc.styles, &doc.numbering)).unwrap_or_default());
            *memo = Some((doc.styles.clone(), doc.numbering.clone(), h));
            h
        }
    };
    let s = serde_json::to_string(&(styles, doc.settings.default_tab, &doc.settings.footnote_format)).unwrap_or_default();
    // Outline view lays paragraphs out changed (no indents; plain without text formatting).
    let outline = (opts.view == ViewMode::Outline).then(|| opts.outline.as_ref().is_some_and(|o| o.plain));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    opts.show_hidden.hash(&mut h);
    opts.hide_deleted.hash(&mut h);
    opts.hide_marked.hash(&mut h);
    opts.deletions_in_balloons.hash(&mut h);
    opts.proofing.hash(&mut h);
    opts.numeral.hash(&mut h);
    opts.field_codes.hash(&mut h);
    opts.proof.hash(&mut h);
    wordcraft_proof::dictionary_generation().hash(&mut h);
    hyphenation_key(doc).hash(&mut h);
    outline.hash(&mut h);
    opts.filename.hash(&mut h);
    opts.filepath.hash(&mut h);
    // Output shows page references the editor leaves stored (a missing bookmark's error too).
    opts.output_page_refs.hash(&mut h);
    opts.bookmark_error.hash(&mut h);
    h.finish()
}

/// The hyphenation settings, hashable (the zone as its bits).
fn hyphenation_key(doc: &Document) -> (bool, u32, bool, u32) {
    let s = &doc.settings;
    (s.auto_hyphenation, s.hyphenation_zone.to_bits(), s.hyphenate_caps, s.consecutive_hyphen_limit)
}

pub(crate) fn has_page_fields(p: &Paragraph) -> bool {
    p.objects.iter().any(|o| match o {
        InlineObject::Field { instr, .. } => {
            matches!(fields::field_name(instr).as_str(), "PAGE" | "NUMPAGES" | "SECTIONPAGES" | "SECTION" | "PAGEREF")
        }
        _ => false,
    })
}

/// Does `p` show a PAGE field, whose result is the number of the page it lands on?
pub(crate) fn has_page_number_fields(p: &Paragraph) -> bool {
    p.objects.iter().any(|o| matches!(o, InlineObject::Field { instr, .. } if fields::field_name(instr) == "PAGE"))
}

/// Does `p` show a page total, which depends on how many pages the document has?
pub(crate) fn has_total_fields(p: &Paragraph) -> bool {
    p.objects.iter().any(|o| match o {
        InlineObject::Field { instr, .. } => matches!(fields::field_name(instr).as_str(), "NUMPAGES" | "SECTIONPAGES"),
        _ => false,
    })
}

/// Page totals: of the document, and of each section (by index).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Totals {
    pub(crate) pages: u32,
    sections: Vec<u32>,
}

impl Totals {
    /// What a first pass assumes: one page.
    pub(crate) fn first_guess(sections: usize) -> Totals {
        Totals { pages: 1, sections: vec![1; sections] }
    }
    /// Count each section on every page containing its body, including a shared continuous
    /// start page. The page owner still selects headers and footers; empty sections count one.
    pub(crate) fn of(pages: &[Page], sections: &[(usize, &SectionProps)]) -> Totals {
        let mut per = vec![0u32; sections.len()];
        for page in pages {
            let mut present = HashSet::from([page.section]);
            for item in &page.items {
                let path = match item {
                    Placed::Lines { story: StoryRef::Body, path, .. }
                    | Placed::Image { story: StoryRef::Body, path, .. }
                    | Placed::Graphic { story: StoryRef::Body, path, .. }
                    | Placed::Object { story: StoryRef::Body, path, .. }
                    | Placed::Cell { story: StoryRef::Body, table: path, .. } => path,
                    _ => continue,
                };
                let Some(&block) = path.0.first() else { continue };
                present.insert(sections.partition_point(|(end, _)| *end < block as usize));
            }
            for section in present {
                if let Some(n) = per.get_mut(section) {
                    *n = n.saturating_add(1);
                }
            }
        }
        for n in &mut per {
            *n = (*n).max(1);
        }
        Totals { pages: u32::try_from(pages.len()).unwrap_or(u32::MAX).max(1), sections: per }
    }
    pub(crate) fn section(&self, si: usize) -> u32 {
        self.sections.get(si).copied().unwrap_or(1)
    }
}

/// The most extra layout passes for page totals in the body: a total that changes the page
/// count (its digits pushing text to another page) is tried again, this many times at most.
pub(crate) const MAX_TOTAL_PASSES: usize = 3;

/// The most extra layout passes for output's body `PAGEREF`s: a page number whose digits move a
/// bookmark to another page is tried again, this many times at most.
pub(crate) const MAX_PAGE_REF_PASSES: usize = 3;
