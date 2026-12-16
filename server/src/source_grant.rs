//! A narrow CLI grant for scalar reads on one named physical document.
use super::{Catalog, valid_name};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value};

#[derive(Clone)]
pub struct SourceGrant {
    index: String,
    document: String,
    fields: Vec<String>,
}

#[derive(Clone)]
pub struct ProjectedSource;

impl SourceGrant {
    pub fn parse(spec: &str) -> Option<Self> {
        let mut parts = spec.split(':');
        let index = parts.next()?;
        let document = parts.next()?;
        let fields = parts.next()?;
        if parts.next().is_some()
            || !valid_name(index)
            || document.len() > 128
            || !document.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !document
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
        {
            return None;
        }
        let mut selected = Vec::new();
        for field in fields.split(',') {
            if selected.len() >= 16
                || field.len() > 64
                || !field.starts_with(|c: char| c.is_ascii_alphabetic())
                || !field
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_')
                || selected.iter().any(|existing| existing == field)
            {
                return None;
            }
            selected.push(field.to_owned());
        }
        Some(Self {
            index: index.to_owned(),
            document: document.to_owned(),
            fields: selected,
        })
    }

    pub fn matches(&self, path: &str) -> bool {
        path.strip_prefix('/')
            .and_then(|s| s.split_once("/_source/"))
            .is_some_and(|(index, id)| index == self.index && id == self.document)
    }

    pub(super) fn project(&self, catalog: &Catalog) -> super::Result<Response> {
        let denied = || StatusCode::FORBIDDEN.into_response();
        let indices = catalog
            .indices
            .read()
            .map_err(|_| super::ApiError::internal())?;
        let Some(entry) = indices.get(&self.index) else {
            return Ok(denied());
        };
        let Some(Value::Object(mut source)) = entry.read()?.index.get(&self.document)? else {
            return Ok(denied());
        };
        let mut selected = Map::new();
        for field in &self.fields {
            let Some(value) = source.remove(field) else {
                return Ok(denied());
            };
            if value.is_object() || value.is_array() {
                return Ok(denied());
            }
            selected.insert(field.clone(), value);
        }
        let mut output = Json(selected).into_response();
        output.extensions_mut().insert(ProjectedSource);
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_source_grant() {
        for value in [
            "healthz:a:name",
            "*:a:name",
            "x::name",
            "x:a:*",
            "x:a:",
            "x:a:x.x",
            "x:a:name,name",
            "x:a:name:extra",
        ] {
            assert!(SourceGrant::parse(value).is_none());
        }
        let grant = SourceGrant::parse("tickets:A4:title,number").unwrap();
        assert!(grant.matches("/tickets/_source/A4"));
        assert!(!grant.matches("/tickets/_source/A40"));
    }
}
