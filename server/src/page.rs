//! URL options of one search and how its total is reported. The count is
//! always exact here, so these options only change the answer's form.
use super::{ApiError, Result, invalid};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq)]
enum Track {
    /// Report the exact total.
    Exact,
    /// Leave the total out.
    Off,
    /// Report at most this many, and say so when there are more.
    UpTo(u64),
}

#[derive(Default)]
pub(crate) struct Page {
    size: Option<u64>,
    from: Option<u64>,
    track: Option<Track>,
    /// `rest_total_hits_as_int`: the total as a bare integer.
    plain: bool,
}

fn track(value: &Value) -> Result<Track> {
    match value {
        Value::Bool(true) => Ok(Track::Exact),
        Value::Bool(false) => Ok(Track::Off),
        Value::Number(n) => n
            .as_u64()
            .filter(|n| (1..=i32::MAX as u64).contains(n))
            .map(Track::UpTo)
            .ok_or_else(|| invalid("track_total_hits must be true, false or 1 to 2147483647")),
        _ => Err(invalid(
            "track_total_hits must be true, false or 1 to 2147483647",
        )),
    }
}

impl Page {
    /// Take the options a search knows from the URL. What is left is
    /// checked like on any other request.
    pub(crate) fn take(options: &mut Vec<(String, String)>) -> Result<Self> {
        let mut page = Self::default();
        let mut plain = None;
        let mut rest = Vec::new();
        for (name, value) in options.drain(..) {
            let number = || {
                value
                    .parse::<u64>()
                    .map_err(|_| invalid("expected a non-negative integer"))
            };
            let repeated = || invalid("repeated query parameter");
            match name.as_str() {
                "size" if page.size.is_none() => page.size = Some(number()?),
                "from" if page.from.is_none() => page.from = Some(number()?),
                "track_total_hits" if page.track.is_none() => {
                    let parsed = serde_json::from_str(&value)
                        .map_err(|_| invalid("track_total_hits must be true, false or a count"))?;
                    page.track = Some(track(&parsed)?);
                }
                "rest_total_hits_as_int" if plain.is_none() => {
                    plain = Some(match value.as_str() {
                        "true" => true,
                        "false" => false,
                        _ => return Err(invalid("expected boolean rest_total_hits_as_int")),
                    });
                }
                "size" | "from" | "track_total_hits" | "rest_total_hits_as_int" => {
                    return Err(repeated());
                }
                _ => rest.push((name, value)),
            }
        }
        page.plain = plain.unwrap_or(false);
        *options = rest;
        Ok(page)
    }

    /// Whether the URL named any of these options.
    pub(crate) fn any(&self) -> bool {
        self.size.is_some() || self.from.is_some() || self.track.is_some() || self.plain
    }

    /// Move the paging into the body and take the total tracking out of it.
    /// An option given in both places is refused, not ranked.
    pub(crate) fn prepare(&mut self, body: &mut Value) -> Result<()> {
        let fields = body
            .as_object_mut()
            .ok_or_else(|| invalid("expected a JSON object"))?;
        for (name, given) in [("size", self.size), ("from", self.from)] {
            if let Some(number) = given {
                if fields.contains_key(name) {
                    return Err(invalid(
                        "size and from belong in the URL or the body, not both",
                    ));
                }
                fields.insert(name.into(), json!(number));
            }
        }
        if let Some(value) = fields.remove("track_total_hits") {
            if self.track.is_some() {
                return Err(invalid(
                    "track_total_hits belongs in the URL or the body, not both",
                ));
            }
            self.track = Some(track(&value)?);
        }
        if self.plain && !matches!(self.track, None | Some(Track::Exact)) {
            return Err(invalid("rest_total_hits_as_int requires an exact total"));
        }
        Ok(())
    }

    /// Report the total the way the request asked.
    pub(crate) fn apply(&self, out: &mut Value) -> Result<()> {
        let hits = out["hits"].as_object_mut().ok_or_else(ApiError::internal)?;
        let exact = hits
            .get("total")
            .and_then(|total| total["value"].as_u64())
            .ok_or_else(ApiError::internal)?;
        match self.track {
            Some(Track::Off) => {
                hits.remove("total");
            }
            Some(Track::UpTo(most)) if exact > most => {
                hits.insert("total".into(), json!({"value": most, "relation": "gte"}));
            }
            _ if self.plain => {
                hits.insert("total".into(), json!(exact));
            }
            _ => {}
        }
        Ok(())
    }
}
