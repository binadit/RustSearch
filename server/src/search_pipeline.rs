//! An explicitly selected named query transformation, never an access policy.
use super::{
    Catalog, Result, admission, invalid,
    pipelines::{self, Definition},
    query, worker,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, RawQuery, State},
    http::{HeaderMap, Method},
    response::{IntoResponse, Response},
    routing::get,
};
use rustsearch_core::{Clause, FieldType, Search};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};
pub(super) type Pipelines = pipelines::Store<Pipeline>;
pub(super) struct Pipeline {
    definition: Value,
    field: String,
    term: Value,
}
impl Definition for Pipeline {
    const FILE: &'static str = ".search-pipelines.json";
    const KIND: &'static str = "search pipeline";
    fn definition(&self) -> &Value {
        &self.definition
    }
    fn parse(definition: Value) -> Result<Self> {
        pipelines::validate(&definition, "request_processors")?;
        let [processor] = definition["request_processors"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
        else {
            return Err(invalid("expected one filter_query processor"));
        };
        query::object(processor, &["filter_query"])?;
        let filter = &processor["filter_query"];
        query::object(filter, &["query"])?;
        query::object(&filter["query"], &["term"])?;
        let (field, value) = query::single(&filter["query"]["term"])?;
        if field.len() > 128
            || field.split('.').count() > 16
            || field.split('.').any(|p| {
                p.is_empty()
                    || p.starts_with('_')
                    || !p
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '@'))
            })
            || !(value.is_boolean()
                || value.as_i64().is_some()
                || value.as_str().is_some_and(|s| s.len() <= 8192))
        {
            return Err(invalid("expected one named keyword, long or boolean term"));
        }
        Ok(Self {
            field: field.into(),
            term: value.clone(),
            definition,
        })
    }
}
impl Pipeline {
    pub(super) fn apply(&self, search: &mut Search, schema: &query::Schema) -> Result<()> {
        if !matches!(
            schema.get(&self.field),
            Some(FieldType::Keyword | FieldType::Long | FieldType::Boolean)
        ) || self
            .field
            .split_once('.')
            .is_some_and(|(path, _)| schema.get(path) == Some(&FieldType::Nested))
        {
            return Err(invalid(
                "search pipeline requires a mapped non-nested keyword, long or boolean",
            ));
        }
        let b = search.boolean.get_or_insert_default();
        // Keep the original inner bool's minimum. Adding a filter directly
        // would otherwise turn a pure disjunction into optional scoring.
        if b.must.is_empty() && b.filter.is_empty() && !b.should.is_empty() {
            b.minimum_should_match = Some(b.minimum_should_match.unwrap_or(0).max(1));
        }
        b.filter
            .push(Clause::Condition(self.field.clone(), self.term.clone()));
        Ok(())
    }
}
impl Pipelines {
    pub(super) fn select(
        &self,
        action: &str,
        options: &mut Vec<(String, String)>,
    ) -> Result<Option<Arc<Pipeline>>> {
        let Some(pos) = options.iter().position(|(key, _)| key == "search_pipeline") else {
            return Ok(None);
        };
        let (_, id) = options.remove(pos);
        if action != "_search" || options.iter().any(|(key, _)| key == "search_pipeline") {
            return Err(invalid("expected a single named pipeline on _search"));
        }
        self.resolve(&id).map(Some)
    }
}
async fn handle(
    State(c): State<Arc<Catalog>>,
    Path(params): Path<BTreeMap<String, String>>,
    RawQuery(options): RawQuery,
    headers: HeaderMap,
    method: Method,
    body: Bytes,
) -> Result<Response> {
    let name = pipelines::request_name(params, options, &headers)?;
    let slot = admission(&c.slots, &c.waiting, false).await?;
    worker(slot, move |_| {
        Ok(Json(c.search_pipelines.manage(&c, method, name, body)?).into_response())
    })
    .await
}
pub(super) fn routes() -> Router<Arc<Catalog>> {
    Router::new()
        .route("/_search/pipeline", get(handle))
        .route(
            "/_search/pipeline/{id}",
            get(handle).put(handle).delete(handle),
        )
        .layer(DefaultBodyLimit::max(pipelines::MAX_DEFINITION))
}
