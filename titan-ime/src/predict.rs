//! Word prediction: completions of the word being typed, a few corrections when it isn't a word,
//! and the next word after a space. The words and their weights come from words.tsv and
//! bigrams.tsv (dict/make-dict.py: Debian's word lists and presage's counts); what the user
//! types is learned on top (learned.json), never in secret fields or terminals.

use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

/// a learned use counts as much as this much dictionary weight
const LEARNED: u64 = 20000;
/// a word that has followed the previous word counts this much per time
const FOLLOWS: u64 = 4000;
const LEARNED_MAX: usize = 5000;

#[derive(Default)]
pub struct Dict {
    /// (lowercase, the word, weight), sorted by the lowercase
    words: Vec<(String, String, u32)>,
    known: HashMap<String, usize>,
    follow: HashMap<String, Vec<(String, u32)>>,
}

impl Dict {
    pub fn load(dir: &Path) -> Dict {
        let mut d = Dict::default();
        if let Ok(s) = std::fs::read_to_string(dir.join("words.tsv")) {
            for line in s.lines() {
                if let Some((w, n)) = line.split_once('\t') {
                    d.words.push((w.to_lowercase(), w.to_string(), n.parse().unwrap_or(1)));
                }
            }
        }
        d.index();
        if let Ok(s) = std::fs::read_to_string(dir.join("bigrams.tsv")) {
            for line in s.lines() {
                let f: Vec<&str> = line.split('\t').collect();
                if f.len() == 3 {
                    d.follow.entry(f[0].to_string()).or_default().push((f[1].to_string(), f[2].parse().unwrap_or(1)));
                }
            }
        }
        d
    }

    /// from (word, weight) pairs (tests)
    #[cfg(test)]
    pub fn from_words(list: &[(&str, u32)], bigrams: &[(&str, &str, u32)]) -> Dict {
        let mut d = Dict { words: list.iter().map(|(w, n)| (w.to_lowercase(), w.to_string(), *n)).collect(), ..Default::default() };
        d.index();
        for (a, b, n) in bigrams {
            d.follow.entry(a.to_string()).or_default().push((b.to_string(), *n));
        }
        d
    }

    fn index(&mut self) {
        self.words.sort_by(|a, b| a.0.cmp(&b.0).then(b.2.cmp(&a.2)));
        self.known.clear();
        for (i, w) in self.words.iter().enumerate() {
            self.known.entry(w.0.clone()).or_insert(i);
        }
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }
}

#[derive(Default)]
struct Learned {
    uni: HashMap<String, u32>,
    bi: HashMap<String, HashMap<String, u32>>,
}

pub struct Predictor {
    pub dict: Dict,
    learned: Learned,
    path: Option<PathBuf>,
    dirty: bool,
    /// where the text before the cursor was at the last look (its length), so a word is learned once
    last_len: usize,
}

/// a character of a word (letters, digits, an apostrophe, a hyphen)
fn wordish(c: char) -> bool {
    c.is_alphanumeric() || c == '\'' || c == '’' || c == '-'
}

/// What's before the cursor, read: the word being typed, the word before it (when only spaces
/// part them), and whether a sentence starts here
pub fn context(before: &str) -> (String, Option<String>, bool) {
    let cut = before.char_indices().rev().find(|(_, c)| !wordish(*c)).map_or(0, |(i, c)| i + c.len_utf8());
    let word = before[cut..].to_string();
    let rest = &before[..cut];
    let trimmed = rest.trim_end_matches([' ', '\t']);
    let spaced = trimmed.len() < rest.len() || rest.is_empty();
    let prev = if spaced && !trimmed.is_empty() && trimmed.chars().last().is_some_and(wordish) {
        let p = trimmed.char_indices().rev().find(|(_, c)| !wordish(*c)).map_or(0, |(i, c)| i + c.len_utf8());
        Some(trimmed[p..].to_string())
    } else {
        None
    };
    let t = rest.trim_end();
    let start = t.is_empty() || t.ends_with(['.', '!', '?', '\n']);
    (word, prev, start)
}

/// the suggestion in the typed word's case: capitalised after a capital, all caps after caps
fn cased(word: &str, typed: &str, sentence_start: bool) -> String {
    let mut chars = typed.chars();
    let first_upper = chars.next().is_some_and(char::is_uppercase);
    let all_upper = typed.chars().count() > 1 && typed.chars().all(|c| !c.is_lowercase());
    if all_upper {
        return word.to_uppercase();
    }
    if (first_upper || (typed.is_empty() && sentence_start)) && word.chars().next().is_some_and(char::is_lowercase) {
        let mut c = word.chars();
        return c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default();
    }
    word.to_string()
}

/// the words one edit away (a letter dropped, swapped with the next, changed or added)
fn edits1(w: &str) -> HashSet<String> {
    let chars: Vec<char> = w.chars().collect();
    let mut out = HashSet::new();
    let letters = "abcdefghijklmnopqrstuvwxyz'";
    for i in 0..=chars.len() {
        if i < chars.len() {
            out.insert(chars[..i].iter().chain(&chars[i + 1..]).collect());
            if i + 1 < chars.len() {
                let mut c = chars.clone();
                c.swap(i, i + 1);
                out.insert(c.into_iter().collect());
            }
            for l in letters.chars() {
                let mut c = chars.clone();
                c[i] = l;
                out.insert(c.into_iter().collect());
            }
        }
        for l in letters.chars() {
            let mut c = chars.clone();
            c.insert(i, l);
            out.insert(c.into_iter().collect());
        }
    }
    out
}

impl Predictor {
    pub fn new(dict: Dict, learned_path: Option<PathBuf>) -> Predictor {
        let mut p = Predictor { dict, learned: Learned::default(), path: learned_path, dirty: false, last_len: 0 };
        if let Some(v) = p.path.as_ref().and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            if let Some(u) = v["uni"].as_object() {
                p.learned.uni = u.iter().filter_map(|(k, n)| Some((k.clone(), n.as_u64()? as u32))).collect();
            }
            if let Some(b) = v["bi"].as_object() {
                for (a, m) in b {
                    if let Some(m) = m.as_object() {
                        p.learned.bi.insert(a.clone(), m.iter().filter_map(|(k, n)| Some((k.clone(), n.as_u64()? as u32))).collect());
                    }
                }
            }
        }
        p
    }

    fn follows(&self, prev: Option<&str>, word_lower: &str) -> u64 {
        let Some(p) = prev.map(str::to_lowercase) else { return 0 };
        let d = self.dict.follow.get(&p).and_then(|l| l.iter().find(|(w, _)| w.to_lowercase() == word_lower)).map_or(0, |(_, n)| *n as u64);
        let l = self.learned.bi.get(&p).and_then(|m| m.get(word_lower)).copied().unwrap_or(0) as u64;
        (d + l * 5) * FOLLOWS
    }

    fn learned_weight(&self, word_lower: &str) -> u64 {
        self.learned.uni.get(word_lower).copied().unwrap_or(0) as u64 * LEARNED
    }

    /// Up to `n` words for what's before the cursor
    pub fn suggest(&self, before: &str, n: usize) -> Vec<String> {
        let (typed, prev, start) = context(before);
        let prev = prev.as_deref();
        let mut scored: HashMap<String, (u64, String)> = HashMap::new();
        let mut add = |lower: &str, word: &str, score: u64| {
            let e = scored.entry(lower.to_string()).or_insert((0, word.to_string()));
            if score > e.0 {
                *e = (score, word.to_string());
            }
        };
        if typed.is_empty() {
            // the next word: what has followed the previous one
            let Some(p) = prev.map(str::to_lowercase) else { return Vec::new() };
            if let Some(l) = self.dict.follow.get(&p) {
                for (w, _) in l {
                    add(&w.to_lowercase(), w, self.follows(prev, &w.to_lowercase()));
                }
            }
            if let Some(m) = self.learned.bi.get(&p) {
                for w in m.keys() {
                    let word = self.dict.known.get(w).map_or(w.as_str(), |i| self.dict.words[*i].1.as_str());
                    add(w, word, self.follows(prev, w));
                }
            }
        } else {
            let lower = typed.to_lowercase();
            let from = self.dict.words.partition_point(|w| w.0.as_str() < lower.as_str());
            for (l, w, weight) in self.dict.words[from..].iter().take_while(|w| w.0.starts_with(&lower)) {
                if *l == lower && cased(w, &typed, start) == typed {
                    continue; // already typed as it is
                }
                add(l, w, *weight as u64 + self.learned_weight(l) + self.follows(prev, l));
            }
            for (l, _) in self.learned.uni.iter().filter(|(l, c)| l.starts_with(&lower) && **l != lower && **c >= 2) {
                if !self.dict.known.contains_key(l) {
                    add(l, l, self.learned_weight(l) + self.follows(prev, l));
                }
            }
            // a few corrections when the word isn't one
            if lower.chars().count() >= 3 && !self.dict.known.contains_key(&lower) && !self.learned.uni.contains_key(&lower) {
                for e in edits1(&lower) {
                    if let Some(i) = self.dict.known.get(&e) {
                        let (l, w, weight) = &self.dict.words[*i];
                        add(l, w, (*weight as u64 + self.learned_weight(l)) / 4);
                    }
                }
            }
        }
        let mut list: Vec<(u64, String)> = scored.into_values().collect();
        list.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        list.into_iter().take(n).map(|(_, w)| cased(&w, &typed, start)).collect()
    }

    /// Learn from what's before the cursor: a word just finished (a space or a mark typed after
    /// it), with the one before it
    pub fn observe(&mut self, before: &str) {
        let grew = before.len() > self.last_len;
        self.last_len = before.len();
        if !grew {
            return;
        }
        let Some(last) = before.chars().last() else { return };
        if wordish(last) {
            return;
        }
        let body = &before[..before.len() - last.len_utf8()];
        let (word, prev, _) = context(body);
        if word.chars().count() < 2 || word.chars().all(|c| c.is_ascii_digit()) {
            return;
        }
        let lower = word.to_lowercase();
        *self.learned.uni.entry(lower.clone()).or_insert(0) += 1;
        if let Some(p) = prev {
            *self.learned.bi.entry(p.to_lowercase()).or_default().entry(lower).or_insert(0) += 1;
        }
        if self.learned.uni.len() > LEARNED_MAX {
            // the least used go
            let mut v: Vec<(String, u32)> = self.learned.uni.drain().collect();
            v.sort_by(|a, b| b.1.cmp(&a.1));
            v.truncate(LEARNED_MAX * 9 / 10);
            self.learned.uni = v.into_iter().collect();
        }
        self.dirty = true;
    }

    /// a new field: where its text stands now (nothing learned from what was already there)
    pub fn reset(&mut self, before: &str) {
        self.last_len = before.len();
    }

    pub fn save(&mut self) {
        if !self.dirty {
            return;
        }
        let Some(path) = self.path.clone() else { return };
        let v = json!({ "uni": self.learned.uni, "bi": self.learned.bi });
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, v.to_string()).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
            self.dirty = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict() -> Dict {
        Dict::from_words(
            &[("the", 9000), ("there", 900), ("their", 800), ("then", 700), ("hello", 300), ("help", 400), ("I", 8000), ("world", 300), ("word", 200), ("London", 60)],
            &[("hello", "world", 5), ("the", "world", 2)],
        )
    }

    #[test]
    fn reads_the_context() {
        assert_eq!(context("Hello wor"), ("wor".into(), Some("Hello".into()), false));
        assert_eq!(context("Done. Th"), ("Th".into(), None, true));
        assert_eq!(context(""), ("".into(), None, true));
        assert_eq!(context("say hello "), ("".into(), Some("hello".into()), false));
        assert_eq!(context("don’t"), ("don’t".into(), None, true));
    }

    #[test]
    fn completes_by_weight_and_case() {
        let p = Predictor::new(dict(), None);
        assert_eq!(p.suggest("the", 3), vec!["there", "their", "then"]);
        assert_eq!(p.suggest("so: The", 2), vec!["There", "Their"]);
        assert_eq!(p.suggest("THE", 1), vec!["THERE"]);
        assert_eq!(p.suggest("i", 1), vec!["I"]);
        assert_eq!(p.suggest("lon", 1), vec!["London"]);
        // the next word, and a correction
        assert_eq!(p.suggest("hello ", 1), vec!["world"]);
        assert_eq!(p.suggest("so wrold", 2), vec!["world"]);
    }

    #[test]
    fn learns_typed_words() {
        let dir = std::env::temp_dir().join(format!("titan-ime-test-{}", std::process::id()));
        let path = dir.join("learned.json");
        let mut p = Predictor::new(dict(), Some(path.clone()));
        let mut text = String::new();
        for _ in 0..2 {
            for c in "zorblax help ".chars() {
                text.push(c);
                p.observe(&text);
            }
        }
        assert_eq!(p.suggest("zor", 1), vec!["zorblax"]);
        assert_eq!(p.suggest("so zorblax ", 1), vec!["help"]);
        // deleting doesn't learn again
        p.observe("zorblax ");
        p.observe("zorblax h");
        p.save();
        let q = Predictor::new(dict(), Some(path));
        assert_eq!(q.suggest("zorb", 1), vec!["zorblax"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_dictionary_if_built() {
        // out/titan-ime-dict, when make-dict.py has run (the build does)
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../out/titan-ime-dict");
        if !dir.join("words.tsv").exists() {
            return;
        }
        let p = Predictor::new(Dict::load(&dir), None);
        assert!(p.dict.len() > 100_000);
        let s = p.suggest("I would like to thi", 3);
        assert!(s.contains(&"think".to_string()) || s.contains(&"this".to_string()), "{s:?}");
        assert_eq!(p.suggest("of ", 1), vec!["the"]);
        let t = std::time::Instant::now();
        for _ in 0..20 {
            p.suggest("s", 3);
        }
        assert!(t.elapsed().as_millis() < 2000, "slow: {:?}", t.elapsed());
    }
}
