# Index-primary / Edge-fallback routing and English-only Word Cards

**Text Translation** routes through a fixed two-engine **Fallback Chain**: Bilibili `Index-Translate-35B-A3B` (`enable_thinking: false`, `temperature: 0.0`, non-streaming) first for superior translation quality, with Microsoft Edge (`edge.microsoft.com/translate/translatetext`) as automatic fallback under a 60-second in-memory cooldown on failure or timeout. **Word Lookup** (`Youdao Dict JSON` + `Free Dictionary API` under a 2-second concurrent budget, with a ~128-entry success-only LRU cache) is scoped exclusively to English **Headwords**, while Chinese words and non-English foreign text route directly to **Text Translation** (auto-translating non-Chinese languages to Simplified Chinese and Chinese to English).

## Considered Options

- **Google Translate / Baidu / DeepLX / multi-scraper pools**: Rejected because `translate.googleapis.com` hits anti-bot interception behind common proxies, third-party personal mirrors are unreliable, and Baidu/DeepLX require user credentials or brittle scrapers.
- **SSE streaming for `Index-Translate-35B-A3B`**: Rejected because live benchmarks showed non-streaming responses return cleanly in ~1.1–3.2s (faster total completion than streaming's ~3.8s), match `Edge`'s uniform whole-result presentation, and keep failure fallback free of half-rendered states.
- **Multi-language Word Cards (French, German, Japanese, Korean) or Chinese Word Cards**: Rejected because Free Dictionary API returns 404 for non-English languages and Youdao lacks uniform schemas or native-language glosses across languages; Chinese native users do not need Chinese learning cards and benefit more from direct English translation for one-click copy.

## Consequences

- **Headword** detection restricts dictionary lookup to ASCII English words (with optional internal `'` or `-`), so accented or non-Latin foreign words bypass dictionary lookup without wasted requests.
- Language direction checks exclude Japanese kana before testing CJK ideographs so Japanese text containing kanji translates to Simplified Chinese instead of English.
