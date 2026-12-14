//! Whole-value HTML highlights for a single explicit text match.
use super::{ApiError, Index, Result, Value, invalid, query};
use rustsearch_core::{Error, analyze::Analyzer, visit_values};
use std::collections::HashSet;

pub(super) struct Highlight {
    field: String,
    terms: HashSet<String>,
}

pub(super) fn take(index: &Index, body: &mut Value) -> Result<Option<Highlight>> {
    let Some(spec) = body.as_object_mut().and_then(|b| b.remove("highlight")) else {
        return Ok(None);
    };
    query::object(&spec, &["fields", "encoder", "number_of_fragments"])?;
    if spec["encoder"] != "html" || spec["number_of_fragments"].as_u64() != Some(0) {
        return Err(invalid(
            "highlight requires encoder html and number_of_fragments 0",
        ));
    }
    let (field, settings) = query::single(&spec["fields"])?;
    query::object(settings, &[])?;
    query::object(&body["query"], &["match"])?;
    let (name, text) = query::single(&body["query"]["match"])?;
    if name != field || !index.schema().get(field).is_some_and(|kind| kind.is_text()) {
        return Err(invalid("highlight requires match on the same text field"));
    }
    let text = query::string(text)?.trim();
    if text.len() > 4096 {
        return Err(invalid("query too large"));
    }
    let terms = index
        .analyze(Analyzer::Field(field), text)?
        .tokens
        .into_iter()
        .map(|t| t.token)
        .collect();
    Ok(Some(Highlight {
        field: field.to_owned(),
        terms,
    }))
}

impl Highlight {
    pub(super) fn apply(
        &self,
        index: &Index,
        response: &mut Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        let hits = response["hits"]["hits"]
            .as_array_mut()
            .ok_or_else(ApiError::internal)?;
        let mut values = 4096usize;
        let mut input = 2 * 1024 * 1024usize;
        let mut output = 1024 * 1024usize;
        for row in hits {
            let mut fragments = Vec::new();
            visit_values(&row["_source"], |path, value| {
                if cancelled() {
                    return Err(Error::Cancelled);
                }
                if path != self.field {
                    return Ok(());
                }
                let text = value.as_str().ok_or(Error::Corrupt)?;
                // Charge every candidate, even an array entry with no matching term.
                values = values
                    .checked_sub(1)
                    .ok_or_else(|| Error::Invalid("highlight exceeds 4096 values".into()))?;
                input = input
                    .checked_sub(text.len())
                    .ok_or_else(|| Error::Invalid("highlight input exceeds 2 MiB".into()))?;
                if let Some(fragment) = self.render(index, text)? {
                    // Include JSON escaping, array commas and the per-hit object.
                    // Field names cannot contain quotes, controls or backslashes.
                    let overhead = if fragments.is_empty() {
                        r#","highlight":{"":[]}"#.len() + self.field.len()
                    } else {
                        1
                    };
                    let bytes = serde_json::to_vec(&fragment)
                        .map_err(|_| Error::Corrupt)?
                        .len();
                    output = output
                        .checked_sub(bytes + overhead)
                        .ok_or_else(|| Error::Invalid("highlight output exceeds 1 MiB".into()))?;
                    fragments.push(Value::String(fragment));
                }
                Ok(())
            })?;
            if !fragments.is_empty() {
                row["highlight"][&self.field] = Value::Array(fragments);
            }
        }
        Ok(())
    }

    fn render(&self, index: &Index, text: &str) -> std::result::Result<Option<String>, Error> {
        let analysis = index.analyze(Analyzer::Field(&self.field), text)?;
        let mut spans = analysis
            .tokens
            .iter()
            .filter(|token| self.terms.contains(&token.token))
            .peekable();
        if spans.peek().is_none() {
            return Ok(None);
        }
        // Analyzer offsets use UTF-16. Stream the original characters once,
        // never slicing the source by the length of a normalized token.
        let mut html = String::with_capacity(text.len());
        let mut offset = 0;
        for ch in text.chars() {
            if spans.peek().is_some_and(|t| t.start_offset == offset) {
                html.push_str("<em>");
            }
            match ch {
                '&' => html.push_str("&amp;"),
                '<' => html.push_str("&lt;"),
                '>' => html.push_str("&gt;"),
                '"' => html.push_str("&quot;"),
                '\'' => html.push_str("&#x27;"),
                '/' => html.push_str("&#x2F;"),
                _ => html.push(ch),
            }
            offset += ch.len_utf16();
            if spans.peek().is_some_and(|t| t.end_offset == offset) {
                html.push_str("</em>");
                spans.next();
            }
        }
        Ok(Some(html))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    #[test]
    fn cancellation_interrupts_nonmatching_values() {
        let dir = tempfile::tempdir().unwrap();
        let index = Index::create(
            dir.path(),
            [("name".into(), rustsearch_core::FieldType::Text)].into(),
        )
        .unwrap();
        let mut body = json!({"query":{"match":{"name":"blue"}},"highlight":{"fields":{"name":{}},"encoder":"html","number_of_fragments":0}});
        let highlight = take(&index, &mut body).ok().flatten().unwrap();
        let mut response = json!({"hits":{"hits":[{"_source":{"name":["red","green","blue"]}}]}});
        let checks = Cell::new(0);
        let result = highlight.apply(&index, &mut response, &|| {
            checks.set(checks.get() + 1);
            checks.get() == 2
        });
        assert!(result.is_err());
        assert_eq!(checks.get(), 2);
    }
}
