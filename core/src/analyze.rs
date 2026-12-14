//! Inspect terms produced by the same tokenizer registry used for indexing.
use super::{Error, FieldType, Index, Result, mapping::MAX_KEYWORD_BYTES};
use serde::Serialize;
use std::sync::LazyLock;
use tantivy::schema::{IndexRecordOption, TextFieldIndexing, TextOptions};
use tantivy::tokenizer::{
    AsciiFoldingFilter, LowerCaser, RemoveLongFilter, SimpleTokenizer, TextAnalyzer,
    TokenizerManager,
};

pub const FOLD_NAME: &str = "rs_fold_v1";
pub(super) const MARKER: &str = "_rs_fold_v1";

pub(super) fn fold_options() -> TextOptions {
    TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(FOLD_NAME)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    )
}

pub(super) fn register(manager: &TokenizerManager) {
    manager.register(
        FOLD_NAME,
        TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(RemoveLongFilter::limit(40))
            .filter(LowerCaser)
            .filter(AsciiFoldingFilter)
            .build(),
    );
}

#[derive(Debug, Clone, Copy)]
pub enum Analyzer<'a> {
    Field(&'a str),
    Standard,
    FoldV1,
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
        let (mut tokenizer, keyword) = match self {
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
            Analyzer::Standard | Analyzer::Keyword | Analyzer::FoldV1 => {
                static DEFAULTS: LazyLock<TokenizerManager> = LazyLock::new(|| {
                    let manager = TokenizerManager::default();
                    register(&manager);
                    manager
                });
                let keyword = matches!(self, Analyzer::Keyword);
                let name = if keyword {
                    "raw"
                } else if matches!(self, Analyzer::FoldV1) {
                    FOLD_NAME
                } else {
                    "default"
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
            tokens.push(Token {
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
            });
            byte = term.offset_to;
            offset = end_offset;
        }
        Ok(Analysis { tokens })
    }
}
