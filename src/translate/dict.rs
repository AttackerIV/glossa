//! Decoupled **Word Lookup** layer (Youdao Dict JSON + Free Dictionary API).
//!
//! Performs bounded 2-second **Scatter–Gather** concurrent retrieval for single
//! English **Headwords** and caches only successful **Word Cards** in a 128-entry
//! LRU cache (**Negative Caching Suppression**).

use super::card::{pos_title, WordBlock, WordCard};
use futures_util::future;
use reqwest::Client;
use serde::Deserialize;
use std::collections::{HashMap, VecDeque};
use std::time::Duration;

const YOUDAO_ENDPOINT: &str = "https://dict.youdao.com/jsonapi";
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
/// dictionary definitions within budget. Dropping the future cancels both HTTP
/// requests immediately.
pub(crate) async fn lookup_word(
    client: &Client,
    headword: &str,
    budget: Duration,
) -> Option<WordCard> {
    let deadline = tokio::time::Instant::now() + budget;
    let (youdao, freedict) = future::join(
        async {
            tokio::time::timeout_at(deadline, fetch_youdao(client, headword))
                .await
                .ok()
                .flatten()
        },
        async {
            tokio::time::timeout_at(deadline, fetch_freedict(client, headword))
                .await
                .ok()
                .flatten()
        },
    )
    .await;

    merge_partials(headword, youdao, freedict)
}

async fn fetch_youdao(client: &Client, headword: &str) -> Option<DictPartial> {
    let url = format!(
        "{YOUDAO_ENDPOINT}?q={}&le=eng",
        urlencoding::encode(headword)
    );
    let response = client
        .get(url)
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = response.text().await.ok()?;
    parse_youdao(&body, headword)
}

async fn fetch_freedict(client: &Client, headword: &str) -> Option<DictPartial> {
    let url = format!("{FREEDICT_ENDPOINT}/{}", urlencoding::encode(headword));
    let response = client
        .get(url)
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = response.text().await.ok()?;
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
    input: Option<String>,
    ec: Option<YoudaoEc>,
    simple: Option<YoudaoSimple>,
}

#[derive(Debug, Deserialize)]
struct YoudaoEc {
    word: Option<Vec<YoudaoEcWord>>,
}

#[derive(Debug, Deserialize)]
struct YoudaoEcWord {
    usphone: Option<String>,
    ukphone: Option<String>,
    trs: Option<Vec<YoudaoTrGroup>>,
}

#[derive(Debug, Deserialize)]
struct YoudaoTrGroup {
    tr: Option<Vec<YoudaoTrItem>>,
}

#[derive(Debug, Deserialize)]
struct YoudaoTrItem {
    l: Option<YoudaoTrLine>,
}

#[derive(Debug, Deserialize)]
struct YoudaoTrLine {
    i: Option<Vec<String>>,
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

/// Parses Youdao `jsonapi` English-Chinese (`ec`) payload and requires the
/// echoed `input` to match the queried headword exactly.
pub(crate) fn parse_youdao(body: &str, headword: &str) -> Option<DictPartial> {
    let parsed: YoudaoResponse = serde_json::from_str(body).ok()?;
    let returned = non_empty(&parsed.input)?;
    if returned != headword.trim() {
        return None;
    }

    let ec_word = parsed
        .ec
        .and_then(|ec| ec.word)
        .and_then(|mut words| words.drain(..).next());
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
    let ipa = raw_ipa
        .as_deref()
        .and_then(|s| s.split([';', '；']).map(str::trim).find(|p| !p.is_empty()))
        .map(|p| format_ipa(p.to_owned()));

    let mut blocks = Vec::new();
    if let Some(groups) = ec_word.and_then(|w| w.trs) {
        for group in groups {
            for item in group.tr.unwrap_or_default() {
                for line in item.l.and_then(|l| l.i).unwrap_or_default() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let (pos, tran) = split_pos_and_tran(trimmed);
                    let zh: Vec<String> = tran
                        .split(['；', ';'])
                        .map(str::trim)
                        .filter(|part| !part.is_empty())
                        .map(ToOwned::to_owned)
                        .collect();
                    if !zh.is_empty() {
                        blocks.push(WordBlock {
                            pos: pos.to_owned(),
                            zh,
                            en: Vec::new(),
                        });
                    }
                }
            }
        }
    }

    if blocks.is_empty() {
        return None;
    }

    Some(DictPartial { ipa, blocks })
}

fn split_pos_and_tran(line: &str) -> (&str, &str) {
    if let Some((first, rest)) = line.split_once(char::is_whitespace) {
        if let Some(stem) = first.strip_suffix('.') {
            if !stem.is_empty() && stem.len() <= 7 && stem.bytes().all(|b| b.is_ascii_alphabetic())
            {
                let rest = rest.trim();
                if !rest.is_empty() {
                    return (first, rest);
                }
            }
        }
    }
    ("Note", line)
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
            "input": "conserve",
            "ec": {
                "word": [{
                    "usphone": "kənˈsɜːrv; ˈkɑːnsɜːrv",
                    "trs": [
                        {"tr": [{"l": {"i": ["v. 保护，保存；使守恒"]}}]},
                        {"tr": [{"l": {"i": ["n. 蜜饯；果脯"]}}]}
                    ]
                }]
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

        let youdao = parse_youdao(youdao_json, "conserve").expect("youdao parsed");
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
    fn youdao_rejects_mismatched_missing_or_wrong_case_input() {
        let decoy_json = r#"{
            "input": "vane",
            "ec": {
                "word": [{
                    "usphone": "veɪn",
                    "trs": [{"tr": [{"l": {"i": ["n. 叶片"]}}]}]
                }]
            }
        }"#;
        assert!(parse_youdao(decoy_json, "importance").is_none());

        let missing_input =
            r#"{"ec":{"word":[{"usphone":"rʌn","trs":[{"tr":[{"l":{"i":["v. 跑"]}}]}]}]}}"#;
        assert!(parse_youdao(missing_input, "run").is_none());

        let wrong_case = r#"{"input":"us","ec":{"word":[{"usphone":"ʌs","trs":[{"tr":[{"l":{"i":["pron. 我们"]}}]}]}]}}"#;
        assert!(parse_youdao(wrong_case, "US").is_none());
    }

    #[test]
    fn merge_succeeds_when_only_one_source_responds() {
        let youdao = parse_youdao(
            r#"{"input":"run","ec":{"word":[{"ukphone":"rʌn","trs":[{"tr":[{"l":{"i":["v. 跑；运行"]}}]}]}]}}"#,
            "run",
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
