//! UI-agnostic **Text Translation** and **Word Lookup** orchestration.

pub mod card;
pub mod dict;
mod edge;
mod index;

use card::WordCard;
use dict::{WordCache, WORD_CACHE_CAPACITY};
use reqwest::Client;
use std::collections::HashMap;
use std::fmt;
use std::time::{Duration, Instant};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DICT_BUDGET: Duration = Duration::from_secs(2);
const FALLBACK_COOLDOWN: Duration = Duration::from_secs(300);
const MAX_IDLE_PER_HOST: usize = 2;

/// Built-in zero-key **Translation Engine**.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TranslationEngine {
    Index,
    Edge,
}

impl TranslationEngine {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Index => "Index",
            Self::Edge => "Edge",
        }
    }
}

/// Target translation direction derived from input script detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    ToEnglish,
    ToSimplifiedChinese,
}

/// Domain result rendered by any UI shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranslationOutput {
    WordCard(WordCard),
    Text(String),
}

impl TranslationOutput {
    /// Unformatted plain text used for clipboard copy and echo suppression.
    pub fn plain_text(&self) -> String {
        match self {
            Self::WordCard(card) => card.render_plain(),
            Self::Text(text) => text.clone(),
        }
    }
}

/// Provenance surfaced in the UI status-dot tooltip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultSource {
    Dictionary,
    Engine {
        engine: TranslationEngine,
        fell_back_from: Option<TranslationEngine>,
    },
}

impl ResultSource {
    pub fn status_label(self) -> String {
        match self {
            Self::Dictionary => "Dictionary (Youdao + FreeDict)".to_owned(),
            Self::Engine {
                engine,
                fell_back_from: Some(primary),
            } => format!(
                "Fallback: {} -> {}",
                primary.display_name(),
                engine.display_name()
            ),
            Self::Engine {
                engine,
                fell_back_from: None,
            } => format!("Engine: {}", engine.display_name()),
        }
    }
}

/// Complete outcome of a translation or dictionary lookup request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationResult {
    pub output: TranslationOutput,
    pub source: ResultSource,
}

/// Structured translation failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranslateError {
    EmptyInput,
    ClientInit(String),
    Network(String),
    HttpStatus { engine: &'static str, status: u16 },
    Parse(String),
    EmptyResponse(&'static str),
    AllEnginesFailed(String),
}

impl fmt::Display for TranslateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => write!(f, "empty input"),
            Self::ClientInit(msg) => write!(f, "HTTP client init failed: {msg}"),
            Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::HttpStatus { engine, status } => write!(f, "{engine} returned HTTP {status}"),
            Self::Parse(msg) => write!(f, "invalid response: {msg}"),
            Self::EmptyResponse(engine) => write!(f, "{engine} returned an empty translation"),
            Self::AllEnginesFailed(detail) => {
                write!(f, "all translation engines failed ({detail})")
            }
        }
    }
}

impl std::error::Error for TranslateError {}

/// Lightweight in-memory **Fallback Chain** with per-engine cooldown
/// (Circuit Breaker) in fixed priority order: `Index` first, then `Edge`.
#[derive(Debug, Clone)]
pub struct FallbackChain {
    priority: [TranslationEngine; 2],
    cooldown_duration: Duration,
    cooldown_until: HashMap<TranslationEngine, Instant>,
}

impl FallbackChain {
    pub fn new(cooldown_duration: Duration) -> Self {
        Self {
            priority: [TranslationEngine::Index, TranslationEngine::Edge],
            cooldown_duration,
            cooldown_until: HashMap::new(),
        }
    }

    /// Returns candidate engines to try at `now`.
    ///
    /// Engines outside cooldown are returned first in priority order. If every
    /// engine is currently cooled down, the full priority list is still returned
    /// so the user is never permanently locked out.
    pub fn candidates(&mut self, now: Instant) -> Vec<TranslationEngine> {
        self.cooldown_until.retain(|_, until| *until > now);
        let ready: Vec<TranslationEngine> = self
            .priority
            .into_iter()
            .filter(|engine| !self.cooldown_until.contains_key(engine))
            .collect();
        if ready.is_empty() {
            self.priority.to_vec()
        } else {
            ready
        }
    }

    /// Places `engine` into cooldown starting at `now`.
    pub fn mark_failed(&mut self, engine: TranslationEngine, now: Instant) {
        self.cooldown_until
            .insert(engine, now + self.cooldown_duration);
    }

    /// Clears any active cooldown after a successful response.
    pub fn mark_succeeded(&mut self, engine: TranslationEngine) {
        self.cooldown_until.remove(&engine);
    }
}

/// Detects whether text should translate to English or Simplified Chinese.
///
/// Japanese kana is checked before CJK ideographs so Japanese text containing
/// kanji translates to Simplified Chinese instead of English.
pub fn detect_direction(text: &str) -> Direction {
    let has_kana = text.chars().any(|c| matches!(c as u32, 0x3040..=0x30FF));
    if has_kana {
        return Direction::ToSimplifiedChinese;
    }
    let has_cjk = text
        .chars()
        .any(|c| (0x4E00..=0x9FFF).contains(&(c as u32)));
    if has_cjk {
        Direction::ToEnglish
    } else {
        Direction::ToSimplifiedChinese
    }
}

/// Extracts a single English **Headword** eligible for **Word Lookup**.
///
/// Restricted strictly to ASCII English letters (with optional single internal `'` or `-`)
/// so accented (including decomposed combining marks) or non-Latin foreign words bypass
/// dictionary lookup and route directly to **Text Translation**.
pub fn extract_headword(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Strip outer sentence/quote delimiters without stripping `-` (so CLI flags
    // like `-dash` or `--help` are rejected) and without stripping Unicode
    // combining marks (so decomposed `e\u{0301}` is not coerced into `e`).
    let is_outer_delimiter = |c: char| {
        matches!(
            c,
            '.' | ','
                | ';'
                | ':'
                | '!'
                | '?'
                | '"'
                | '\''
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '‘'
                | '’'
                | '“'
                | '”'
                | '«'
                | '»'
                | '—'
                | '–'
        )
    };
    let candidate = trimmed.trim_matches(is_outer_delimiter);
    if candidate.is_empty() || candidate.len() > 24 {
        return None;
    }
    if candidate.starts_with(['\'', '-']) || candidate.ends_with(['\'', '-']) {
        return None;
    }
    let mut prev_punct = false;
    let mut has_letter = false;
    for c in candidate.chars() {
        if c.is_ascii_alphabetic() {
            has_letter = true;
            prev_punct = false;
        } else if c == '\'' || c == '-' {
            if prev_punct {
                return None;
            }
            prev_punct = true;
        } else {
            return None;
        }
    }
    has_letter.then(|| candidate.to_owned())
}

/// Single-owner async translation service owning the pooled `rustls` HTTP client,
/// **Fallback Chain**, and positive-only **Word Card** LRU cache.
pub struct Translator {
    client: Client,
    fallback: FallbackChain,
    word_cache: WordCache,
}

impl Translator {
    pub fn new() -> Result<Self, TranslateError> {
        let client = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .pool_max_idle_per_host(MAX_IDLE_PER_HOST)
            .user_agent(concat!("glossa/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| TranslateError::ClientInit(err.to_string()))?;

        Ok(Self {
            client,
            fallback: FallbackChain::new(FALLBACK_COOLDOWN),
            word_cache: WordCache::new(WORD_CACHE_CAPACITY),
        })
    }

    /// Returns a cached English **Word Card** immediately without network I/O.
    pub fn cached_word(&mut self, text: &str) -> Option<TranslationResult> {
        let headword = extract_headword(text.trim())?;
        // Preserve case in the cache key so `US` vs `us` and `Polish` vs `polish`
        // never collide on distinct dictionary entries.
        let card = self.word_cache.get(&headword)?;
        crate::debug_log!("word cache hit: {headword}");
        Some(TranslationResult {
            output: TranslationOutput::WordCard(card),
            source: ResultSource::Dictionary,
        })
    }

    /// Translates `text`, routing ASCII English **Headwords** through **Word Lookup**
    /// first and transparently falling back to **Text Translation** on miss/timeout.
    ///
    /// Cancellation-safe: dropping the returned future cancels any in-flight HTTP
    /// requests and discards staged cooldown updates so superseded jobs never
    /// poison the **Fallback Chain**.
    pub async fn translate(&mut self, text: &str) -> Result<TranslationResult, TranslateError> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(TranslateError::EmptyInput);
        }

        if let Some(cached) = self.cached_word(trimmed) {
            return Ok(cached);
        }

        if let Some(headword) = extract_headword(trimmed) {
            if let Some(card) = dict::lookup_word(&self.client, &headword, DICT_BUDGET).await {
                self.word_cache.insert(headword, card.clone());
                return Ok(TranslationResult {
                    output: TranslationOutput::WordCard(card),
                    source: ResultSource::Dictionary,
                });
            }
            crate::debug_log!("word lookup missed for '{headword}', falling back to prose");
        }

        self.translate_prose(trimmed).await
    }

    async fn translate_prose(&mut self, text: &str) -> Result<TranslationResult, TranslateError> {
        let direction = detect_direction(text);
        let mut staged = self.fallback.clone();
        let candidates = staged.candidates(Instant::now());

        let primary = TranslationEngine::Index;
        let mut errors = Vec::new();

        for engine in candidates {
            let attempt = match engine {
                TranslationEngine::Index => index::translate(&self.client, text, direction).await,
                TranslationEngine::Edge => edge::translate(&self.client, text, direction).await,
            };
            match attempt {
                Ok(translated) => {
                    staged.mark_succeeded(engine);
                    self.fallback = staged;
                    let fell_back_from = (engine != primary).then_some(primary);
                    return Ok(TranslationResult {
                        output: TranslationOutput::Text(translated),
                        source: ResultSource::Engine {
                            engine,
                            fell_back_from,
                        },
                    });
                }
                Err(err) => {
                    crate::debug_log!("{} failed: {err}", engine.display_name());
                    staged.mark_failed(engine, Instant::now());
                    errors.push(err.to_string());
                }
            }
        }

        self.fallback = staged;
        Err(TranslateError::AllEnginesFailed(errors.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headword_accepts_ascii_english_and_rejects_foreign_or_phrases() {
        assert_eq!(extract_headword("conserve"), Some("conserve".into()));
        assert_eq!(extract_headword("  run. "), Some("run".into()));
        assert_eq!(extract_headword("'hello'"), Some("hello".into()));
        assert_eq!(extract_headword("‘hello’"), Some("hello".into()));
        assert_eq!(extract_headword("self-aware"), Some("self-aware".into()));
        assert_eq!(extract_headword("don't"), Some("don't".into()));

        assert_eq!(extract_headword("liberté"), None);
        assert_eq!(extract_headword("e\u{0301}"), None);
        assert_eq!(extract_headword("cafe\u{0301}"), None);
        assert_eq!(extract_headword("ありがとう"), None);
        assert_eq!(extract_headword("守恒"), None);
        assert_eq!(extract_headword("a long sentence"), None);
        assert_eq!(extract_headword("a--b"), None);
        assert_eq!(extract_headword("a''b"), None);
        assert_eq!(extract_headword("..."), None);
        assert_eq!(extract_headword("-dash"), None);
    }

    #[test]
    fn direction_distinguishes_chinese_from_japanese_and_english() {
        assert_eq!(detect_direction("能量守恒"), Direction::ToEnglish);
        assert_eq!(
            detect_direction("日本語のテキスト"),
            Direction::ToSimplifiedChinese
        );
        assert_eq!(
            detect_direction("Energy is conserved."),
            Direction::ToSimplifiedChinese
        );
        assert_eq!(detect_direction("liberté"), Direction::ToSimplifiedChinese);
    }

    #[test]
    fn fallback_chain_cools_down_failed_engine_and_recovers() {
        let mut chain = FallbackChain::new(Duration::from_secs(60));
        let t0 = Instant::now();

        assert_eq!(
            chain.candidates(t0),
            vec![TranslationEngine::Index, TranslationEngine::Edge]
        );

        chain.mark_failed(TranslationEngine::Index, t0);
        assert_eq!(
            chain.candidates(t0 + Duration::from_secs(10)),
            vec![TranslationEngine::Edge]
        );

        // If both fail, return full priority order so user is never locked out.
        chain.mark_failed(TranslationEngine::Edge, t0 + Duration::from_secs(10));
        assert_eq!(
            chain.candidates(t0 + Duration::from_secs(20)),
            vec![TranslationEngine::Index, TranslationEngine::Edge]
        );

        // Once 60s elapses, Index recovers automatically.
        assert_eq!(
            chain.candidates(t0 + Duration::from_secs(61)),
            vec![TranslationEngine::Index]
        );
    }

    #[test]
    fn translator_client_initializes_with_system_proxy_and_rustls() {
        assert!(Translator::new().is_ok());
    }

    #[test]
    #[ignore = "hits live network endpoints"]
    fn live_translation_and_dictionary_smoke_test() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let mut translator = Translator::new().expect("client init");

            let word = translator.translate("conserve").await.expect("word lookup");
            assert!(matches!(word.output, TranslationOutput::WordCard(_)));

            let prose_zh = translator
                .translate("Energy is strictly conserved.")
                .await
                .expect("en->zh prose");
            assert!(matches!(prose_zh.output, TranslationOutput::Text(_)));

            let prose_en = translator
                .translate("极简浮窗翻译器。")
                .await
                .expect("zh->en prose");
            assert!(matches!(prose_en.output, TranslationOutput::Text(_)));
        });
    }
}
