//! Single-worker collector comparison on the synthetic load.mjs catalogue.
use rustsearch_core::{Boolean, Clause, FieldType, Index, Search, SearchResult};
use serde_json::json;
use std::time::Instant;

const PRODUCTS: usize = 100_000;
const WARMUP: usize = 20;
const SAMPLES: usize = 100;
const ROUNDS: usize = 3;

fn ean(id: usize) -> String {
    let mut digits = format!("{:012}", id + 100);
    let sum: usize = digits
        .bytes()
        .enumerate()
        .map(|(i, b)| usize::from(b - b'0') * if i % 2 == 0 { 1 } else { 3 })
        .sum();
    digits.push(char::from(b'0' + ((10 - sum % 10) % 10) as u8));
    digits
}

fn populate(index: &Index) -> Result<(), rustsearch_core::Error> {
    for start in (0..PRODUCTS).step_by(5000) {
        let changes = (start..start + 5000)
            .map(|id| {
                let row = json!({
                    "name":format!("werkschoen serie{}",id/100),
                    "ean":ean(id),
                    "size":38+id%10,
                    "color":format!("color{}",id/10%10),
                    "price":6000+id%100*100
                });
                (id.to_string(), Some(row))
            })
            .collect();
        index.bulk(changes)?;
    }
    assert_eq!(index.doc_stats(), (PRODUCTS as u64, 0));
    Ok(())
}

fn request(i: usize, width: usize, k: usize) -> (Search, Vec<String>) {
    let mut query = String::from("werkschoen");
    let mut expected = Vec::with_capacity((width - 1) * 100);
    for j in 0..width - 1 {
        let series = (i * 7919 + j * 137) % 1000;
        query.push_str(&format!(" serie{series}"));
        expected.extend((series * 100..series * 100 + 100).map(|id| id.to_string()));
    }
    // Same length, frequency and two matching terms for every rare-series hit.
    expected.sort_unstable();
    expected.truncate(k);
    let clause = Clause::MatchOperator {
        field: "name".into(),
        query,
        all: false,
        minimum: None,
    };
    (
        Search {
            boolean: Some(Boolean {
                must: vec![clause],
                ..Default::default()
            }),
            size: k,
            ..Default::default()
        },
        expected,
    )
}

fn timed(
    index: &Index,
    request: &Search,
    checked: bool,
) -> Result<(u128, SearchResult), rustsearch_core::Error> {
    let start = Instant::now();
    let result = if checked {
        index.search_checked(request, &|| false)
    } else {
        index.search(request)
    }?;
    Ok((start.elapsed().as_nanos(), result))
}

fn verify(a: &SearchResult, b: &SearchResult, expected: &[String]) {
    assert_eq!(a.total, PRODUCTS);
    assert_eq!(b.total, PRODUCTS);
    assert_eq!(a.hits.len(), expected.len());
    assert_eq!(b.hits.len(), expected.len());
    for ((x, y), id) in a.hits.iter().zip(&b.hits).zip(expected) {
        assert_eq!(&x.id, id);
        assert_eq!(x.id, y.id);
        assert!(x.score.is_finite() && x.score > 0.);
        assert_eq!(x.score.to_bits(), y.score.to_bits());
        assert_eq!(x.source, y.source);
    }
}

fn run(index: &Index, round: usize, width: usize, k: usize) -> Result<(), rustsearch_core::Error> {
    let mut samples = [Vec::with_capacity(SAMPLES), Vec::with_capacity(SAMPLES)];
    for i in 0..WARMUP + SAMPLES {
        let (query, expected) = request(i, width, k);
        let checked_first = (i + round) % 2 == 1;
        let (a, left) = timed(index, &query, checked_first)?;
        let (b, right) = timed(index, &query, !checked_first)?;
        verify(&left, &right, &expected);
        if i >= WARMUP {
            samples[usize::from(checked_first)].push(a);
            samples[usize::from(!checked_first)].push(b);
        }
    }
    for (collector, ns) in ["search", "search_checked"].iter().zip(samples) {
        let mut sorted = ns.clone();
        sorted.sort_unstable();
        let pct = |p: usize| sorted[(ns.len() * p).div_ceil(100) - 1] as f64 / 1e6;
        println!(
            "{}",
            json!({
                "collector":collector,"round":round+1,"width":width,"k":k,
                "first_checked":(WARMUP+round)%2==1,"warmup_pairs":WARMUP,
                "measured_pairs":ns.len(),"verified":true,"latency_ns":ns,
                "p50_ms":pct(50),"p95_ms":pct(95),"p99_ms":pct(99),
                "queries_per_second":1e9*ns.len() as f64/ns.iter().sum::<u128>() as f64
            })
        );
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fields = [
        ("name", FieldType::Text),
        ("ean", FieldType::Keyword),
        ("size", FieldType::Long),
        ("color", FieldType::Keyword),
        ("price", FieldType::Long),
    ];
    let index = Index::create(
        dir.path(),
        fields
            .into_iter()
            .map(|(name, kind)| (name.to_owned(), kind))
            .collect(),
    )?;
    populate(&index)?;
    let layout = || {
        index
            .segment_stats(&|| false)
            .map(|segments| segments.into_iter().map(|s| s.num_docs).collect::<Vec<_>>())
    };
    let segments = layout()?;
    println!(
        "{}",
        json!({"products":PRODUCTS,"segment_docs":segments,"rounds":ROUNDS,"workers":1,"debug_assertions":cfg!(debug_assertions)})
    );
    for round in 0..ROUNDS {
        for width in [2, 8] {
            for k in [1, 3, 10] {
                run(&index, round, width, k)?;
            }
        }
    }
    assert_eq!(segments, layout()?);
    Ok(())
}
