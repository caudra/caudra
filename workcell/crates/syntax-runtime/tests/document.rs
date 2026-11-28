//! A document keeps its tree in one guest instance; when the pool replaces that instance, the
//! next call that needs the tree parses the source again elsewhere and answers the same.

#[cfg(debug_assertions)]
use workcell_syntax_runtime::TrapKind;
#[cfg(debug_assertions)]
use workcell_syntax_runtime::fault::{self, Fault};
use workcell_syntax_runtime::{
    Document, Grammar, InputEdit, MAX_KEPT_BYTES, ParseOptions, Point, Query, QueryOptions,
    RuntimeOptions, SyntaxError, SyntaxRuntime,
};

const SOURCE: &str = "{\"a\": [1, 2], \"b\": null}";
const EDITED: &str = "{\"a\": [1, 2], \"c\": null}";
const EDIT_AT: usize = 15;
const QUERY: &str = "(pair key: (string) @key)";
/// Few enough that every second call lands on a fresh instance.
const CALLS_PER_INSTANCE: u32 = 2;
const ROUNDS: usize = 6;
const KEYS: usize = 2;
const DOCUMENTS: usize = 3;
#[cfg(debug_assertions)]
const INCREMENTAL_TRAP: &str = "traps_reparsing_against_a_kept_tree";
#[cfg(debug_assertions)]
const EVERY_TRAP: &str = "traps_every_parse";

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

fn parse_document(runtime: &SyntaxRuntime, source: &str) -> Document {
    let language = runtime.language(Grammar::Json).expect("json");
    Document::parse(
        runtime,
        &language,
        source.as_bytes(),
        &ParseOptions::default(),
    )
    .expect("the guest parses")
}

fn pooled(max_kept_bytes: usize) -> SyntaxRuntime {
    SyntaxRuntime::new(RuntimeOptions {
        max_instances: DOCUMENTS + 1,
        max_kept_bytes,
        ..RuntimeOptions::default()
    })
    .expect("the runtime starts")
}

#[test]
fn documents_gather_on_one_instance_and_other_parses_keep_off_it() {
    let runtime = pooled(MAX_KEPT_BYTES);
    let documents: Vec<Document> = (0..DOCUMENTS)
        .map(|_| parse_document(&runtime, SOURCE))
        .collect();
    assert_eq!(runtime.live_instances(), 1);
    runtime
        .parse(Grammar::Json, SOURCE.as_bytes(), &ParseOptions::default())
        .expect("the guest parses");
    assert_eq!(runtime.live_instances(), 2);
    drop(documents);
}

#[test]
fn a_full_instance_takes_no_more_documents() {
    let runtime = pooled(0);
    let documents: Vec<Document> = (0..DOCUMENTS)
        .map(|_| parse_document(&runtime, SOURCE))
        .collect();
    assert_eq!(runtime.live_instances(), DOCUMENTS);
    drop(documents);
}

fn single_instance() -> SyntaxRuntime {
    SyntaxRuntime::new(RuntimeOptions {
        max_instances: 1,
        ..RuntimeOptions::default()
    })
    .expect("the runtime starts")
}

fn retyped(document: &mut Document, source: &str) -> Result<(), SyntaxError> {
    let old_end = document.source().len();
    let edit = InputEdit {
        start_byte: 0,
        old_end_byte: old_end,
        new_end_byte: source.len(),
        start_position: Point::new(0, 0),
        old_end_position: Point::new(0, old_end),
        new_end_position: Point::new(0, source.len()),
    };
    document.edit(&edit, source.as_bytes(), &ParseOptions::default())
}

#[cfg(debug_assertions)]
#[test]
fn a_trap_reparsing_against_the_kept_tree_reparses_from_scratch() {
    fault::inject(INCREMENTAL_TRAP, Fault::Incremental);
    let runtime = single_instance();
    let query = runtime
        .query(Grammar::Json, QUERY)
        .expect("the query compiles");
    let mut trapping = parse_document(&runtime, SOURCE);
    let bystander = parse_document(&runtime, SOURCE);
    let source = format!("{{\"{INCREMENTAL_TRAP}\": 1}}");
    retyped(&mut trapping, &source).expect("the fresh parse succeeds");
    assert_eq!(trapping.source(), source.as_bytes());
    assert_eq!(
        keys(&trapping, &query),
        Ok(vec![format!("\"{INCREMENTAL_TRAP}\"")])
    );
    assert_eq!(
        keys(&bystander, &query).map(|keys| keys.len()),
        Ok(KEYS),
        "a document whose tree died with the instance parses its source again"
    );
    assert_eq!(runtime.live_instances(), 1);
}

#[cfg(debug_assertions)]
#[test]
fn a_document_whose_edit_keeps_trapping_keeps_its_previous_tree() {
    fault::inject(EVERY_TRAP, Fault::Every);
    let runtime = single_instance();
    let query = runtime
        .query(Grammar::Json, QUERY)
        .expect("the query compiles");
    let mut trapping = parse_document(&runtime, SOURCE);
    let source = format!("{{\"{EVERY_TRAP}\": 1}}");
    assert_eq!(
        retyped(&mut trapping, &source),
        Err(SyntaxError::Trapped {
            kind: TrapKind::Other
        })
    );
    assert_eq!(trapping.source(), SOURCE.as_bytes());
    assert_eq!(keys(&trapping, &query).map(|keys| keys.len()), Ok(KEYS));
    retyped(&mut trapping, EDITED).expect("a source that does not trap parses");
}
