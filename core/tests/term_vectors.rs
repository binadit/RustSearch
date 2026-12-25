use rustsearch_core::{FieldType, Index, TermVectorOptions};
use serde_json::{Value, json};

const ALL: TermVectorOptions = TermVectorOptions {
    positions: true,
    offsets: true,
    field_statistics: true,
    term_statistics: true,
};

fn ask(index: &Index, source: &Value, fields: &[&str], options: TermVectorOptions) -> Value {
    let fields: Vec<String> = fields.iter().map(|field| (*field).into()).collect();
    let vectors = index.term_vectors(source, &fields, options, &|| false);
    serde_json::to_value(vectors.unwrap()).unwrap()
}

#[test]
fn terms_match_the_index_and_its_statistics() {
    let dir = tempfile::tempdir().unwrap();
    let types = [
        ("t", FieldType::Text),
        ("k", FieldType::Keyword),
        ("n", FieldType::Long),
        ("nl", FieldType::DutchText),
    ];
    let types = types.map(|(name, kind)| (name.to_string(), kind));
    let index = Index::create(dir.path(), types.into_iter().collect()).unwrap();
    let docs = [
        json!({"t":"Red bike RED","k":"a","n":1}),
        json!({"t":"red bike","k":"a"}),
        json!({"t":["bike","car red"],"k":["b","c"]}),
        json!({"n":4,"nl":"fietsen"}),
    ];
    // Separate commits, so that the statistics add up several segments.
    for (id, doc) in docs.iter().enumerate() {
        index
            .bulk(vec![(id.to_string(), Some(doc.clone()))])
            .unwrap();
    }
    let place = |position: usize, from: usize, to: usize| json!({"position":position,"start_offset":from,"end_offset":to});
    let first = ask(&index, &docs[0], &["t", "k", "n", "absent"], ALL);
    assert_eq!(
        first,
        json!({
            "t": {"field_statistics": {"sum_doc_freq": 7, "doc_count": 3, "sum_ttf": 8},
                "terms": {
                    "red": {"doc_freq": 3, "ttf": 4, "term_freq": 2, "tokens": [place(0, 0, 3), place(2, 9, 12)]},
                    "bike": {"doc_freq": 3, "ttf": 3, "term_freq": 1, "tokens": [place(1, 4, 8)]}}},
            "k": {"field_statistics": {"sum_doc_freq": 4, "doc_count": 3, "sum_ttf": 4},
                "terms": {"a": {"doc_freq": 2, "ttf": 2, "term_freq": 1, "tokens": [place(0, 0, 1)]}}}
        })
    );
    // A list has terms and frequencies but no places.
    let list = ask(&index, &docs[2], &["t"], ALL);
    assert_eq!(
        list["t"]["terms"]["red"],
        json!({"doc_freq":3,"ttf":4,"term_freq":1})
    );
    let bare = TermVectorOptions {
        positions: false,
        offsets: false,
        field_statistics: false,
        term_statistics: false,
    };
    assert_eq!(
        ask(&index, &docs[1], &["t"], bare),
        json!({"t":{"terms":{"red":{"term_freq":1},"bike":{"term_freq":1}}}})
    );
    // A supplied text uses the analyzer of the field and may hold new terms.
    let new = ask(
        &index,
        &json!({"nl":"rode fietsen","t":"e\u{301} \u{1f6b2} zebra"}),
        &["nl", "t"],
        ALL,
    );
    assert_eq!(new["nl"]["terms"]["fiets"]["doc_freq"], 1);
    assert_eq!(new["t"]["terms"]["zebra"]["ttf"], 0);
    assert_eq!(new["t"]["terms"]["zebra"]["tokens"][0]["start_offset"], 6);

    // Deleted rows count until they are merged away, like in Lucene.
    index.bulk(vec![("1".into(), None)]).unwrap();
    let fields = ["t".to_string()];
    let stopped = index.term_vectors(&docs[0], &fields, ALL, &|| true);
    assert!(stopped.is_err());
    assert!(
        index
            .term_vectors(&json!({"unknown":"x"}), &fields, ALL, &|| false)
            .is_err()
    );
}
