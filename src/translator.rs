use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::error::Error;
use std::time::Duration;

// Legacy endpoints cleared prior to initial standalone commit.
// Replaced during refactoring per docs/design.md.
const GOOGLE_MIRROR: &str = "";
const DEEPLX_URL: &str = "";
const BAIDU_APPID: &str = "";
const BAIDU_SECRET: &str = "";

#[derive(Debug, Clone, Copy)]
pub enum TranslationService {
    DeepLX,
    Google,
    Baidu,
}

#[derive(Debug, Clone)]
pub struct Translated {
    /// Pango markup for the on-screen result view.
    pub display: String,
    /// Unformatted text for clipboard copy and logging.
    pub plain: String,
}

impl Translated {
    /// Plain translation (sentences, dictionary fallback): display is the
    /// XML-escaped text so it is safe to feed through `Label::set_markup`.
    fn plain_text(text: String) -> Self {
        Self {
            display: escape_markup(&text),
            plain: text,
        }
    }

    /// Structured word card rendered twice: markup for display, plain for copy.
    fn card(card: &WordCard) -> Self {
        Self {
            display: render_word_markup(card),
            plain: render_word_plain(card),
        }
    }
}

/// One part-of-speech block of a word card.
struct WordBlock {
    pos: String,
    zh: Vec<String>,
    en: Vec<String>,
}

struct WordCard {
    headword: String,
    ipa: Option<String>,
    blocks: Vec<WordBlock>,
}

/// Indent for word-card content lines (visual only; wrapped continuations
/// return to the left margin, which reads as a normal paragraph).
const WORD_INDENT: &str = "  ";

fn escape_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => {
                out.push('&');
                out.push_str("amp;");
            }
            '<' => {
                out.push('&');
                out.push_str("lt;");
            }
            '>' => {
                out.push('&');
                out.push_str("gt;");
            }
            _ => out.push(c),
        }
    }
    out
}

fn render_word_markup(card: &WordCard) -> String {
    let mut out = format!("<b>{}</b>", escape_markup(&card.headword));
    if let Some(ipa) = &card.ipa {
        out.push_str("  ");
        out.push_str(&escape_markup(ipa));
    }
    for block in &card.blocks {
        out.push_str("\n\n");
        out.push_str(&format!("<b>▸ {}</b>", escape_markup(&pos_title(&block.pos))));
        if let Some(joined) = join_zh(&block.zh) {
            out.push('\n');
            out.push_str(WORD_INDENT);
            out.push_str(&escape_markup(&joined));
        }
        for (i, gloss) in block.en.iter().take(5).enumerate() {
            out.push('\n');
            out.push_str(WORD_INDENT);
            out.push_str(&format!("{}. {}", i + 1, escape_markup(gloss)));
        }
    }
    out
}

fn render_word_plain(card: &WordCard) -> String {
    let mut out = card.headword.clone();
    if let Some(ipa) = &card.ipa {
        out.push_str("  ");
        out.push_str(ipa);
    }
    for block in &card.blocks {
        out.push_str("\n\n");
        out.push_str(&format!("▸ {}", pos_title(&block.pos)));
        if let Some(joined) = join_zh(&block.zh) {
            out.push('\n');
            out.push_str(WORD_INDENT);
            out.push_str(&joined);
        }
        for (i, gloss) in block.en.iter().take(5).enumerate() {
            out.push('\n');
            out.push_str(WORD_INDENT);
            out.push_str(&format!("{}. {}", i + 1, gloss));
        }
    }
    out
}

/// Chinese glosses joined by a middot; soft cap keeps polysemous words readable.
fn join_zh(zh: &[String]) -> Option<String> {
    if zh.is_empty() {
        return None;
    }
    Some(zh.iter().take(8).cloned().collect::<Vec<_>>().join(" · "))
}

/// Title-case a part-of-speech name: noun -> Noun, proper noun -> Proper Noun.
fn pos_title(pos: &str) -> String {
    let raw = pos.trim();
    if raw.is_empty() {
        return "Note".to_string();
    }
    raw.split_whitespace()
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut s = first.to_uppercase().collect::<String>();
                    s.push_str(&chars.as_str().to_ascii_lowercase());
                    s
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}


#[derive(Debug, Deserialize)]
struct GoogleDictResponse {
    sentences: Vec<Sentence>,
}

#[derive(Debug, Deserialize)]
struct Sentence {
    trans: Option<String>,
}

// Google single-word payload:
//   dt=t  -> translation sentences
//   dt=bd -> dict: per-POS Chinese terms
//   dt=md -> definitions: per-POS English glosses
//   dt=rm -> source translit (src_translit) = the IPA for Latin headwords
#[derive(Debug, Deserialize)]
struct GoogleWordResponse {
    sentences: Option<Vec<GoogleSentence>>,
    #[serde(rename = "dict")]
    dict: Option<Vec<GoogleDictBlock>>,
    definitions: Option<Vec<GoogleDefBlock>>,
}

#[derive(Debug, Deserialize)]
struct GoogleSentence {
    src_translit: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GoogleDictBlock {
    pos: Option<String>,
    terms: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct GoogleDefBlock {
    pos: Option<String>,
    entry: Option<Vec<GoogleDefEntry>>,
}

#[derive(Debug, Deserialize)]
struct GoogleDefEntry {
    gloss: Option<String>,
}

#[derive(Debug, Serialize)]
struct DeepLXRequest {
    text: String,
    source_lang: String,
    target_lang: String,
}

#[derive(Debug, Deserialize)]
struct DeepLXResponse {
    code: i32,
    data: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BaiduResponse {
    error_code: Option<String>,
    trans_result: Option<Vec<BaiduTransResult>>,
}

#[derive(Debug, Deserialize)]
struct BaiduTransResult {
    dst: String,
}

// Detect if text contains Chinese characters
fn contains_chinese(text: &str) -> bool {
    text.chars().any(|c| {
        let code = c as u32;
        (0x4E00..=0x9FFF).contains(&code) // CJK Unified Ideographs
    })
}


/// True when the input is a single headword worth a dictionary lookup.
/// Trims surrounding punctuation and allows internal apostrophes/hyphens so
/// `run.`, `self-aware`, `don't` count as words but `a long sentence` does not.
fn is_single_word(text: &str) -> bool {
    if contains_chinese(text) {
        return false;
    }
    let trimmed = text.trim().trim_matches(|c: char| !c.is_alphabetic());
    if trimmed.is_empty() || trimmed.chars().count() > 24 {
        return false;
    }
    if trimmed.chars().any(|c| c.is_whitespace()) {
        return false;
    }
    trimmed.chars().all(|c| c.is_alphabetic() || c == '\'' || c == '-')
        && trimmed.chars().any(|c| c.is_alphabetic())
}

fn http_client() -> Result<reqwest::blocking::Client, Box<dyn Error>> {
    Ok(reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(5))
        .user_agent("translator-gtk/0.1")
        .build()?)
}

pub fn translate(text: &str, service: TranslationService) -> Result<Translated, Box<dyn Error>> {
    // Single Latin headword -> Google dictionary view (one request).
    if is_single_word(text) {
        query_word(text, service)
    } else if contains_chinese(text) {
        let text_en = match service {
            TranslationService::DeepLX => translate_deeplx_to_en(text),
            TranslationService::Google => translate_google_to_en(text),
            TranslationService::Baidu => translate_baidu_to_en(text),
        }?;
        Ok(Translated::plain_text(text_en))
    } else {
        let text_zh = match service {
            TranslationService::DeepLX => translate_deeplx(text),
            TranslationService::Google => translate_google(text),
            TranslationService::Baidu => translate_baidu(text),
        }?;
        Ok(Translated::plain_text(text_zh))
    }
}

fn query_word(word: &str, service: TranslationService) -> Result<Translated, Box<dyn Error>> {
    let headword = word
        .trim()
        .trim_matches(|c: char| !c.is_alphabetic())
        .to_string();

    let url = format!(
        "{}/translate_a/single?client=gtx&sl=auto&tl=zh-CN&dj=1&dt=t&dt=bd&dt=md&dt=rm&q={}",
        GOOGLE_MIRROR,
        urlencoding::encode(&headword)
    );

    let response: GoogleWordResponse = match http_client() {
        Ok(client) => match client.get(&url).header("Accept", "application/json").send() {
            Ok(resp) if resp.status().is_success() => match resp.json::<GoogleWordResponse>() {
                Ok(payload) => payload,
                Err(_) => return fallback_word_translation(word, service),
            },
            _ => return fallback_word_translation(word, service),
        },
        Err(_) => return fallback_word_translation(word, service),
    };

    // IPA comes from src_translit on the secondary sentence; strip wrapping slashes.
    let ipa = response
        .sentences
        .as_ref()
        .and_then(|items| items.iter().find_map(|s| s.src_translit.as_ref()))
        .map(|s| s.trim().trim_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .map(|s| format!("/{}/", s));

    // Merge dict (ZH terms) and definitions (EN glosses) into a per-POS view.
    let mut pos_order: Vec<String> = Vec::new();
    let mut zh_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut en_map: HashMap<String, Vec<String>> = HashMap::new();

    if let Some(blocks) = response.dict.as_ref() {
        for block in blocks {
            let pos = block.pos.clone().unwrap_or_default().trim().to_string();
            if pos.is_empty() {
                continue;
            }
            if !pos_order.iter().any(|p| p == &pos) {
                pos_order.push(pos.clone());
            }
            if let Some(terms) = block.terms.as_ref() {
                let entry = zh_map.entry(pos.clone()).or_default();
                for term in terms {
                    let term = term.trim();
                    if !term.is_empty() && !entry.iter().any(|x| x == term) {
                        entry.push(term.to_string());
                    }
                }
            }
        }
    }
    if let Some(blocks) = response.definitions.as_ref() {
        for block in blocks {
            let pos = block.pos.clone().unwrap_or_default().trim().to_string();
            if pos.is_empty() {
                continue;
            }
            if !pos_order.iter().any(|p| p == &pos) {
                pos_order.push(pos.clone());
            }
            if let Some(items) = block.entry.as_ref() {
                let entry = en_map.entry(pos.clone()).or_default();
                for item in items {
                    if let Some(g) = item.gloss.as_ref() {
                        let g = g.trim();
                        if !g.is_empty() {
                            entry.push(g.to_string());
                        }
                    }
                }
            }
        }
    }

    let blocks: Vec<WordBlock> = pos_order
        .iter()
        .map(|p| WordBlock {
            pos: p.clone(),
            zh: zh_map.remove(p).unwrap_or_default(),
            en: en_map.remove(p).unwrap_or_default(),
        })
        .filter(|b| !(b.zh.is_empty() && b.en.is_empty()))
        .collect();

    // Nothing dictionary-shaped came back: fall back to plain translation.
    if blocks.is_empty() {
        return fallback_word_translation(word, service);
    }

    Ok(Translated::card(&WordCard {
        headword,
        ipa,
        blocks,
    }))
}

/// Dictionary view unavailable (network, non-2xx, empty POS blocks): fall back
/// to a plain translation using the currently selected service so the user gets
/// a result instead of a hard Failed.
fn fallback_word_translation(
    word: &str,
    service: TranslationService,
) -> Result<Translated, Box<dyn Error>> {
    let text = match service {
        TranslationService::DeepLX => translate_deeplx(word),
        TranslationService::Google => translate_google(word),
        TranslationService::Baidu => translate_baidu(word),
    }?;
    Ok(Translated::plain_text(text))
}

fn translate_deeplx(text: &str) -> Result<String, Box<dyn Error>> {
    let request = DeepLXRequest {
        text: text.to_string(),
        source_lang: "auto".to_string(),
        target_lang: "zh".to_string(),
    };

    let client = http_client()?;
    let response: DeepLXResponse = client
        .post(DEEPLX_URL)
        .json(&request)
        .send()?
        .json()?;

    if response.code == 200 {
        response.data.ok_or_else(|| "No translation data".into())
    } else {
        Err("DeepLX translation failed".into())
    }
}

fn translate_deeplx_to_en(text: &str) -> Result<String, Box<dyn Error>> {
    let request = DeepLXRequest {
        text: text.to_string(),
        source_lang: "zh".to_string(),
        target_lang: "en".to_string(),
    };

    let client = http_client()?;
    let response: DeepLXResponse = client
        .post(DEEPLX_URL)
        .json(&request)
        .send()?
        .json()?;

    if response.code == 200 {
        response.data.ok_or_else(|| "No translation data".into())
    } else {
        Err("DeepLX translation failed".into())
    }
}

fn translate_google(text: &str) -> Result<String, Box<dyn Error>> {
    let encoded = urlencoding::encode(text);
    let url = format!(
        "{}/translate_a/single?client=gtx&sl=auto&tl=zh-CN&dj=1&dt=t&q={}",
        GOOGLE_MIRROR, encoded
    );

    let client = http_client()?;
    let response: GoogleDictResponse = client.get(&url).send()?.json()?;

    let combined = response
        .sentences
        .iter()
        .filter_map(|s| s.trans.as_deref())
        .collect::<Vec<&str>>()
        .join("");
    if !combined.is_empty() {
        return Ok(combined);
    }

    Err("Google translation failed".into())
}

fn translate_google_to_en(text: &str) -> Result<String, Box<dyn Error>> {
    let encoded = urlencoding::encode(text);
    let url = format!(
        "{}/translate_a/single?client=gtx&sl=zh-CN&tl=en&dj=1&dt=t&q={}",
        GOOGLE_MIRROR, encoded
    );

    let client = http_client()?;
    let response: GoogleDictResponse = client.get(&url).send()?.json()?;

    let combined = response
        .sentences
        .iter()
        .filter_map(|s| s.trans.as_deref())
        .collect::<Vec<&str>>()
        .join("");
    if !combined.is_empty() {
        return Ok(combined);
    }

    Err("Google translation failed".into())
}

fn translate_baidu(text: &str) -> Result<String, Box<dyn Error>> {
    let salt = rand::random::<u32>().to_string();
    let sign_str = format!("{}{}{}{}", BAIDU_APPID, text, salt, BAIDU_SECRET);
    let sign = format!("{:x}", md5::compute(sign_str.as_bytes()));

    let url = format!(
        "https://fanyi-api.baidu.com/api/trans/vip/translate?q={}&from=auto&to=zh&appid={}&salt={}&sign={}",
        urlencoding::encode(text),
        BAIDU_APPID,
        salt,
        sign
    );

    let client = http_client()?;
    let response: BaiduResponse = client.get(&url).send()?.json()?;

    if response.error_code.is_none() {
        if let Some(results) = response.trans_result {
            if let Some(first) = results.first() {
                return Ok(first.dst.clone());
            }
        }
    }

    Err("Baidu translation failed".into())
}

fn translate_baidu_to_en(text: &str) -> Result<String, Box<dyn Error>> {
    let salt = rand::random::<u32>().to_string();
    let sign_str = format!("{}{}{}{}", BAIDU_APPID, text, salt, BAIDU_SECRET);
    let sign = format!("{:x}", md5::compute(sign_str.as_bytes()));

    let url = format!(
        "https://fanyi-api.baidu.com/api/trans/vip/translate?q={}&from=zh&to=en&appid={}&salt={}&sign={}",
        urlencoding::encode(text),
        BAIDU_APPID,
        salt,
        sign
    );

    let client = http_client()?;
    let response: BaiduResponse = client.get(&url).send()?.json()?;

    if response.error_code.is_none() {
        if let Some(results) = response.trans_result {
            if let Some(first) = results.first() {
                return Ok(first.dst.clone());
            }
        }
    }

    Err("Baidu translation failed".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_word_accepts_plain_and_punctuated_headwords() {
        assert!(is_single_word("run"));
        assert!(is_single_word("run."));
        assert!(is_single_word("  width!  "));
        assert!(is_single_word("self-aware"));
        assert!(is_single_word("don't"));
        assert!(is_single_word("established"));
    }

    #[test]
    fn single_word_rejects_phrases_and_chinese() {
        assert!(!is_single_word("a long sentence"));
        assert!(!is_single_word("established, meanwhile"));
        assert!(!is_single_word(""));
        assert!(!is_single_word("..."));
        assert!(!is_single_word("已经"));
        assert!(!is_single_word("Meanwhile, from the Hamiltonian nature."));
    }
}
