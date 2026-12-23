//! Structured **Word Card** domain model and plain-text renderer.

/// Visual indentation for definition lines within a **Word Card**.
pub const WORD_INDENT: &str = "  ";
/// Maximum Chinese glosses joined on one line per part of speech.
pub const MAX_ZH_GLOSSES: usize = 8;
/// Maximum English definitions shown per part of speech.
pub const MAX_EN_GLOSSES: usize = 5;

/// One part-of-speech block inside a **Word Card**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordBlock {
    pub pos: String,
    pub zh: Vec<String>,
    pub en: Vec<String>,
}

/// Structured dictionary entry for a single English **Headword**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordCard {
    pub headword: String,
    pub ipa: Option<String>,
    pub blocks: Vec<WordBlock>,
}

impl WordCard {
    /// Renders the **Word Card** into clean plain text suitable for clipboard copy.
    pub fn render_plain(&self) -> String {
        let mut out = self.headword.clone();
        if let Some(ipa) = &self.ipa {
            out.push_str("  ");
            out.push_str(ipa);
        }
        for block in &self.blocks {
            out.push_str("\n\n");
            out.push_str(&format!("▸ {}", pos_title(&block.pos)));
            if let Some(joined) = join_zh(&block.zh) {
                out.push('\n');
                out.push_str(WORD_INDENT);
                out.push_str(&joined);
            }
            for (idx, gloss) in block.en.iter().take(MAX_EN_GLOSSES).enumerate() {
                out.push('\n');
                out.push_str(WORD_INDENT);
                out.push_str(&format!("{}. {}", idx + 1, gloss));
            }
        }
        out
    }
}

/// Joins Chinese glosses with a middot, capping polysemous words for readability.
pub fn join_zh(zh: &[String]) -> Option<String> {
    if zh.is_empty() {
        return None;
    }
    Some(
        zh.iter()
            .take(MAX_ZH_GLOSSES)
            .cloned()
            .collect::<Vec<_>>()
            .join(" · "),
    )
}

/// Normalizes raw part-of-speech abbreviations/labels into clean display titles.
pub fn pos_title(pos: &str) -> String {
    let raw = pos.trim().trim_end_matches('.');
    if raw.is_empty() {
        return "Note".to_string();
    }
    match raw.to_ascii_lowercase().as_str() {
        "n" | "noun" => "Noun".to_string(),
        "v" | "vt" | "vi" | "verb" => "Verb".to_string(),
        "adj" | "a" | "adjective" => "Adjective".to_string(),
        "adv" | "adverb" => "Adverb".to_string(),
        "prep" | "preposition" => "Preposition".to_string(),
        "conj" | "conjunction" => "Conjunction".to_string(),
        "pron" | "pronoun" => "Pronoun".to_string(),
        "int" | "interj" | "interjection" => "Interjection".to_string(),
        "art" | "article" => "Article".to_string(),
        "num" | "numeral" => "Numeral".to_string(),
        "aux" => "Auxiliary".to_string(),
        "abbr" => "Abbreviation".to_string(),
        _ => raw
            .split_whitespace()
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
            .join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_common_pos_abbreviations() {
        assert_eq!(pos_title("v."), "Verb");
        assert_eq!(pos_title("n."), "Noun");
        assert_eq!(pos_title("adj."), "Adjective");
        assert_eq!(pos_title("proper noun"), "Proper Noun");
        assert_eq!(pos_title("  "), "Note");
    }

    #[test]
    fn renders_plain_word_card_with_ipa_and_blocks() {
        let card = WordCard {
            headword: "conserve".into(),
            ipa: Some("/kənˈsɜːrv/".into()),
            blocks: vec![WordBlock {
                pos: "v.".into(),
                zh: vec!["保护".into(), "保存".into()],
                en: vec!["protect from harm".into()],
            }],
        };
        let rendered = card.render_plain();
        assert_eq!(
            rendered,
            "conserve  /kənˈsɜːrv/\n\n▸ Verb\n  保护 · 保存\n  1. protect from harm"
        );
    }
}
