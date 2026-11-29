//! Key: a spell checker beside craft-proof's dictionaries, for the languages craft-proof has no
//! dictionary for (Key's host gives it macOS's own). Without one installed ([`set_provider`])
//! nothing here runs and proofing is craft-proof's alone.
//!
//! A provider is asked about words only: craft-proof still decides what a word is
//! ([`wordcraft_proof::words`]), what the File › Options › Proofing choices skip, and grammar.
//! Words in Key's user dictionary and its Ignore All list are right in every language, as they
//! are in craft-proof's. Layout never waits for it: a word it hasn't answered yet is unmarked
//! and its paragraph's layout keeps it ([`crate::ParaLayout::proof_waiting`]), so
//! [`crate::LayoutCache::reproof_answered`] can give just those paragraphs their marks once the
//! answers are in, without laying them out again (marks move no line), and the next incremental
//! layout places them. Commands (F7, the issues list, suggestions) wait for the answers.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use wordcraft_proof::{Issue, IssueKind, Options, ProofLang};

/// A spell checker for languages craft-proof doesn't spell.
pub trait SpellingProvider: Send + Sync {
    /// Whether it spells `lang` (asked only for languages craft-proof has no dictionary for).
    fn spells(&self, lang: ProofLang) -> bool;
    /// For each of `words` (in `lang`): `Some(true)` misspelled, `Some(false)` right, `None` not
    /// known yet. Without `wait` it must not block: it answers what it knows and checks the rest
    /// in the background. With `wait` every word is answered.
    fn check(&self, lang: ProofLang, words: &[&str], wait: bool) -> Vec<Option<bool>>;
    /// Suggestions for a misspelled word, best first, at most `max` (may block).
    fn suggest(&self, lang: ProofLang, word: &str, max: usize) -> Vec<String>;
    /// Whether it spells `lang` instead of craft-proof even where craft-proof has a dictionary
    /// (English, the Language packs' languages): craft-proof's spelling issues in `lang` are
    /// dropped and the provider's taken. Grammar stays craft-proof's. Default: never.
    fn replaces(&self, _lang: ProofLang) -> bool {
        false
    }
}

static PROVIDER: RwLock<Option<Arc<dyn SpellingProvider>>> = RwLock::new(None);
/// Whether a provider is installed: the check every paragraph makes first.
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Installs (or with `None` removes) the spell checker for languages craft-proof doesn't spell.
pub fn set_provider(p: Option<Arc<dyn SpellingProvider>>) {
    INSTALLED.store(p.is_some(), Ordering::Release);
    *PROVIDER.write().unwrap_or_else(PoisonError::into_inner) = p;
    words().lock().unwrap_or_else(PoisonError::into_inner).covered.clear();
}

fn provider() -> Option<Arc<dyn SpellingProvider>> {
    if !INSTALLED.load(Ordering::Acquire) {
        return None;
    }
    PROVIDER.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Key's user dictionary as of `generation`, the words ignored, and which languages the
/// provider spells (both kept until the dictionaries change).
#[derive(Default)]
struct Words {
    generation: Option<u64>,
    user: HashSet<String>,
    ignored: HashSet<String>,
    covered: HashMap<ProofLang, bool>,
}

fn words() -> &'static Mutex<Words> {
    static W: std::sync::OnceLock<Mutex<Words>> = std::sync::OnceLock::new();
    W.get_or_init(Mutex::default)
}

impl Words {
    /// Brought up to date with craft-proof's user dictionary and dictionaries.
    fn current(&mut self) {
        let g = wordcraft_proof::dictionary_generation();
        if self.generation != Some(g) {
            self.generation = Some(g);
            self.user = wordcraft_proof::user_dictionary().into_iter().collect();
            self.covered.clear();
        }
    }

    /// Whether the provider spells `lang`: a language craft-proof has no dictionary for now.
    fn covers(&mut self, p: &dyn SpellingProvider, lang: ProofLang) -> bool {
        *self.covered.entry(lang).or_insert_with(|| {
            lang != ProofLang::Other
                && (p.replaces(lang)
                    || (!lang.is_english()
                        && (!lang.is_proofed() || wordcraft_proof::missing_dictionary(Some(&lang.tag())).is_some())
                        && p.spells(lang)))
        })
    }

    fn known(&self, word: &str) -> bool {
        wordcraft_proof::custom_word(word).is_some_and(|k| self.user.contains(&k) || self.ignored.contains(&k))
    }
}

/// "Ignore All" in every language: craft-proof's list, and the provider's words.
pub fn ignore_word(w: &str) {
    wordcraft_proof::ignore_word(w);
    if let Some(k) = wordcraft_proof::custom_word(w) {
        words().lock().unwrap_or_else(PoisonError::into_inner).ignored.insert(k);
    }
}

/// Suggestions for a word misspelled in `lang`: the provider's when it spells `lang`, else
/// craft-proof's ([`wordcraft_proof::suggest_in`]).
pub fn suggest_in(word: &str, max: usize, lang: ProofLang) -> Vec<String> {
    if let Some(p) = provider() {
        let covered = {
            let mut w = words().lock().unwrap_or_else(PoisonError::into_inner);
            w.current();
            w.covers(p.as_ref(), lang)
        };
        if covered {
            return p.suggest(lang, word, max);
        }
    }
    wordcraft_proof::suggest_in(word, max, lang)
}

/// Takes out of `issues` craft-proof's spelling issues in the languages the provider spells
/// instead of it ([`SpellingProvider::replaces`]).
pub(crate) fn drop_replaced(issues: &mut Vec<Issue>) {
    if let Some(p) = provider() {
        drop_replaced_by(p.as_ref(), issues);
    }
}

fn drop_replaced_by(p: &dyn SpellingProvider, issues: &mut Vec<Issue>) {
    let mut replaced: HashMap<ProofLang, bool> = HashMap::new();
    issues.retain(|i| i.kind != IssueKind::Spelling || !*replaced.entry(i.lang).or_insert_with(|| p.replaces(i.lang)));
}

/// Words a paragraph's proofing waits for the provider's answer about, with their languages.
pub type WaitingWords = Vec<(ProofLang, Box<str>)>;

/// What a paragraph's proofing waits for, and what it was proofed with, so it can be proofed
/// again by itself ([`crate::LayoutCache::reproof_answered`]).
#[derive(Clone, Debug)]
pub struct Waiting {
    pub(crate) words: WaitingWords,
    pub(crate) runs: Vec<crate::para::ProofRun>,
    pub(crate) opts: crate::ProofOptions,
    pub(crate) typing: Option<(usize, usize)>,
    pub(crate) list_item: bool,
}

impl Waiting {
    /// What waits, if any word does.
    pub(crate) fn of(
        words: WaitingWords,
        runs: &[crate::para::ProofRun],
        opts: crate::ProofOptions,
        typing: Option<(usize, usize)>,
        list_item: bool,
    ) -> Option<Box<Waiting>> {
        (!words.is_empty()).then(|| Box::new(Waiting { words, runs: runs.to_vec(), opts, typing, list_item }))
    }
}

/// The spelling issues the provider finds in `text` (each word in `lang_at(its start)`), leaving
/// out words overlapping `skipped` (sorted byte ranges), and the words still unanswered.
pub(crate) fn issues(
    text: &str,
    lang_at: impl Fn(usize) -> ProofLang,
    opts: &Options,
    skipped: &[(usize, usize)],
    wait: bool,
) -> (Vec<Issue>, WaitingWords) {
    let Some(p) = provider() else { return (Vec::new(), Vec::new()) };
    let mut asked: Vec<(ProofLang, Vec<(usize, usize)>)> = Vec::new();
    {
        let mut w = words().lock().unwrap_or_else(PoisonError::into_inner);
        w.current();
        for (a, b) in wordcraft_proof::words(text) {
            let lang = lang_at(a);
            if !w.covers(p.as_ref(), lang) || overlaps(skipped, a, b) {
                continue;
            }
            let Some(word) = text.get(a..b) else { continue };
            if accepted(text, a, b, word, opts) || w.known(word) {
                continue;
            }
            match asked.iter_mut().find(|(l, _)| *l == lang) {
                Some((_, v)) => v.push((a, b)),
                None => asked.push((lang, vec![(a, b)])),
            }
        }
    }
    let mut out = Vec::new();
    let mut waiting = Vec::new();
    for (lang, spans) in asked {
        let list: Vec<&str> = spans.iter().filter_map(|&(a, b)| text.get(a..b)).collect();
        let answers = p.check(lang, &list, wait);
        for (&(a, b), answer) in spans.iter().zip(answers.into_iter().chain(std::iter::repeat(None))) {
            match answer {
                Some(true) => {
                    out.push(Issue { start: a, end: b, kind: IssueKind::Spelling, message: message(lang).into(), suggestions: Vec::new(), lang })
                }
                Some(false) => {}
                None => waiting.extend(text.get(a..b).map(|w| (lang, Box::from(w)))),
            }
        }
    }
    (out, waiting)
}

/// Whether the provider has answered every one of `words` now (it isn't asked to wait).
pub(crate) fn answered(words: &WaitingWords) -> bool {
    let Some(p) = provider() else { return true };
    let mut langs: Vec<ProofLang> = words.iter().map(|w| w.0).collect();
    langs.sort_unstable();
    langs.dedup();
    langs.into_iter().all(|lang| {
        let list: Vec<&str> = words.iter().filter(|w| w.0 == lang).map(|w| &*w.1).collect();
        p.check(lang, &list, false).iter().all(Option::is_some)
    })
}

/// Whether bytes `a..b` overlap one of `skipped` (sorted, not overlapping).
fn overlaps(skipped: &[(usize, usize)], a: usize, b: usize) -> bool {
    let k = skipped.partition_point(|&(_, e)| e <= a);
    skipped.get(k).is_some_and(|&(s, _)| s < b)
}

/// What craft-proof's checks take as right in any language under `opts`: single letters, words
/// without letters, words with digits, words in capitals, words in web and e-mail addresses.
fn accepted(text: &str, a: usize, b: usize, word: &str, opts: &Options) -> bool {
    let w = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'').trim_matches('\'');
    if w.chars().count() <= 1 || !w.chars().any(char::is_alphabetic) {
        return true;
    }
    if opts.ignore_numbers && w.chars().any(|c| c.is_ascii_digit()) {
        return true;
    }
    if opts.ignore_uppercase && w.chars().any(|c| c.is_uppercase()) && !w.chars().any(char::is_lowercase) {
        return true;
    }
    if opts.ignore_internet {
        let start = text.get(..a).and_then(|t| t.char_indices().rev().find(|(_, c)| c.is_whitespace())).map_or(0, |(i, c)| i + c.len_utf8());
        let end = text.get(b..).and_then(|t| t.find(char::is_whitespace)).map_or(text.len(), |i| b + i);
        let token = text.get(start..end).unwrap_or("");
        if token.contains("://") || token.contains('@') || token.starts_with("www.") {
            return true;
        }
    }
    false
}

/// The spelling mark's message in `lang`'s language (English for those not listed).
fn message(lang: ProofLang) -> &'static str {
    let tag = lang.tag();
    match tag.split('-').next().unwrap_or("") {
        "de" => "Möglicher Rechtschreibfehler",
        "it" => "Possibile errore di ortografia",
        "cs" => "Možná pravopisná chyba",
        "bg" => "Възможна правописна грешка",
        "nl" => "Mogelijke spelfout",
        "fr" => "Faute d’orthographe possible",
        "sv" => "Möjligt stavfel",
        "da" => "Mulig stavefejl",
        "nb" | "nn" | "no" => "Mulig stavefeil",
        "fi" => "Mahdollinen kirjoitusvirhe",
        "uk" => "Можлива орфографічна помилка",
        "el" => "Πιθανό ορθογραφικό λάθος",
        "ro" => "Posibilă greșeală de ortografie",
        "hu" => "Lehetséges helyesírási hiba",
        "sk" => "Možná pravopisná chyba",
        "sl" => "Možna pravopisna napaka",
        _ => "Possible spelling mistake",
    }
}

/// Serialises the tests that install a provider (it is process-wide).
#[cfg(test)]
pub(crate) static PROVIDER_TESTS: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// German words ending in `q` are wrong; a word it hasn't seen yet is unknown without `wait`.
    struct Fake {
        seen: Mutex<HashSet<String>>,
    }

    impl SpellingProvider for Fake {
        fn spells(&self, lang: ProofLang) -> bool {
            lang == ProofLang::De
        }
        fn check(&self, _: ProofLang, words: &[&str], wait: bool) -> Vec<Option<bool>> {
            let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
            words
                .iter()
                .map(|w| {
                    let known = seen.contains(*w);
                    seen.insert(w.to_string());
                    (known || wait).then(|| w.ends_with('q'))
                })
                .collect()
        }
        fn suggest(&self, _: ProofLang, word: &str, _: usize) -> Vec<String> {
            vec![word.trim_end_matches('q').to_string()]
        }
    }

    #[test]
    fn a_provider_spells_the_languages_craft_proof_does_not() {
        let _held = PROVIDER_TESTS.lock().unwrap_or_else(PoisonError::into_inner);
        set_provider(Some(Arc::new(Fake { seen: Mutex::default() })));
        let text = "Das Hausq und www.Bergq.de BAUMQ Wald2q Feldq";
        let de = |_| ProofLang::De;
        // First look: nothing known yet, so nothing marked and the paragraph is pending.
        let (first, waiting) = issues(text, de, &Options::default(), &[], false);
        assert!(first.is_empty() && waiting.len() == 4, "{waiting:?}");
        assert!(answered(&waiting), "asked once, it knows them now");
        // Answered now: the misspelled words, not the address, capitals or words with digits.
        let (found, waiting) = issues(text, de, &Options::default(), &[], false);
        let pending = !waiting.is_empty();
        let marked: Vec<&str> = found.iter().filter_map(|i| text.get(i.start..i.end)).collect();
        assert_eq!((marked, pending), (vec!["Hausq", "Feldq"], false));
        assert_eq!(found[0].message, "Möglicher Rechtschreibfehler");
        // Skipped text, Key's user dictionary and Ignore All leave words alone.
        let at = text.find("Feldq").unwrap_or(0);
        assert_eq!(issues(text, de, &Options::default(), &[(at, at + 5)], true).0.len(), 1);
        wordcraft_proof::add_word("hausq");
        ignore_word("Feldq");
        assert!(issues(text, de, &Options::default(), &[], true).0.is_empty());
        wordcraft_proof::remove_word("hausq");
        assert_eq!(suggest_in("Hausq", 3, ProofLang::De), vec!["Haus".to_string()]);
        // English stays craft-proof's.
        assert!(issues("Hausq", |_| ProofLang::En, &Options::default(), &[], true).0.is_empty());
        set_provider(None);
        assert!(issues(text, de, &Options::default(), &[], true).0.is_empty());
    }

    /// Spells every language in place of craft-proof: words ending in `q` are wrong.
    struct Everything;

    impl SpellingProvider for Everything {
        fn spells(&self, _: ProofLang) -> bool {
            true
        }
        fn check(&self, _: ProofLang, words: &[&str], _: bool) -> Vec<Option<bool>> {
            words.iter().map(|w| Some(w.ends_with('q'))).collect()
        }
        fn suggest(&self, _: ProofLang, word: &str, _: usize) -> Vec<String> {
            vec![word.trim_end_matches('q').to_string()]
        }
        fn replaces(&self, _: ProofLang) -> bool {
            true
        }
    }

    /// Not installed (the provider is process-wide and other layout tests spell English).
    #[test]
    fn a_provider_can_spell_english_in_place_of_craft_proof() {
        let fake = Fake { seen: Mutex::default() };
        let (mut everything, mut beside) = (Words::default(), Words::default());
        // A provider that replaces craft-proof covers English and the pack languages; one beside
        // it covers neither.
        assert!(everything.covers(&Everything, ProofLang::En) && everything.covers(&Everything, ProofLang::from_tag(Some("es-ES"))));
        assert!(!beside.covers(&fake, ProofLang::En) && !everything.covers(&Everything, ProofLang::Other));
        // craft-proof's spelling issues in a replaced language go; its grammar stays.
        let issue = |kind| Issue { start: 0, end: 4, kind, message: String::new(), suggestions: Vec::new(), lang: ProofLang::En };
        let mut found = vec![issue(IssueKind::Spelling), issue(IssueKind::Grammar)];
        drop_replaced_by(&fake, &mut found);
        assert_eq!(found.len(), 2, "a provider that doesn't replace leaves craft-proof's issues");
        drop_replaced_by(&Everything, &mut found);
        assert_eq!(found.iter().map(|i| i.kind).collect::<Vec<_>>(), [IssueKind::Grammar]);
    }
}
