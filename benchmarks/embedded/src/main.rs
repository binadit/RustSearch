//! An independent synthetic host. Only distinct counting belongs to the library.
use rustsearch_facets::DistinctCounts;
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::time::Instant;

type Row<'a> = [&'a str; 10];
type Counts = BTreeMap<String, BTreeMap<String, u64>>;

fn load() -> Vec<Row<'static>> {
    include_str!("../passages.txt")
        .lines()
        .map(|line| line.split('|').collect::<Vec<_>>().try_into().unwrap())
        .collect()
}

fn facets(rows: &[Row]) -> Counts {
    let mut counts = DistinctCounts::default();
    for &[id, _, _, _, _, _, court, areas, year, _] in rows {
        counts.insert("court", court, id);
        counts.insert("year", year, id);
        for area in areas.split(',') {
            counts.insert("area", area, id);
        }
    }
    counts.counts()
}

struct Results<'a> {
    page: Counts,
    whole: Counts,
    passages: Vec<(&'a str, &'a str, &'a str)>,
}

fn search<'a>(source: &[Row<'a>], offset: usize, size: usize) -> Results<'a> {
    // All dates in this fixture are four-digit years with an exclusive upper bound.
    let hits: Vec<Row> = source
        .iter()
        .copied()
        .filter(|&[_, _, tenant, access, from, until, _, _, _, text]| {
            tenant == "demo"
                && access == "public"
                && from <= "2025"
                && "2025" < until
                && text.split_whitespace().any(|word| word == "harbor")
        })
        .collect();
    let page = &hits[offset.min(hits.len())..offset.saturating_add(size).min(hits.len())];
    Results {
        page: facets(page),
        whole: facets(&hits),
        passages: page.iter().map(|r| (r[0], r[1], r[9])).collect(),
    }
}

fn verify(rows: &[Row]) {
    let bucket = |pairs: &[(&str, u64)]| pairs.iter().map(|&(s, n)| (s.to_string(), n)).collect();
    let expected: Counts = BTreeMap::from([
        ("court".into(), bucket(&[("North", 2), ("South", 1)])),
        ("area".into(), bucket(&[("civil", 2), ("trade", 2)])),
        ("year".into(), bucket(&[("2020", 2), ("2021", 1)])),
    ]);
    let first = search(rows, 0, 2);
    let second = search(rows, 2, 2);
    let third = search(rows, 4, 2);
    let empty = search(rows, 6, 2);
    let zero = search(rows, 0, 0);
    for result in [&first, &second, &third, &empty, &zero] {
        assert_eq!(result.whole, expected);
    }
    assert_eq!(first.page["court"], bucket(&[("North", 1)]));
    assert_eq!(first.page["area"], bucket(&[("civil", 1), ("trade", 1)]));
    assert_eq!(second.page["court"], bucket(&[("North", 2)]));
    assert_eq!(second.page["year"], bucket(&[("2020", 2)]));
    assert_eq!(third.page["court"], bucket(&[("South", 1)]));
    for page in [empty, zero] {
        assert!(page.page.is_empty() && page.passages.is_empty());
    }
    assert_eq!(
        [first.passages, second.passages, third.passages].concat(),
        [
            ("A", "1", "A harbor is open."),
            ("A", "2", "The harbor has two docks."),
            ("A", "3", "Boats enter the harbor daily."),
            ("B", "1", "The harbor closes at dusk."),
            ("C", "1", "A ferry leaves the harbor soon."),
        ]
    );
}

// The private fixture uses one line per request. Tabs separate authorized
// rows and pipes separate columns. There is no database driver in this host.
fn verify_snapshot(input: &str) -> &'static str {
    let rows: Vec<Row> = input
        .split('\t')
        .skip(1)
        .map(|line| line.split('|').collect::<Vec<_>>().try_into().unwrap())
        .collect();
    if rows.is_empty() {
        let result = search(&rows, 0, 2);
        assert!(result.page.is_empty() && result.whole.is_empty() && result.passages.is_empty());
        return "empty";
    }
    assert_eq!(rows.len(), 8);
    assert!(
        rows.iter()
            .all(|row| row[2] == "demo" && row[3] == "public")
    );
    verify(&rows);
    "verified"
}

fn main() -> io::Result<()> {
    let rows = load();
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        let start = Instant::now();
        let state = match line.split('\t').next() {
            Some("probe") if line == "probe" => {
                verify(&rows);
                "ready"
            }
            Some("rows") => verify_snapshot(&line),
            _ => panic!("invalid fixture request"),
        };
        writeln!(out, "{state} {}", start.elapsed().as_micros())?;
        out.flush()?;
    }
    Ok(())
}

#[test]
fn authorized_passages() {
    verify(&load());
}

#[test]
fn no_visible_rows() {
    assert_eq!(verify_snapshot("rows"), "empty");
}

#[test]
#[should_panic]
fn do_not_fall_back_to_compiled_passages() {
    let mut input = String::from("rows");
    for row in load()
        .into_iter()
        .filter(|row| row[2] == "demo" && row[3] == "public")
    {
        input.push('\t');
        input.push_str(&row.join("|"));
    }
    verify_snapshot(&input.replace("harbor is open", "harbor is closed"));
}
