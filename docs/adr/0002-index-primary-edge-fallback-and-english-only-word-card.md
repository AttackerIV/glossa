# Index-primary fallback routing and English-only word cards

**Text Translation** uses a fixed two-engine **Fallback Chain**. Bilibili `Index-Translate-9B` (`enable_thinking: false`, `temperature: 0.0`, `stream: false`) runs first under a length-scaled timeout (`2.5s` to `12s`) for higher prose quality. Microsoft Edge (`edge.microsoft.com/translate/translatetext`) runs as automatic fallback under a 5-minute in-memory cooldown when `Index` fails or times out.

**Word Lookup** queries Youdao Dict JSON and Free Dictionary API concurrently within a 2-second budget and caches up to 128 successful **Word Cards** in memory by exact case. Word cards apply only to English **Headwords**. Chinese words and non-English text route directly to **Text Translation**.

## Considered options

- **Google Translate, Baidu, DeepLX, and multi-scraper pools.** Rejected because `translate.googleapis.com` hits anti-bot interception behind common proxies, personal third-party proxies are unreliable, and Baidu or DeepLX require user credentials or brittle scrapers.
- **SSE streaming for `Index-Translate-9B`.** Rejected because live measurements showed non-streaming responses complete faster overall than streaming, match the whole-result rendering of `Edge`, and avoid half-rendered fallback states.
- **Multi-language or Chinese word cards.** Rejected because Free Dictionary API returns HTTP 404 for non-English languages and Youdao schemas vary across languages. Native Chinese readers do not need Chinese learning cards and benefit more from direct English output ready for one-click copy.

## Consequences

- **Headword** extraction accepts only ASCII English letters with optional single internal apostrophes or hyphens and rejects Unicode combining marks. Non-English words bypass dictionary lookup without wasted requests.
- The **Word Card** cache preserves letter case in its keys so capitalized entries such as `US` and `Polish` do not overwrite lowercase entries such as `us` and `polish`.
- Language direction detection checks for Japanese kana before CJK ideographs so Japanese text containing kanji translates to Simplified Chinese instead of English.
