//! Whole-term matching using a fixed-width non-deterministic automaton.
//! One bit per atom plus an accepting bit. No recursion or backtracking.
use super::{Error, FieldType, Index, Result, cancel::Cancellation, dictionary::visit_prefix};
use std::collections::{BTreeMap, BTreeSet};
use tantivy::{
    Searcher, Term,
    query::{ConstScoreQuery, EmptyQuery, Query, TermSetQuery},
};

#[derive(Default)]
struct Pattern {
    literal: BTreeMap<char, u64>,
    digit: u64,
    lower: u64,
    upper: u64,
    any: u64,
    repeat: u64,
    star: u64,
    accept: u64,
}

fn literal(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | '/' | ' ')
}

impl Pattern {
    fn compile(pattern: &str) -> Result<(Self, &str)> {
        if pattern.len() > 128 {
            return Err(Error::Invalid("regexp exceeds 128 UTF-8 bytes".into()));
        }
        let prefix = &pattern[..pattern.find(|c| !literal(c)).unwrap_or(pattern.len())];
        if prefix.chars().count() < 2 {
            return Err(Error::Invalid(
                "regexp requires two leading literal characters".into(),
            ));
        }
        let mut out = Self::default();
        let mut state = 1u64;
        let mut rest = pattern;
        while let Some(c) = rest.chars().next() {
            if state == 1 << 63 {
                return Err(Error::Invalid("regexp exceeds 64 automaton states".into()));
            }
            if literal(c) {
                *out.literal.entry(c).or_default() |= state;
                rest = &rest[c.len_utf8()..];
            } else if let Some(after) = rest.strip_prefix('.') {
                out.any |= state;
                rest = after;
                if let Some(tail) = rest.strip_prefix('*') {
                    if out.star != 0 {
                        return Err(Error::Invalid("regexp permits only one .*".into()));
                    }
                    out.star = state;
                    out.repeat |= state;
                    rest = tail;
                }
            } else {
                let (class, tail) = if let Some(tail) = rest.strip_prefix("[0-9]") {
                    (&mut out.digit, tail)
                } else if let Some(tail) = rest.strip_prefix("[a-z]") {
                    (&mut out.lower, tail)
                } else if let Some(tail) = rest.strip_prefix("[A-Z]") {
                    (&mut out.upper, tail)
                } else {
                    return Err(Error::Invalid("unsupported regexp syntax".into()));
                };
                *class |= state;
                rest = tail;
                if let Some(after) = tail.strip_prefix('+') {
                    out.repeat |= state;
                    rest = after;
                }
            }
            state <<= 1;
        }
        out.accept = state;
        Ok((out, prefix))
    }

    fn matches(&self, word: &str, cancel: Cancellation<'_>) -> Result<bool> {
        let mut active = 1u64;
        for (i, c) in word.chars().enumerate() {
            if i.is_multiple_of(256) {
                cancel.check()?;
            }
            let class = match c {
                '0'..='9' => self.digit,
                'a'..='z' => self.lower,
                'A'..='Z' => self.upper,
                _ => 0,
            };
            let matched = active & (self.any | class | self.literal.get(&c).copied().unwrap_or(0));
            if matched == 0 {
                return Ok(false);
            }
            // Matched atoms advance. Repeating atoms may also stay in place.
            active = (matched << 1) | (matched & self.repeat);
            // Only .* can consume zero characters, and it occurs at most once.
            active |= (active & self.star) << 1;
        }
        Ok(active & self.accept != 0)
    }
}

impl Index {
    pub(super) fn regexp_query(
        &self,
        name: &str,
        raw: &str,
        searcher: &Searcher,
        cancel: Cancellation<'_>,
    ) -> Result<Box<dyn Query>> {
        let (field, kind) = self.field(name)?;
        if kind != FieldType::Keyword {
            return Err(Error::Invalid("regexp requires a keyword field".into()));
        }
        let (pattern, prefix) = Pattern::compile(raw)?;
        let mut found = BTreeSet::new();
        visit_prefix(searcher, field, prefix, cancel, |word, _| {
            if pattern.matches(word, cancel)? {
                found.insert(Term::from_field_text(field, word));
                if found.len() > 128 {
                    return Err(Error::Invalid(
                        "regexp exceeds 128 distinct matching terms".into(),
                    ));
                }
            }
            Ok(())
        })?;
        cancel.check()?;
        if found.is_empty() {
            return Ok(Box::new(EmptyQuery));
        }
        Ok(Box::new(ConstScoreQuery::new(
            Box::new(TermSetQuery::new(found)),
            1.0,
        )))
    }
}
