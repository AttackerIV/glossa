# glossa

A zero-config floating desktop translator for English and Chinese word lookup and prose translation.

## Language

**Headword**:
A single ASCII English word that qualifies for a **Word Lookup**. It may contain single internal apostrophes or hyphens, has outer sentence delimiters removed, and excludes combining marks and non-ASCII letters.
_Avoid_: single word, token, query word

**Word Lookup**:
Dictionary retrieval for a **Headword** that produces a **Word Card** independently of **Text Translation**.
_Avoid_: dict translate, word translation

**Word Card**:
A structured dictionary entry showing a **Headword**, optional pronunciation, and part-of-speech blocks with Chinese primary glosses and English definitions.
_Avoid_: dict card, definition box

**Text Translation**:
Prose translation executed by the **Fallback Chain** for sentences, paragraphs, Chinese input, non-English foreign words, or any **Headword** whose **Word Lookup** does not return a **Word Card**.
_Avoid_: sentence translate, plain translate

**Translation Engine**:
A built-in, zero-key remote translator (`Index` or `Edge`) used for **Text Translation**.
_Avoid_: provider, service, profile, adapter

**Fallback Chain**:
The fixed priority order (`Index` first, then `Edge`) that routes **Text Translation** and places a failing **Translation Engine** into a 60-second in-memory cooldown.
_Avoid_: load balancer, pool, circuit breaker

**Clipboard Watch**:
Live monitoring of desktop clipboard updates that runs only while the floating window is open and ignores pre-existing clipboard contents on a plain launch.
_Avoid_: background daemon, polling loop

**One-Shot Trigger**:
A direct CLI invocation (`--from-primary`, `--from-clipboard`, or `--text`) that translates supplied text, a selection, or a clipboard snapshot in one step and focuses the floating window.
_Avoid_: CLI mode, quick translate

**App State**:
Automatically persisted visual preferences (window width, window height, and result font size) stored in `$XDG_STATE_HOME/glossa/state.toml` rather than a user-edited configuration file.
_Avoid_: config, settings, preferences file
