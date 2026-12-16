//! Bounded spherical distance over literal latitude,longitude keyword values.
use super::{Error, FieldType, Index, Result, cancel::Cancellation};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use tantivy::{
    Searcher, Term,
    query::{EmptyQuery, Query, TermSetQuery},
};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GeoDistance {
    pub field: String,
    pub lat: f64,
    pub lon: f64,
    pub meters: f64,
}

fn valid(lat: f64, lon: f64) -> bool {
    (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)
}

fn coordinates(raw: &str) -> Option<(f64, f64)> {
    let (lat, lon) = raw.split_once(',')?;
    let lat = lat.trim().parse().ok()?;
    let lon = lon.trim().parse().ok()?;
    valid(lat, lon).then_some((lat, lon))
}

const RADIUS: f64 = 6_371_008.771_4;
// All longitudes identify the same point at a pole.
fn latitude_cosine(lat: f64) -> f64 {
    if lat.abs() == 90. {
        0.
    } else {
        lat.to_radians().cos()
    }
}
fn haversine(degrees: f64) -> f64 {
    (degrees.to_radians() * 0.5).sin().powi(2)
}

impl Index {
    pub(super) fn geo_distance(
        &self,
        spec: &GeoDistance,
        searcher: &Searcher,
        cancel: Cancellation<'_>,
    ) -> Result<Box<dyn Query>> {
        let (field, ty) = self.field(&spec.field)?;
        if ty != FieldType::Keyword
            || spec.field.contains('.')
            || !valid(spec.lat, spec.lon)
            || !(spec.meters > 0. && spec.meters <= 20_016_000.)
        {
            return Err(Error::Invalid("expected a direct keyword, valid coordinates and a positive radius up to 20016000m".into()));
        }
        let limit = || Error::Invalid("geo_distance exceeds scan or matching term limits".into());
        let mut slots = 100_000u32;
        let mut values = 100_000usize;
        let mut bytes = 4 * 1024 * 1024usize;
        let mut terms = BTreeSet::new();
        let mut raw = String::new();
        let cos = latitude_cosine(spec.lat);
        for segment in searcher.segment_readers() {
            cancel.check()?;
            slots = slots.checked_sub(segment.max_doc()).ok_or_else(limit)?;
            let Some(column) = segment.fast_fields().str(&spec.field)? else {
                continue;
            };
            for doc in 0..segment.max_doc() {
                if doc.is_multiple_of(256) {
                    cancel.check()?;
                }
                if segment.is_deleted(doc) {
                    continue;
                }
                for ord in column.term_ords(doc) {
                    values = values.checked_sub(1).ok_or_else(limit)?;
                    if values.is_multiple_of(256) {
                        cancel.check()?;
                    }
                    raw.clear();
                    if !column.ord_to_str(ord, &mut raw)? {
                        return Err(Error::Corrupt);
                    }
                    if raw.len() > 64 {
                        return Err(limit());
                    }
                    bytes = bytes.checked_sub(raw.len()).ok_or_else(limit)?;
                    let (lat, lon) = coordinates(&raw).ok_or_else(|| {
                        Error::Invalid("expected keyword coordinates lat,lon".into())
                    })?;
                    let delta = (lon - spec.lon).abs();
                    let h = haversine(lat - spec.lat)
                        + cos * latitude_cosine(lat) * haversine(delta.min(360. - delta));
                    let distance = 2. * RADIUS * h.clamp(0., 1.).sqrt().asin();
                    if distance <= spec.meters && !terms.contains(&raw) {
                        if terms.len() >= 4096 {
                            return Err(limit());
                        }
                        terms.insert(raw.clone());
                    }
                }
            }
        }
        if terms.is_empty() {
            return Ok(Box::new(EmptyQuery));
        }
        // Translate before collection to preserve totals, sorting and pagination.
        Ok(Box::new(TermSetQuery::new(
            terms.into_iter().map(|s| Term::from_field_text(field, &s)),
        )))
    }
}
