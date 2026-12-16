//! Single-level keyword relations, always evaluated on the same live reader.
use super::{Error, FieldType, Index, Result, cancel::Cancellation};
use std::collections::BTreeSet;
use tantivy::{
    Searcher, Term,
    query::{BooleanQuery, EmptyQuery, Occur, Query, TermQuery, TermSetQuery},
    schema::IndexRecordOption,
};

impl Index {
    pub(super) fn related(
        &self,
        child_query: bool,
        key: &str,
        value: &str,
        reader: &Searcher,
        cancel: Cancellation<'_>,
    ) -> Result<Box<dyn Query>> {
        let invalid = || {
            Error::Invalid("expected a parent or child with single keyword fields and parent_id only on children".into())
        };
        let limit = || Error::Invalid("relationship scan or key budget exceeded".into());
        let keyword = |name: &str| {
            let (field, kind) = self.field(name)?;
            if kind != FieldType::Keyword || name.contains('.') {
                return Err(invalid());
            }
            Ok(field)
        };
        let role = keyword("relation")?;
        let reference = keyword("parent_id")?;
        keyword(key)?;
        if value.trim().is_empty() || value.len() > 512 {
            return Err(invalid());
        }
        let mut keys = BTreeSet::new();
        let mut slots = 100_000u32;
        let mut bytes = 4 * 1024 * 1024usize;
        let mut text = String::new();
        for segment in reader.segment_readers() {
            cancel.check()?;
            slots = slots.checked_sub(segment.max_doc()).ok_or_else(limit)?;
            let fast = segment.fast_fields();
            let columns = [
                fast.str("relation")?,
                fast.str("parent_id")?,
                fast.str(key)?,
                fast.str("_id")?,
            ];
            for doc in 0..segment.max_doc() {
                if doc.is_multiple_of(256) {
                    cancel.check()?
                }
                if segment.is_deleted(doc) {
                    continue;
                }
                let mut read = |i: usize, buf: &mut String| -> Result<bool> {
                    buf.clear();
                    let Some(col) = &columns[i] else {
                        return Ok(false);
                    };
                    let mut ords = col.term_ords(doc);
                    let Some(ord) = ords.next() else {
                        return Ok(false);
                    };
                    if ords.next().is_some() {
                        return Err(invalid());
                    }
                    if !col.ord_to_str(ord, buf)? {
                        return Err(Error::Corrupt);
                    }
                    bytes = bytes.checked_sub(buf.len()).ok_or_else(limit)?;
                    Ok(true)
                };
                read(0, &mut text)?;
                let child = match text.as_str() {
                    "parent" => false,
                    "child" => true,
                    _ => return Err(invalid()),
                };
                if read(1, &mut text)? != child || (child && text.trim().is_empty()) {
                    return Err(invalid());
                }
                if child != child_query || !read(2, &mut text)? || text != value {
                    continue;
                }
                // Children point at the parent's document ID. Parents select all children
                // with a matching reference, even if they live in another segment.
                if !read(if child { 1 } else { 3 }, &mut text)? {
                    return Err(Error::Corrupt);
                }
                if text.len() > 512 {
                    return Err(limit());
                }
                keys.insert(text.clone());
                if keys.len() > 4096 {
                    return Err(limit());
                }
            }
        }
        if keys.is_empty() {
            return Ok(Box::new(EmptyQuery));
        }
        let (target, kind) = if child_query {
            (self.id, "parent")
        } else {
            (reference, "child")
        };
        Ok(Box::new(BooleanQuery::new(vec![
            (
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(role, kind),
                    IndexRecordOption::Basic,
                )),
            ),
            (
                Occur::Must,
                Box::new(TermSetQuery::new(
                    keys.into_iter().map(|k| Term::from_field_text(target, &k)),
                )),
            ),
        ])))
    }
}
