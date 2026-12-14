//! Whole-term matching using a fixed-width non-deterministic automaton.
//! One bit per atom plus an accepting bit. No recursion or backtracking.
use super::{Error, FieldType, Index, Result, cancel::Cancellation, dictionary::visit_prefix};
use std::collections::{BTreeMap, BTreeSet};
use tantivy::{
    Searcher, Term,
    query::{ConstScoreQuery, EmptyQuery, Query, TermQuery, TermSetQuery},
    schema::{Field, IndexRecordOption},
};

#[derive(Default)]
struct Pattern {
    literal: BTreeMap<char, u128>,
    digit: u128,
    lower: u128,
    upper: u128,
    any: u128,
    repeat: u128,
    star: u128,
    accept: u128,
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
        let mut state = 1u128;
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

    // The leading literal was already consumed by the dictionary scan.
    // Collapse adjacent stars so one epsilon step suffices at each position.
    fn wildcard(suffix: &str) -> Result<Self> {
        let mut out = Self::default();
        let mut state = 1u128;
        let mut after_star = false;
        for c in suffix.chars() {
            if after_star && c == '*' {
                continue;
            }
            if state == 1 << 127 {
                return Err(Error::Invalid("wildcard exceeds 128 states".into()));
            }
            match c {
                '*' => {
                    out.any |= state;
                    out.star |= state;
                    out.repeat |= state;
                }
                '?' => out.any |= state,
                _ => *out.literal.entry(c).or_default() |= state,
            }
            after_star = c == '*';
            state <<= 1;
        }
        out.accept = state;
        Ok(out)
    }

    fn matches(&self, word: &str, cancel: Cancellation<'_>) -> Result<bool> {
        let mut active = 1u128 | ((1 & self.star) << 1);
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
            // Stars may consume nothing. No adjacent stars remain.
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
        expand(searcher, field, prefix, cancel, |word, _| {
            pattern.matches(word, cancel)
        })
    }
}

pub(super) fn term_pattern(
    field: Field,
    raw: &str,
    wildcard: bool,
    searcher: &Searcher,
    cancel: Cancellation<'_>,
) -> Result<Box<dyn Query>> {
    if !wildcard {
        return expand(searcher, field, raw, cancel, |_, _| Ok(true));
    }
    let Some(offset) = raw.find(['*', '?']) else {
        // A completely literal wildcard must not scan unrelated descendants.
        let term = TermQuery::new(Term::from_field_text(field, raw), IndexRecordOption::Basic);
        return Ok(Box::new(ConstScoreQuery::new(Box::new(term), 1.0)));
    };
    let (prefix, suffix) = raw.split_at(offset);
    let pattern = Pattern::wildcard(suffix)?;
    expand(searcher, field, prefix, cancel, |_, tail| {
        pattern.matches(tail, cancel)
    })
}

fn expand(
    searcher: &Searcher,
    field: Field,
    prefix: &str,
    cancel: Cancellation<'_>,
    matches: impl Fn(&str, &str) -> Result<bool>,
) -> Result<Box<dyn Query>> {
    let mut found = BTreeSet::new();
    visit_prefix(searcher, field, prefix, cancel, |word, tail| {
        if matches(word, tail)? {
            found.insert(Term::from_field_text(field, word));
            if found.len() > 128 {
                return Err(Error::Invalid(
                    "pattern exceeds 128 distinct matching terms".into(),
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
