//! Index settings. Every physical index has one shard and no replicas, so
//! creation accepts only those values and refuses anything it cannot honor.
use super::{Result, invalid};
use serde_json::{Map, Value, json};

/// Remove `settings` from an index creation body and check it.
pub fn take(input: &mut Value) -> Result<()> {
    let Some(settings) = input.as_object_mut().and_then(|v| v.remove("settings")) else {
        return Ok(());
    };
    let settings = settings
        .as_object()
        .ok_or_else(|| invalid("settings must be an object"))?;
    let mut seen = Map::new();
    for (key, value) in settings {
        if key == "index" {
            let nested = value
                .as_object()
                .ok_or_else(|| invalid("settings.index must be an object"))?;
            for (key, value) in nested {
                record(&mut seen, key, value)?;
            }
        } else {
            record(&mut seen, key.strip_prefix("index.").unwrap_or(key), value)?;
        }
    }
    Ok(())
}

fn record(seen: &mut Map<String, Value>, key: &str, value: &Value) -> Result<()> {
    let expected = match key {
        "number_of_shards" => 1,
        "number_of_replicas" => 0,
        _ => return Err(invalid("unsupported index setting")),
    };
    let given = match value {
        Value::Number(n) => n.as_u64(),
        Value::String(s) if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) => {
            s.parse().ok()
        }
        _ => None,
    };
    if given != Some(expected) {
        return Err(invalid(if expected == 1 {
            "number_of_shards must be 1, use the shard router to spread an index"
        } else {
            "number_of_replicas must be 0, use a write group for copies"
        }));
    }
    if seen.insert(key.to_owned(), value.clone()).is_some() {
        return Err(invalid("index setting given twice"));
    }
    Ok(())
}

/// The settings of one physical index, in the OpenSearch shape.
pub fn report(name: &str) -> Value {
    json!({"settings":{"index":{
        "number_of_shards":"1","number_of_replicas":"0","provided_name":name
    }}})
}
