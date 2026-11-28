//! A document keeps its tree in one guest instance; when the pool replaces that instance, the
//! next call that needs the tree parses the source again elsewhere and answers the same.

use workcell_syntax_runtime::{
    Document, Grammar, InputEdit, ParseOptions, Point, Query, QueryOptions, RuntimeOptions,
    SyntaxError, SyntaxRuntime,
};

const SOURCE: &str = "{\"a\": [1, 2], \"b\": null}";
const EDITED: &str = "{\"a\": [1, 2], \"c\": null}";
const EDIT_AT: usize = 15;
const QUERY: &str = "(pair key: (string) @key)";
/// Few enough that every second call lands on a fresh instance.
const CALLS_PER_INSTANCE: u32 = 2;
const ROUNDS: usize = 6;
const KEYS: usize = 2;

fn runtime() -> SyntaxRuntime {
    SyntaxRuntime::new(RuntimeOptions {
        max_calls_per_instance: CALLS_PER_INSTANCE,
        max_instances: 1,
        ..RuntimeOptions::default()
    })
    .expect("the runtime starts")
}

fn keys(document: &Document, query: &Query) -> Result<Vec<String>, SyntaxError> {
    Ok(document
        .matches(query, document.root_node(), &QueryOptions::default())?
        .iter()
        .flat_map(|matched| matched.captures().to_vec())
        .map(|capture| {
            capture
                .node
                .utf8_text(document.source())
                .expect("utf-8")
                .to_owned()
        })
        .collect())
}

#[test]
fn a_document_survives_its_instance_being_replaced() {
    let runtime = runtime();
    let language = runtime.language(Grammar::Json).expect("json");
    let query = runtime
        .query(Grammar::Json, QUERY)
        .expect("the query compiles");
    let document = Document::parse(
        &runtime,
        &language,
        SOURCE.as_bytes(),
        &ParseOptions::default(),
    )
    .expect("the guest parses");
    let sexp = document.to_sexp(document.root_node()).expect("sexp");
    for _ in 0..ROUNDS {
        assert_eq!(document.to_sexp(document.root_node()).as_ref(), Ok(&sexp));
        assert_eq!(keys(&document, &query).map(|keys| keys.len()), Ok(KEYS));
    }
    assert!(runtime.live_instances() <= 1);
}

#[test]
fn an_edit_reparses_against_the_kept_tree_or_from_scratch() {
    let runtime = runtime();
    let language = runtime.language(Grammar::Json).expect("json");
    let query = runtime
        .query(Grammar::Json, QUERY)
        .expect("the query compiles");
    for rounds_before_edit in 0..CALLS_PER_INSTANCE as usize + 1 {
        let mut document = Document::parse(
            &runtime,
            &language,
            SOURCE.as_bytes(),
            &ParseOptions::default(),
        )
        .expect("the guest parses");
        for _ in 0..rounds_before_edit {
            keys(&document, &query).expect("the query runs");
        }
        let edit = InputEdit {
            start_byte: EDIT_AT,
            old_end_byte: EDIT_AT + 1,
            new_end_byte: EDIT_AT + 1,
            start_position: Point::new(0, EDIT_AT),
            old_end_position: Point::new(0, EDIT_AT + 1),
            new_end_position: Point::new(0, EDIT_AT + 1),
        };
        document
            .edit(&edit, EDITED.as_bytes(), &ParseOptions::default())
            .expect("the guest reparses");
        assert_eq!(
            keys(&document, &query),
            Ok(vec!["\"a\"".to_owned(), "\"c\"".to_owned()])
        );
    }
}
