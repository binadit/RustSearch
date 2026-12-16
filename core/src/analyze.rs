//! Inspect terms produced by the same tokenizer registry used for indexing.
use super::{Error, FieldType, Index, Result, mapping::MAX_KEYWORD_BYTES};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};
use tantivy::schema::{IndexRecordOption, TextFieldIndexing, TextOptions};
use tantivy::tokenizer::{
    AsciiFoldingFilter, Language, LowerCaser, RemoveLongFilter, SimpleTokenizer, Stemmer,
    TextAnalyzer, TokenizerManager,
};

pub const FOLD_NAME: &str = "rs_fold_v1";
pub const NL_NAME: &str = "rs_nl_stem_v1";
pub const EN_NAME: &str = "rs_en_stem_v1";

// Each versioned tokenizer has its own downgrade guard, present once per index.
pub(super) const PROFILES: [(FieldType, &str, &str); 3] = [
    (FieldType::FoldedText, FOLD_NAME, "_rs_fold_v1"),
    (FieldType::DutchText, NL_NAME, "_rs_nl_stem_v1"),
    (FieldType::EnglishText, EN_NAME, "_rs_en_stem_v1"),
];

pub(super) fn options(name: &str) -> TextOptions {
    TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(name)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    )
}

pub(super) fn register(manager: &TokenizerManager) {
    // All profiles preserve the same token positions for mixed-field queries.
    let base = || {
        TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(RemoveLongFilter::limit(40))
            .filter(LowerCaser)
    };
    manager.register(FOLD_NAME, base().filter(AsciiFoldingFilter).build());
    for (name, language) in [(NL_NAME, Language::Dutch), (EN_NAME, Language::English)] {
        manager.register(name, base().filter(Stemmer::new(language)).build());
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Analyzer<'a> {
    Field(&'a str),
    /// Request-local compound analysis. Never register the caller's dictionary.
    Dictionary {
        words: &'a [&'a str],
        lowercase: bool,
    },
    /// One explicit replacement per source term, only for this request.
    Synonym {
        rules: &'a [&'a str],
        lowercase: bool,
    },
    Standard,
    FoldV1,
    DutchV1,
    EnglishV1,
    Keyword,
}

#[derive(Debug, Serialize)]
pub struct Analysis {
    pub tokens: Vec<Token>,
}

#[derive(Debug, Serialize)]
pub struct Token {
    pub token: String,
    /// Offsets refer to the original input in UTF-16 code units.
    pub start_offset: usize,
    pub end_offset: usize,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub position: usize,
}

impl Index {
    pub fn analyze(&self, analyzer: Analyzer<'_>, text: &str) -> Result<Analysis> {
        analyzer.run(Some(self), text)
    }
}

/// Run a built-in analyzer without opening an index. Fields require an index.
pub fn global(analyzer: Analyzer<'_>, text: &str) -> Result<Analysis> {
    analyzer.run(None, text)
}

impl Analyzer<'_> {
    fn run(self, index: Option<&Index>, text: &str) -> Result<Analysis> {
        if text.len() > 16 * 1024 {
            return Err(Error::Invalid("analysis text exceeds 16 KiB".into()));
        }
        enum Filter<'a> {
            Dictionary(HashSet<&'a str>),
            Synonym(HashMap<&'a str, &'a str>),
        }
        let mut filter = None;
        let (mut tokenizer, keyword) = match self {
            Analyzer::Dictionary { words, lowercase } => {
                filter = Some((Filter::Dictionary(word_set(words)?), lowercase));
                (
                    TextAnalyzer::builder(SimpleTokenizer::default()).build(),
                    false,
                )
            }
            Analyzer::Synonym { rules, lowercase } => {
                filter = Some((Filter::Synonym(synonym_map(rules)?), lowercase));
                (
                    TextAnalyzer::builder(SimpleTokenizer::default()).build(),
                    false,
                )
            }
            Analyzer::Field(name) => {
                let index =
                    index.ok_or_else(|| Error::Invalid("field requires an index".into()))?;
                let (field, kind) = index.field(name)?;
                if !kind.is_text() && kind != FieldType::Keyword {
                    return Err(Error::Invalid(
                        "analysis requires a text or keyword field".into(),
                    ));
                }
                // The virtual keyword is omitted for large text values during indexing.
                if text.len() > MAX_KEYWORD_BYTES
                    && name.strip_suffix(".keyword").is_some_and(|parent| {
                        index.types.get(parent).is_some_and(|kind| kind.is_text())
                    })
                {
                    return Ok(Analysis { tokens: Vec::new() });
                }
                (
                    index.engine.tokenizer_for_field(field)?,
                    kind == FieldType::Keyword,
                )
            }
            named => {
                static DEFAULTS: LazyLock<TokenizerManager> = LazyLock::new(|| {
                    let manager = TokenizerManager::default();
                    register(&manager);
                    manager
                });
                let keyword = matches!(named, Analyzer::Keyword);
                let name = match named {
                    Analyzer::Standard => "default",
                    Analyzer::Keyword => "raw",
                    Analyzer::FoldV1 => FOLD_NAME,
                    Analyzer::DutchV1 => NL_NAME,
                    Analyzer::EnglishV1 => EN_NAME,
                    Analyzer::Field(_) | Analyzer::Dictionary { .. } | Analyzer::Synonym { .. } => {
                        return Err(Error::Corrupt);
                    }
                };
                (DEFAULTS.get(name).ok_or(Error::Corrupt)?, keyword)
            }
        };
        if keyword && text.len() > MAX_KEYWORD_BYTES {
            return Err(Error::Invalid("keyword exceeds 8192 UTF-8 bytes".into()));
        }
        let mut tokens = Vec::new();
        let mut stream = tokenizer.token_stream(text);
        // Consume gaps and spans once. Lowercasing may change the encoded
        // length of the token, so offsets must always use the source slice.
        let (mut byte, mut offset) = (0, 0);
        while stream.advance() {
            if tokens.len() >= 4096 {
                return Err(Error::Invalid("analysis exceeds 4096 tokens".into()));
            }
            let term = stream.token();
            let gap = text.get(byte..term.offset_from).ok_or(Error::Corrupt)?;
            let original = text
                .get(term.offset_from..term.offset_to)
                .ok_or(Error::Corrupt)?;
            let start_offset = offset + gap.encode_utf16().count();
            let end_offset = start_offset + original.encode_utf16().count();
            let mut token = Token {
                token: term.text.clone(),
                start_offset,
                end_offset,
                kind: if keyword {
                    "word"
                } else if original.chars().all(char::is_numeric) {
                    "<NUM>"
                } else {
                    "<ALPHANUM>"
                },
                position: term.position,
            };
            if let Some((filter, lowercase)) = &filter {
                if token.end_offset - token.start_offset > 255 {
                    return Err(Error::Invalid(
                        "analysis token exceeds 255 UTF-16 units".into(),
                    ));
                }
                if *lowercase {
                    // Simple lowercase mapping, one code point per input point.
                    token.token = token
                        .token
                        .chars()
                        .map(|ch| ch.to_lowercase().next().unwrap_or(ch))
                        .collect();
                }
                match filter {
                    Filter::Dictionary(words) => expand(token, words, &mut tokens)?,
                    Filter::Synonym(map) => {
                        if let Some(&replacement) = map.get(token.token.as_str()) {
                            token.token.clear();
                            token.token.push_str(replacement);
                            token.kind = "SYNONYM";
                        }
                        tokens.push(token);
                    }
                }
            } else {
                tokens.push(token);
            }
            byte = term.offset_to;
            offset = end_offset;
        }
        Ok(Analysis { tokens })
    }
}

fn word_set<'a>(words: &[&'a str]) -> Result<HashSet<&'a str>> {
    if !(1..=256).contains(&words.len())
        || words.iter().any(|word| {
            word.len() > 45
                || !(2..=15).contains(&word.encode_utf16().count())
                || !word.chars().all(char::is_alphanumeric)
        })
        || words.iter().map(|word| word.len()).sum::<usize>() > 8192
    {
        return Err(Error::Invalid(
            "expected 1 to 256 alphanumeric words, each 2 to 15 UTF-16 units, at most 8 KiB total"
                .into(),
        ));
    }
    Ok(words.iter().copied().collect())
}

fn expand(original: Token, words: &HashSet<&str>, tokens: &mut Vec<Token>) -> Result<()> {
    let text = &original.token;
    if text.encode_utf16().count() < 5 {
        tokens.push(original);
        return Ok(());
    }
    tokens.push(Token {
        token: text.clone(),
        ..original
    });
    // Test at most 15 code points per start, regardless of dictionary size.
    // Keep the entire parent's token span for each same-position match.
    for (start, _) in text.char_indices() {
        let mut units = 0;
        for (byte, ch) in text[start..].char_indices() {
            units += ch.len_utf16();
            if units > 15 {
                break;
            }
            let part = &text[start..start + byte + ch.len_utf8()];
            if units >= 2 && words.contains(part) {
                if tokens.len() >= 4096 {
                    return Err(Error::Invalid("analysis exceeds 4096 tokens".into()));
                }
                tokens.push(Token {
                    token: part.to_owned(),
                    ..original
                });
            }
        }
    }
    Ok(())
}

fn synonym_map<'a>(rules: &[&'a str]) -> Result<HashMap<&'a str, &'a str>> {
    if !(1..=128).contains(&rules.len()) {
        return Err(Error::Invalid(
            "expected 1 to 128 inline synonym rules".into(),
        ));
    }
    let valid = |word: &str| {
        (1..=32).contains(&word.len())
            && word
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    };
    let mut map = HashMap::with_capacity(rules.len());
    for rule in rules {
        let invalid =
            || Error::Invalid("expected unique single-term rules like pc => computer".into());
        if rule.len() > 68 {
            return Err(invalid());
        }
        let (source, target) = rule.split_once("=>").ok_or_else(invalid)?;
        let source = source.strip_suffix(' ').unwrap_or(source);
        let target = target.strip_prefix(' ').unwrap_or(target);
        if !valid(source) || !valid(target) || map.insert(source, target).is_some() {
            return Err(invalid());
        }
    }
    Ok(map)
}
