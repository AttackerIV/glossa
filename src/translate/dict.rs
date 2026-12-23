//! Decoupled **Word Lookup** layer (Youdao Dict JSON + Free Dictionary API).
//!
//! Performs bounded 2-second **Scatter–Gather** concurrent retrieval for single
//! English **Headwords** and caches only successful **Word Cards** in a 128-entry
//! LRU cache (**Negative Caching Suppression**).

use super::card::{pos_title, WordBlock, WordCard};
use reqwest::blocking::Client;
use serde::Deserialize;
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const YOUDAO_ENDPOINT: &str = "https://dict.youdao.com/jsonapi_s";
const FREEDICT_ENDPOINT: &str = "https://api.dictionaryapi.dev/api/v2/entries/en";

/// Default capacity of the positive-only **Word Card** LRU cache.
pub const WORD_CACHE_CAPACITY: usize = 128;

/// Positive-only in-memory LRU cache for resolved **Word Cards**.
#[derive(Debug)]
pub struct WordCache {
    capacity: usize,
    entries: HashMap<String, WordCard>,
    order: VecDeque<String>,
}

impl WordCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Returns a cloned **Word Card** and promotes the key to most-recently-used.
    pub fn get(&mut self, key: &str) -> Option<WordCard> {
        let card = self.entries.get(key)?.clone();
        self.promote(key);
        Some(card)
    }

    /// Inserts a successful **Word Card**, evicting the least-recently-used entry if full.
    pub fn insert(&mut self, key: String, card: WordCard) {
        if self.entries.contains_key(&key) {
            self.entries.insert(key.clone(), card);
            self.promote(&key);
            return;
        }
        if self.entries.len() >= self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, card);
    }

    fn promote(&mut self, key: &str) {
        if let Some(pos) = self.order.iter().position(|existing| existing == key) {
            if let Some(existing) = self.order.remove(pos) {
                self.order.push_back(existing);
            }
        }
    }
}

/// Partial data parsed from a single dictionary source before merging.
#[derive(Debug, Default)]
pub(crate) struct DictPartial {
    pub(crate) ipa: Option<String>,
    pub(crate) blocks: Vec<WordBlock>,
}

/// Queries Youdao and Free Dictionary concurrently within `budget` and merges
/// available results into a **Word Card**. Returns `None` if neither source yields
/// dictionary definitions within budget.
pub(crate) fn lookup_word(client: &Client, headword: &str, budget: Duration) -> Option<WordCard> {
    let deadline = Instant::now() + budget;
    let (tx, rx) = mpsc::channel::<(SourceKind, Option<DictPartial>)>();

    let youdao_client = client.clone();
    let youdao_word = headword.to_owned();
    let youdao_tx = tx.clone();
    thread::spawn(move || {
        let res = fetch_youdao(&youdao_client, &youdao_word);
        let _ = youdao_tx.send((SourceKind::Youdao, res));
    });

    let free_client = client.clone();
    let free_word = headword.to_owned();
    thread::spawn(move || {
        let res = fetch_freedict(&free_client, &free_word);
        let _ = tx.send((SourceKind::FreeDict, res));
    });

    let mut youdao: Option<DictPartial> = None;
    let mut freedict: Option<DictPartial> = None;

    for _ in 0..2 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok((SourceKind::Youdao, result)) => youdao = result,
            Ok((SourceKind::FreeDict, result)) => freedict = result,
            Err(_) => break,
        }
    }

    merge_partials(headword, youdao, freedict)
}

#[derive(Debug, Clone, Copy)]
enum SourceKind {
    Youdao,
    FreeDict,
}

fn fetch_youdao(client: &Client, headword: &str) -> Option<DictPartial> {
    let url = format!(
        "{YOUDAO_ENDPOINT}?doctype=json&jsonversion=4&q={}&le=eng",
        urlencoding::encode(headword)
    );
    let response = client
        .get(url)
        .timeout(Duration::from_secs(2))
        .send()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = response.text().ok()?;
    parse_youdao(&body)
}

fn fetch_freedict(client: &Client, headword: &str) -> Option<DictPartial> {
    let url = format!("{FREEDICT_ENDPOINT}/{}", urlencoding::encode(headword));
    let response = client
        .get(url)
        .timeout(Duration::from_secs(2))
        .send()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = response.text().ok()?;
    parse_freedict(&body)
}

/// Merges Youdao (IPA + ZH glosses) and Free Dictionary (IPA fallback + EN glosses)
/// into a unified **Word Card**, preserving Youdao part-of-speech order first.
pub(crate) fn merge_partials(
    headword: &str,
    youdao: Option<DictPartial>,
    freedict: Option<DictPartial>,
) -> Option<WordCard> {
    let ipa = youdao
        .as_ref()
        .and_then(|part| part.ipa.clone())
        .or_else(|| freedict.as_ref().and_then(|part| part.ipa.clone()));

    let mut pos_order: Vec<String> = Vec::new();
    let mut zh_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut en_map: HashMap<String, Vec<String>> = HashMap::new();

    for source in [youdao, freedict].into_iter().flatten() {
        for block in source.blocks {
            let key = pos_title(&block.pos);
            if !pos_order.iter().any(|existing| existing == &key) {
                pos_order.push(key.clone());
            }
            let zh_entry = zh_map.entry(key.clone()).or_default();
            for gloss in block.zh {
                if !zh_entry.iter().any(|existing| existing == &gloss) {
                    zh_entry.push(gloss);
                }
            }
            let en_entry = en_map.entry(key).or_default();
            for gloss in block.en {
                if !en_entry.iter().any(|existing| existing == &gloss) {
                    en_entry.push(gloss);
                }
            }
        }
    }

    let blocks: Vec<WordBlock> = pos_order
        .into_iter()
        .map(|pos| WordBlock {
            zh: zh_map.remove(&pos).unwrap_or_default(),
            en: en_map.remove(&pos).unwrap_or_default(),
            pos,
        })
        .filter(|block| !(block.zh.is_empty() && block.en.is_empty()))
        .collect();

    if blocks.is_empty() {
        return None;
    }

    Some(WordCard {
        headword: headword.to_owned(),
        ipa,
        blocks,
    })
}

#[derive(Debug, Deserialize)]
struct YoudaoResponse {
    ec: Option<YoudaoEc>,
    simple: Option<YoudaoSimple>,
}

#[derive(Debug, Deserialize)]
struct YoudaoEc {
    word: Option<YoudaoEcWord>,
}

#[derive(Debug, Deserialize)]
struct YoudaoEcWord {
    usphone: Option<String>,
    ukphone: Option<String>,
    trs: Option<Vec<YoudaoTr>>,
}

#[derive(Debug, Deserialize)]
struct YoudaoTr {
    pos: Option<String>,
    tran: Option<String>,
}

#[derive(Debug, Deserialize)]
struct YoudaoSimple {
    word: Option<Vec<YoudaoSimpleWord>>,
}

#[derive(Debug, Deserialize)]
struct YoudaoSimpleWord {
    usphone: Option<String>,
    ukphone: Option<String>,
}

/// Parses Youdao `jsonapi_s` English-Chinese (`ec`) payload.
pub(crate) fn parse_youdao(body: &str) -> Option<DictPartial> {
    let parsed: YoudaoResponse = serde_json::from_str(body).ok()?;
    let ec_word = parsed.ec.and_then(|ec| ec.word);
    let simple_word = parsed
        .simple
        .and_then(|simple| simple.word)
        .and_then(|mut words| words.drain(..).next());

    let raw_ipa = ec_word
        .as_ref()
        .and_then(|w| non_empty(&w.usphone).or_else(|| non_empty(&w.ukphone)))
        .or_else(|| {
            simple_word
                .as_ref()
                .and_then(|w| non_empty(&w.usphone).or_else(|| non_empty(&w.ukphone)))
        });
    let ipa = raw_ipa.map(format_ipa);

    let mut blocks = Vec::new();
    if let Some(trs) = ec_word.and_then(|w| w.trs) {
        for tr in trs {
            let Some(tran) = non_empty(&tr.tran) else {
                continue;
            };
            let pos = non_empty(&tr.pos).unwrap_or_else(|| "Note".to_owned());
            let zh: Vec<String> = tran
                .split(['；', ';'])
                .map(|part| part.trim())
                .filter(|part| !part.is_empty())
                .map(ToOwned::to_owned)
                .collect();
            if !zh.is_empty() {
                blocks.push(WordBlock {
                    pos,
                    zh,
                    en: Vec::new(),
                });
            }
        }
    }

    if blocks.is_empty() {
        return None;
    }

    Some(DictPartial { ipa, blocks })
}

#[derive(Debug, Deserialize)]
struct FreeDictEntry {
    phonetic: Option<String>,
    phonetics: Option<Vec<FreeDictPhonetic>>,
    meanings: Option<Vec<FreeDictMeaning>>,
}

#[derive(Debug, Deserialize)]
struct FreeDictPhonetic {
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FreeDictMeaning {
    #[serde(rename = "partOfSpeech")]
    part_of_speech: Option<String>,
    definitions: Option<Vec<FreeDictDefinition>>,
}

#[derive(Debug, Deserialize)]
struct FreeDictDefinition {
    definition: Option<String>,
}

/// Parses Free Dictionary API `/api/v2/entries/en/<word>` JSON payload.
pub(crate) fn parse_freedict(body: &str) -> Option<DictPartial> {
    let entries: Vec<FreeDictEntry> = serde_json::from_str(body).ok()?;
    let mut ipa: Option<String> = None;
    let mut blocks = Vec::new();

    for entry in entries {
        if ipa.is_none() {
            ipa = non_empty(&entry.phonetic)
                .or_else(|| {
                    entry
                        .phonetics
                        .as_ref()
                        .and_then(|items| items.iter().find_map(|item| non_empty(&item.text)))
                })
                .map(format_ipa);
        }
        if let Some(meanings) = entry.meanings {
            for meaning in meanings {
                let pos = non_empty(&meaning.part_of_speech).unwrap_or_else(|| "Note".to_owned());
                let en: Vec<String> = meaning
                    .definitions
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|def| non_empty(&def.definition))
                    .collect();
                if !en.is_empty() {
                    blocks.push(WordBlock {
                        pos,
                        zh: Vec::new(),
                        en,
                    });
                }
            }
        }
    }

    if blocks.is_empty() {
        return None;
    }

    Some(DictPartial { ipa, blocks })
}

fn non_empty(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn format_ipa(raw: String) -> String {
    let stripped = raw.trim().trim_matches('/').trim();
    format!("/{stripped}/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_youdao_and_merges_with_freedict() {
        let youdao_json = r#"{
            "ec": {
                "word": {
                    "usphone": "kənˈsɜːrv",
                    "trs": [
                        {"pos": "v.", "tran": "保护，保存；使守恒"},
                        {"pos": "n.", "tran": "蜜饯；果脯"}
                    ]
                }
            }
        }"#;
        let freedict_json = r#"[{
            "phonetic": "/kənˈsɜːv/",
            "meanings": [
                {
                    "partOfSpeech": "verb",
                    "definitions": [
                        {"definition": "Protect from harm or destruction."},
                        {"definition": "Prevent wasteful overuse."}
                    ]
                },
                {
                    "partOfSpeech": "noun",
                    "definitions": [
                        {"definition": "Fruit preserved with sugar."}
                    ]
                }
            ]
        }]"#;

        let youdao = parse_youdao(youdao_json).expect("youdao parsed");
        let freedict = parse_freedict(freedict_json).expect("freedict parsed");
        let card = merge_partials("conserve", Some(youdao), Some(freedict)).expect("merged card");

        assert_eq!(card.headword, "conserve");
        assert_eq!(card.ipa.as_deref(), Some("/kənˈsɜːrv/"));
        assert_eq!(card.blocks.len(), 2);
        assert_eq!(card.blocks[0].pos, "Verb");
        assert_eq!(card.blocks[0].zh, vec!["保护，保存", "使守恒"]);
        assert_eq!(card.blocks[0].en.len(), 2);
        assert_eq!(card.blocks[1].pos, "Noun");
        assert_eq!(card.blocks[1].zh, vec!["蜜饯", "果脯"]);
        assert_eq!(card.blocks[1].en, vec!["Fruit preserved with sugar."]);
    }

    #[test]
    fn merge_succeeds_when_only_one_source_responds() {
        let youdao = parse_youdao(
            r#"{"ec":{"word":{"ukphone":"rʌn","trs":[{"pos":"v.","tran":"跑；运行"}]}}}"#,
        );
        let card = merge_partials("run", youdao, None).expect("youdao-only card");
        assert_eq!(card.ipa.as_deref(), Some("/rʌn/"));
        assert_eq!(card.blocks[0].zh, vec!["跑", "运行"]);
        assert!(card.blocks[0].en.is_empty());
    }

    #[test]
    fn word_cache_evicts_lru_and_promotes_hits() {
        let mut cache = WordCache::new(2);
        let mk = |word: &str| WordCard {
            headword: word.into(),
            ipa: None,
            blocks: vec![],
        };
        cache.insert("a".into(), mk("a"));
        cache.insert("b".into(), mk("b"));
        // Touch "a" so "b" becomes least recently used.
        assert!(cache.get("a").is_some());
        cache.insert("c".into(), mk("c"));

        assert!(cache.get("a").is_some());
        assert!(cache.get("b").is_none());
        assert!(cache.get("c").is_some());
    }
}
