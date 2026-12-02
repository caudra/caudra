use std::time::Duration;

use caudra_graph::{Diff, Document, Fields, Kind, Mode, Record, Value};
use caudra_graph_index::{
    Applied, Change, Direction, Filter, GrafeoIndex, GraphIndex, Hop, IndexError, Neighbors, Paths,
    Query, Step, Way,
};
use test_case::test_case;

const RESEARCH: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../caudra-graph/tests/fixtures/research-eu-ai-act.cgraph"
));
const MUSEUM: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../caudra-graph/tests/fixtures/museum.cgraph"
));
const LOOPS: &str = concat!(
    "{\"cgraph\":0}\n",
    "{\"kind\":\"object\",\"id\":\"o_a\",\"label\":\"Alpha\"}\n",
    "{\"kind\":\"object\",\"id\":\"o_b\",\"label\":\"Beta\"}\n",
    "{\"kind\":\"object\",\"id\":\"o_c\",\"label\":\"Gamma\"}\n",
    "{\"kind\":\"link\",\"id\":\"l_1\",\"from\":\"o_a\",\"to\":\"o_b\",\"type\":\"lt:x/knows\"}\n",
    "{\"kind\":\"link\",\"id\":\"l_2\",\"from\":\"o_a\",\"to\":\"o_b\",\"type\":\"lt:x/knows\"}\n",
    "{\"kind\":\"link\",\"id\":\"l_3\",\"from\":\"o_a\",\"to\":\"o_a\",\"type\":\"lt:x/likes\"}\n",
    "{\"kind\":\"link\",\"id\":\"l_4\",\"from\":\"o_c\",\"to\":\"o_b\",\"type\":\"lt:x/knows\"}\n",
);
/// A direct link from Alpha to Gamma, one back, and two parallel links through Beta.
const ROUTES: &str = concat!(
    "{\"cgraph\":0}\n",
    "{\"kind\":\"object\",\"id\":\"o_a\",\"label\":\"Alpha\"}\n",
    "{\"kind\":\"object\",\"id\":\"o_b\",\"label\":\"Beta\"}\n",
    "{\"kind\":\"object\",\"id\":\"o_c\",\"label\":\"Gamma\"}\n",
    "{\"kind\":\"link\",\"id\":\"l_1\",\"from\":\"o_a\",\"to\":\"o_b\",\"type\":\"lt:x/knows\"}\n",
    "{\"kind\":\"link\",\"id\":\"l_2\",\"from\":\"o_a\",\"to\":\"o_b\",\"type\":\"lt:x/likes\"}\n",
    "{\"kind\":\"link\",\"id\":\"l_3\",\"from\":\"o_b\",\"to\":\"o_c\",\"type\":\"lt:x/knows\"}\n",
    "{\"kind\":\"link\",\"id\":\"l_4\",\"from\":\"o_a\",\"to\":\"o_c\",\"type\":\"lt:x/knows\"}\n",
    "{\"kind\":\"link\",\"id\":\"l_5\",\"from\":\"o_c\",\"to\":\"o_a\",\"type\":\"lt:x/knows\"}\n",
    "{\"kind\":\"link\",\"id\":\"l_6\",\"from\":\"o_a\",\"to\":\"o_a\",\"type\":\"lt:x/likes\"}\n",
);
const KNOWS: &str = "lt:x/knows";
const LIKES: &str = "lt:x/likes";
const OBJECT_ROWS: &str =
    "MATCH (o:Object) RETURN o.id, labels(o), o.label, o.aliases ORDER BY o.id";
const LINK_ROWS: &str =
    "MATCH (a)-[l]->(b) RETURN l.id, type(l), a.id, b.id, l.status ORDER BY l.id";

fn document(bytes: &[u8]) -> Document {
    Document::parse(bytes).unwrap().document
}

fn rows(index: &GrafeoIndex, gql: &str) -> String {
    index.query(&Query::new(gql)).unwrap().rows
}

fn step(start: &str, link: &str, link_type: &str, way: Way, end: &str) -> Step {
    Step {
        start: start.into(),
        link: link.into(),
        link_type: link_type.into(),
        way,
        end: end.into(),
    }
}

fn hop(origin: &str, depth: usize, step: Step) -> Hop {
    Hop {
        origin: origin.into(),
        depth,
        step,
    }
}

fn neighbors(index: &GrafeoIndex, id: &str, filter: Filter<'_>, depth: usize) -> Vec<Hop> {
    let ids = [id.to_owned()];
    let request = Neighbors {
        ids: &ids,
        filter,
        depth,
        limit: usize::MAX,
    };
    index.neighbors(&request).unwrap().items
}

fn edited(record: &Record, edits: &[(&str, Value)]) -> Record {
    let mut fields = record.fields().clone();
    for (name, value) in edits {
        fields.insert((*name).to_owned(), value.clone());
    }
    Record::new(record.kind().clone(), record.id(), fields).unwrap()
}

fn text(value: &str) -> Value {
    Value::String(value.into())
}

fn texts(values: &[&str]) -> Value {
    Value::Array(values.iter().map(|value| text(value)).collect())
}

fn new_record(kind: Kind, id: &str, fields: &[(&str, Value)]) -> Record {
    let fields: Fields = fields
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();
    Record::new(kind, id, fields).unwrap()
}

#[test_case(RESEARCH, 213, 232 ; "research")]
#[test_case(MUSEUM, 4, 3 ; "museum")]
fn builds_objects_and_links_only(bytes: &[u8], objects: usize, links: usize) {
    let index = GrafeoIndex::build(&document(bytes)).unwrap();
    assert_eq!(
        rows(&index, "MATCH (n) RETURN count(n)"),
        format!("[[{objects}]]")
    );
    assert_eq!(
        rows(&index, "MATCH ()-[l]->() RETURN count(l)"),
        format!("[[{links}]]")
    );
}

#[test]
fn objects_carry_type_labels_and_short_prop_names() {
    let index = GrafeoIndex::build(&document(MUSEUM)).unwrap();
    assert_eq!(
        rows(&index, "MATCH (p:Person) RETURN p.label ORDER BY p.label"),
        r#"[["Ada"],["Ben"],["Cam"]]"#
    );
    assert_eq!(
        rows(&index, "MATCH (o:Object)-[:donor]->(p) RETURN o.site, p.id"),
        r#"[["Main Hall","o_ada"]]"#
    );
}

#[test]
fn params_bind() {
    let index = GrafeoIndex::build(&document(MUSEUM)).unwrap();
    let mut query = Query::new("MATCH (o:Object) WHERE o.id = $id RETURN o.label");
    query.params.insert("id".into(), text("o_ben"));
    assert_eq!(index.query(&query).unwrap().rows, r#"[["Ben"]]"#);
}

#[test_case("INSERT (:Object {id: 'o_x'})" ; "insert")]
#[test_case("MATCH (o:Object) SET o.label = 'x'" ; "set")]
#[test_case("MATCH (o:Object) DETACH DELETE o" ; "delete")]
#[test_case("CREATE GRAPH other" ; "create graph")]
fn writes_are_refused(gql: &str) {
    let index = GrafeoIndex::build(&document(MUSEUM)).unwrap();
    assert_eq!(index.query(&Query::new(gql)), Err(IndexError::Write));
    assert_eq!(rows(&index, "MATCH (o:Object) RETURN count(o)"), "[[4]]");
}

#[test_case("START TRANSACTION" ; "start")]
#[test_case("COMMIT" ; "commit")]
#[test_case("ROLLBACK" ; "rollback")]
fn transactions_are_refused(gql: &str) {
    let index = GrafeoIndex::build(&document(MUSEUM)).unwrap();
    assert_eq!(index.query(&Query::new(gql)), Err(IndexError::Transaction));
}

#[test]
fn runaway_queries_time_out() {
    let index = GrafeoIndex::build(&document(RESEARCH)).unwrap();
    let mut query = Query::new("MATCH (a), (b), (c), (d) RETURN count(*)");
    query.timeout = Duration::from_millis(1);
    assert_eq!(index.query(&query), Err(IndexError::Timeout(1)));
}

#[test]
fn rows_stop_at_the_row_cap() {
    let index = GrafeoIndex::build(&document(RESEARCH)).unwrap();
    let mut query = Query::new("MATCH (o:Object) RETURN o.id ORDER BY o.id");
    query.max_rows = 2;
    let output = index.query(&query).unwrap();
    assert_eq!(output.columns, ["o.id"]);
    assert_eq!(output.rows, r#"[["o_act"],["o_agreement"]]"#);
    assert_eq!(
        (output.returned, output.row_count, output.truncated),
        (2, 213, true)
    );
}

#[test]
fn rows_stop_whole_at_the_byte_cap() {
    let index = GrafeoIndex::build(&document(RESEARCH)).unwrap();
    let mut query = Query::new("MATCH (o:Object) RETURN o.id ORDER BY o.id");
    query.max_bytes = 30;
    let output = index.query(&query).unwrap();
    assert_eq!(output.rows, r#"[["o_act"],["o_agreement"]]"#);
    assert_eq!((output.returned, output.truncated), (2, true));
}

#[test]
fn neighbors_keep_self_loops_parallel_links_and_direction() {
    let index = GrafeoIndex::build(&document(LOOPS.as_bytes())).unwrap();
    assert_eq!(
        neighbors(&index, "o_a", Filter::any(Direction::Both), 2),
        [
            hop("o_a", 1, step("o_a", "l_1", KNOWS, Way::Out, "o_b")),
            hop("o_a", 1, step("o_a", "l_2", KNOWS, Way::Out, "o_b")),
            hop("o_a", 1, step("o_a", "l_3", LIKES, Way::Out, "o_a")),
            hop("o_a", 2, step("o_b", "l_4", KNOWS, Way::In, "o_c")),
        ]
    );
    assert_eq!(
        neighbors(&index, "o_b", Filter::any(Direction::In), 1),
        [
            hop("o_b", 1, step("o_b", "l_1", KNOWS, Way::In, "o_a")),
            hop("o_b", 1, step("o_b", "l_2", KNOWS, Way::In, "o_a")),
            hop("o_b", 1, step("o_b", "l_4", KNOWS, Way::In, "o_c")),
        ]
    );
}

#[test]
fn neighbors_filter_by_link_type_and_activity() {
    let index = GrafeoIndex::build(&document(LOOPS.as_bytes())).unwrap();
    let via = [LIKES.to_owned()];
    let likes = Filter {
        via: &via,
        ..Filter::any(Direction::Both)
    };
    assert_eq!(
        neighbors(&index, "o_a", likes, 1),
        [hop("o_a", 1, step("o_a", "l_3", LIKES, Way::Out, "o_a"))]
    );
    let active = |link: &str| link != "l_2";
    let current = Filter {
        active: Some(&active),
        ..Filter::any(Direction::Out)
    };
    let links: Vec<String> = neighbors(&index, "o_a", current, 1)
        .into_iter()
        .map(|hop| hop.step.link)
        .collect();
    assert_eq!(links, ["l_1", "l_3"]);
}

#[test]
fn neighbor_pages_count_everything() {
    let index = GrafeoIndex::build(&document(LOOPS.as_bytes())).unwrap();
    let ids = ["o_a".to_owned(), "o_c".to_owned()];
    let request = Neighbors {
        ids: &ids,
        filter: Filter::any(Direction::Both),
        depth: 1,
        limit: 2,
    };
    let page = index.neighbors(&request).unwrap();
    assert_eq!((page.items.len(), page.total, page.truncated), (2, 4, true));
}

#[test]
fn paths_follow_links_both_ways_and_count_parallel_links() {
    let index = GrafeoIndex::build(&document(LOOPS.as_bytes())).unwrap();
    let request = Paths {
        from: "o_c",
        to: "o_a",
        filter: Filter::any(Direction::Both),
        max_hops: 4,
        limit: 1,
    };
    let page = index.paths(&request).unwrap();
    assert_eq!((page.total, page.truncated), (2, true));
    assert_eq!(
        page.items,
        [[
            step("o_c", "l_4", KNOWS, Way::Out, "o_b"),
            step("o_b", "l_1", KNOWS, Way::In, "o_a"),
        ]]
    );
    let forward = Paths {
        filter: Filter::any(Direction::Out),
        ..request
    };
    assert_eq!(index.paths(&forward).unwrap().total, 0);
    let too_far = Paths {
        max_hops: 5,
        ..request
    };
    assert_eq!(index.paths(&too_far), Err(IndexError::Hops(5)));
}

#[test_case(Direction::Out, 3, &[(1, 1), (2, 2)] ; "forward")]
#[test_case(Direction::Both, 4, &[(1, 2), (2, 2)] ; "either_way")]
fn routes_keep_every_parallel_link_and_its_direction(
    direction: Direction,
    total: usize,
    lengths: &[(usize, usize)],
) {
    let index = GrafeoIndex::build(&document(ROUTES.as_bytes())).unwrap();
    let request = Paths {
        from: "o_a",
        to: "o_c",
        filter: Filter::any(direction),
        max_hops: 3,
        limit: usize::MAX,
    };
    let routes = index.routes(&request).unwrap();
    let counted: Vec<(usize, usize)> = routes
        .lengths
        .iter()
        .map(|length| (length.hops, length.total))
        .collect();
    assert_eq!(
        (routes.page.total, counted.as_slice(), routes.exact),
        (total, lengths, true)
    );
    let two_hops = [
        vec![
            step("o_a", "l_1", KNOWS, Way::Out, "o_b"),
            step("o_b", "l_3", KNOWS, Way::Out, "o_c"),
        ],
        vec![
            step("o_a", "l_2", LIKES, Way::Out, "o_b"),
            step("o_b", "l_3", KNOWS, Way::Out, "o_c"),
        ],
    ];
    assert_eq!(&routes.page.items[routes.page.items.len() - 2..], two_hops);
    if direction == Direction::Both {
        assert_eq!(
            routes.page.items[1],
            [step("o_a", "l_5", KNOWS, Way::In, "o_c")]
        );
    }
    let first = index
        .routes(&Paths {
            limit: 1,
            ..request
        })
        .unwrap();
    assert_eq!((first.page.items.len(), first.page.truncated), (1, true));
}

#[test]
fn unknown_ids_are_named() {
    let index = GrafeoIndex::build(&document(LOOPS.as_bytes())).unwrap();
    let ids = ["o_missing".to_owned()];
    let request = Neighbors {
        ids: &ids,
        filter: Filter::any(Direction::Both),
        depth: 1,
        limit: 1,
    };
    assert_eq!(
        index.neighbors(&request),
        Err(IndexError::UnknownObject("o_missing".into()))
    );
}

#[test_case(MUSEUM, "ada", "o_ada" ; "label")]
#[test_case(RESEARCH, "32024R1689", "o_act" ; "identifier")]
fn search_finds_labels_and_identifiers(bytes: &[u8], text: &str, expected: &str) {
    let index = GrafeoIndex::build(&document(bytes)).unwrap();
    let page = index.search(text, 1).unwrap();
    assert_eq!(page.items[0].id, expected);
    assert!(page.total >= 1);
}

#[test]
fn conflicts_are_refused() {
    let bytes = b"{\"cgraph\":0}\n{\"kind\":\"conflict\",\"id\":\"!o_1\"}\n";
    let document = Document::parse_with(bytes, Mode::Inspect).unwrap().document;
    assert_eq!(
        GrafeoIndex::build(&document).err(),
        Some(IndexError::Conflict("!o_1".into()))
    );
}

#[test]
fn a_patched_index_answers_as_a_rebuilt_one() {
    let old = document(RESEARCH);
    let mut records: Vec<Record> = old
        .records()
        .iter()
        .filter(|record| !["o_art_2", "l_0005"].contains(&record.id()))
        .map(|record| match record.id() {
            "o_agreement" => edited(
                record,
                &[
                    ("label", text("Omnibus agreement")),
                    ("aliases", texts(&["omnibus deal"])),
                    ("types", texts(&["t:local/Provision"])),
                ],
            ),
            "l_0001" => edited(
                record,
                &[("to", text("o_ai_desk")), ("status", text("proposed"))],
            ),
            _ => record.clone(),
        })
        .collect();
    records.push(new_record(
        Kind::Object,
        "o_ai_desk",
        &[
            ("label", text("Coordination desk")),
            ("types", texts(&["t:research/Organisation"])),
        ],
    ));
    records.push(new_record(
        Kind::Link,
        "l_office",
        &[
            ("from", text("o_ai_desk")),
            ("to", text("o_act")),
            ("type", text("lt:research/part_of")),
        ],
    ));
    let new = Document::new(old.manifest().clone(), records).unwrap();
    let mut patched = GrafeoIndex::build(&old).unwrap();
    let diff = Diff::new(&old, &new);
    assert_eq!(
        patched.apply(&new, &Change::from_diff(&diff)),
        Ok(Applied::Incremental)
    );
    let rebuilt = GrafeoIndex::build(&new).unwrap();
    for gql in [OBJECT_ROWS, LINK_ROWS] {
        assert_eq!(rows(&patched, gql), rows(&rebuilt, gql));
    }
    for id in ["o_act", "o_ai_desk", "o_cpt_I", "o_agreement"] {
        assert_eq!(
            neighbors(&patched, id, Filter::any(Direction::Both), 2),
            neighbors(&rebuilt, id, Filter::any(Direction::Both), 2)
        );
    }
    for text in ["omnibus", "desk", "article"] {
        assert_eq!(patched.search(text, 20), rebuilt.search(text, 20));
    }
}

#[test]
fn a_schema_rename_rebuilds() {
    let old = document(MUSEUM);
    let mut records = old.records().to_vec();
    records.push(new_record(Kind::Type, "t:other/Person", &[]));
    let new = Document::new(old.manifest().clone(), records).unwrap();
    let mut index = GrafeoIndex::build(&old).unwrap();
    let diff = Diff::new(&old, &new);
    assert_eq!(
        index.apply(&new, &Change::from_diff(&diff)),
        Ok(Applied::Rebuilt)
    );
    assert_eq!(
        rows(&index, "MATCH (p:`t:research/Person`) RETURN count(p)"),
        "[[3]]"
    );
}
