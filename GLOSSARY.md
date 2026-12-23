# glossa

A minimal, zero-config floating desktop translator for instant English–Chinese lookup and prose translation without background daemons or preferences dialogs.

## Language

**Headword**:
A single English word (ASCII letters with optional internal apostrophes or hyphens, trimmed of surrounding punctuation) that qualifies for a **Word Lookup**.
_Avoid_: single word, token, query word

**Word Lookup**:
Dictionary retrieval for a **Headword** that produces a **Word Card** independently of **Text Translation**.
_Avoid_: dict translate, word translation

**Word Card**:
A structured dictionary entry presenting a **Headword**, pronunciation, and part-of-speech glosses in both Chinese and English for vocabulary learning.
_Avoid_: dict card, definition box

**Text Translation**:
Prose translation executed by the **Fallback Chain** for sentences, paragraphs, Chinese input, non-English foreign words, or any **Headword** whose **Word Lookup** does not yield a **Word Card**.
_Avoid_: sentence translate, plain translate

**Translation Engine**:
A built-in, zero-key remote translator (`Index` or `Edge`) used for **Text Translation**.
_Avoid_: provider, service, profile, adapter

**Fallback Chain**:
The automatic priority order (`Index` first, then `Edge`) that routes **Text Translation** and places a failing **Translation Engine** into a temporary cooldown without user intervention.
_Avoid_: load balancer, pool, circuit breaker

**Clipboard Watch**:
Live monitoring of desktop clipboard updates that runs only while the floating window is open.
_Avoid_: background daemon, polling loop

**One-Shot Trigger**:
A direct invocation that translates supplied text, a selection, or a clipboard snapshot in a single step and focuses the floating window.
_Avoid_: CLI mode, quick translate

**App State**:
Automatically persisted visual preferences (window dimensions and result font size) adjusted through direct window interaction rather than a configuration file.
_Avoid_: config, settings, preferences file
