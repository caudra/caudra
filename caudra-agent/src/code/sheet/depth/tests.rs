use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::PathBuf;

use ironcalc::base::Model;
use ironcalc::base::cf_types::{CfRule, ConditionalFormatting};
use ironcalc::base::types::DefinedName;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use test_case::test_case;

use super::*;

/// The formulas the web viewer's estimate is checked against too, each with the depth found here.
const VECTORS: &str = include_str!("../../../../testdata/formula-depth.json");
const VECTORS_PATH: &str = "testdata/formula-depth.json";
/// Set to write the depths found here into [`VECTORS`] in place of checking them.
const BLESS_ENV: &str = "CAUDRA_SHEET_DEPTH_BLESS";
const UNBOUNDED: &str = "unbounded";
const SHEETS: [&str; 3] = ["Q1", "My Sheet", "Data"];
const DATA: u32 = 2;
const ROW: i32 = 1;
const COLUMN: i32 = 4;

#[derive(Deserialize, Serialize)]
struct Vector {
    text: String,
    names: BTreeMap<String, String>,
    depth: Value,
}

/// A workbook with the sheets of [`SHEETS`] and `names`, as a file holds them, which IronCalc
/// would refuse to add when they are no LAMBDA or reference, and `text` typed in `Data!D1`,
/// uncomputed.
fn typed<'a>(
    text: &str,
    names: impl IntoIterator<Item = (&'a String, &'a String)>,
) -> Model<'static> {
    let mut model = Model::new_empty("depth", "en", "UTC", "en").unwrap();
    model.rename_sheet_by_index(0, SHEETS[0]).unwrap();
    for sheet in &SHEETS[1..] {
        model.add_sheet(sheet).unwrap();
    }
    let mut workbook = model.workbook.clone();
    for (name, formula) in names {
        workbook.defined_names.push(DefinedName {
            name: name.clone(),
            formula: formula.trim_start_matches(FORMULA_START).to_owned(),
            sheet_id: None,
        });
    }
    let mut model = Model::from_workbook(workbook, "en").unwrap();
    model
        .set_user_input(DATA, ROW, COLUMN, text.to_owned())
        .unwrap();
    model
}

fn depth_of(text: &str, names: &BTreeMap<String, String>) -> Depth {
    of_cell(&typed(text, names), DATA, ROW, COLUMN)
}

fn sum(terms: usize) -> String {
    format!("={}", vec!["1"; terms].join("+"))
}

fn nested(levels: usize, open: &str, close: &str) -> String {
    format!("={}1{}", open.repeat(levels), close.repeat(levels))
}

#[test_case("=1", Depth::Bounded(1) ; "a_number")]
#[test_case("=1+1", Depth::Bounded(2) ; "a_sum")]
#[test_case("=-1", Depth::Bounded(2) ; "a_sign")]
#[test_case("=SUM(1)", Depth::Bounded(9) ; "a_function")]
#[test_case("=LAMBDA(x,x)(1)", Depth::Bounded(10) ; "a_lambda_called_where_it_is_written")]
#[test_case(&sum(400), Depth::Bounded(400) ; "a_sum_of_400_terms_at_the_bound")]
#[test_case(&sum(401), Depth::Bounded(401) ; "a_sum_of_401_terms_past_it")]
#[test_case(&nested(49, "IF(1,", ",0)"), Depth::Bounded(393) ; "functions_nested_49_deep")]
#[test_case(&nested(64, "IF(1,", ",0)"), Depth::Bounded(513) ; "functions_nested_64_deep")]
#[test_case("=LET(f,LAMBDA(x,x+1),f(1))", Depth::Bounded(20) ; "a_call_adds_the_depth_of_the_lambda_let_binds")]
#[test_case("=LET(f,LAMBDA(x,x+1),MAP(A1:A3,f))", Depth::Bounded(20) ; "a_lambda_slot_adds_the_depth_of_the_lambda_let_binds")]
#[test_case("=LET(f,LAMBDA(n,f(n)),1)", Depth::Unbounded ; "a_let_variable_called_in_its_own_value")]
#[test_case("=LET(f,1,f(1))", Depth::Unbounded ; "a_let_variable_bound_to_no_lambda")]
#[test_case("=LAMBDA(g,g(1))(LAMBDA(x,x))", Depth::Unbounded ; "a_call_through_a_parameter")]
#[test_case("=LET(f,LAMBDA(x,x),LAMBDA(f,f(1))(1))", Depth::Unbounded ; "a_parameter_hides_the_let_variable")]
#[test_case("=LET(f,LAMBDA(x,MAP(x,f)),f(1))", Depth::Unbounded ; "a_let_variable_in_a_lambda_slot_of_its_own_value")]
#[test_case("=MAP(A1:A3,IF(1,LAMBDA(x,x)))", Depth::Unbounded ; "a_lambda_slot_holding_what_returns_a_lambda")]
#[test_case("=Q(1)", Depth::Bounded(9) ; "a_call_of_no_name_the_workbook_has")]
#[test_case("=LET(_xlop.f,LAMBDA(x,x+1),_xlop.f(1))", Depth::Bounded(20) ; "a_let_variable_keeps_the_prefix_it_is_declared_with")]
#[test_case("=LET(_xlop.f,LAMBDA(n,IF(n=0,0,1+_xlop.f(n-1))),_xlop.f(200))", Depth::Unbounded ; "a_prefixed_let_variable_called_in_its_own_value")]
#[test_case("=LET(_xlop.f,LAMBDA(x,MAP(x,_xlop.f)),_xlop.f(1))", Depth::Unbounded ; "a_prefixed_let_variable_in_a_lambda_slot_of_its_own_value")]
#[test_case("=LET(_xlpm._xlop.f,LAMBDA(n,IF(n=0,0,1+_xlpm._xlop.f(n-1))),_xlop.f(200))", Depth::Unbounded ; "a_let_variable_whose_xlpm_prefix_the_parser_drops")]
#[test_case("=LET(f,LAMBDA(x,x+1),_xlop.f(1))", Depth::Bounded(17) ; "a_prefixed_call_misses_a_let_variable_declared_without_it")]
fn a_formula_weighs_what_its_evaluation_costs(text: &str, expected: Depth) {
    assert_eq!(depth_of(text, &BTreeMap::new()), expected);
}

fn names(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, formula)| ((*name).to_owned(), (*formula).to_owned()))
        .collect()
}

/// `L_1` calling `L_2` and on to `L_count`, which returns its argument plus one.
fn chain(count: usize) -> BTreeMap<String, String> {
    (1..=count)
        .map(|at| {
            let body = match at == count {
                true => "x+1".to_owned(),
                false => format!("L_{}(x)+1", at + 1),
            };
            (format!("L_{at}"), format!("=LAMBDA(x,{body})"))
        })
        .collect()
}

#[test_case("=X(1)", &names(&[("X", "=LAMBDA(n,n+1)")]), Depth::Bounded(12) ; "a_named_lambda_adds_its_depth")]
#[test_case("=X", &names(&[("X", &sum(8))]), Depth::Bounded(9) ; "a_defined_name_adds_the_depth_of_its_formula")]
#[test_case("=x(1)", &names(&[("X", "=LAMBDA(n,n+1)")]), Depth::Bounded(12) ; "names_match_in_any_case")]
#[test_case("=X(5)", &names(&[("X", "=LAMBDA(n,IF(n=0,0,1+X(n-1)))")]), Depth::Unbounded ; "a_name_calling_itself")]
#[test_case("=X(5)", &names(&[("X", "=LAMBDA(n,Y(n))"), ("Y", "=LAMBDA(n,X(n))")]), Depth::Unbounded ; "names_calling_each_other")]
#[test_case("=MAP(A1:A3,X)", &names(&[("X", "=LAMBDA(n,MAP(n,X))")]), Depth::Unbounded ; "a_name_in_a_lambda_slot_of_its_own_formula")]
#[test_case("=L_1(1)", &chain(MAX_LAMBDA_NAME_CHAIN), Depth::Bounded(705) ; "a_chain_of_names_at_the_limit")]
#[test_case("=L_1(1)", &chain(MAX_LAMBDA_NAME_CHAIN + 1), Depth::Unbounded ; "a_chain_of_names_past_the_limit")]
fn a_call_of_a_defined_name_adds_the_depth_of_its_lambda(
    text: &str,
    names: &BTreeMap<String, String>,
    expected: Depth,
) {
    assert_eq!(depth_of(text, names), expected);
}

#[test_case(MAX_LAMBDA_NAME_CHAIN, Depth::Bounded(705) ; "at_the_limit")]
#[test_case(MAX_LAMBDA_NAME_CHAIN + 1, Depth::Unbounded ; "past_the_limit")]
fn a_chain_of_names_measured_from_its_end_keeps_its_length(count: usize, expected: Depth) {
    let model = typed("=L_1(1)", &chain(count));
    let (_, mut depths) = measuring(&model);
    for at in (1..=count).rev() {
        let name = format!("L_{at}");
        let index = model
            .workbook
            .defined_names
            .iter()
            .position(|defined| defined.name == name)
            .unwrap();
        depths.definition(index);
    }
    let formula = model.workbook.worksheets[DATA as usize]
        .cell(ROW, COLUMN)
        .and_then(|cell| cell.get_formula())
        .unwrap();
    assert_eq!(
        depths.of(&model.parsed_formulas[DATA as usize][formula as usize].0),
        expected
    );
}

#[test]
fn a_name_local_to_one_sheet_is_refused_apart_from_its_namesake_on_another() {
    let mut workbook = typed("=1", &BTreeMap::new()).workbook;
    let sheet_ids: Vec<u32> = workbook
        .worksheets
        .iter()
        .map(|sheet| sheet.sheet_id)
        .collect();
    for (sheet_id, formula) in [
        (sheet_ids[0], "LAMBDA(n,IF(n=0,0,1+Deep(n-1)))"),
        (sheet_ids[DATA as usize], "LAMBDA(n,n+1)"),
    ] {
        workbook.defined_names.push(DefinedName {
            name: "Deep".to_owned(),
            formula: formula.to_owned(),
            sheet_id: Some(sheet_id),
        });
    }
    let model = Model::from_workbook(workbook, "en").unwrap();
    assert_eq!(
        refused(&model),
        vec![Refused::Name {
            name: "Deep".to_owned(),
            sheet_id: Some(sheet_ids[0]),
        }]
    );
}

#[test]
fn the_shared_vectors_hold_the_depths_found_here() {
    let mut vectors: Vec<Vector> = serde_json::from_str(VECTORS).unwrap();
    for vector in &mut vectors {
        vector.depth = match depth_of(&vector.text, &vector.names) {
            Depth::Bounded(depth) => Value::from(depth),
            Depth::Unbounded => Value::from(UNBOUNDED),
        };
    }
    let lines: Vec<String> = vectors
        .iter()
        .map(|vector| serde_json::to_string(vector).unwrap())
        .collect();
    let written = format!("[\n{}\n]\n", lines.join(",\n"));
    if env::var_os(BLESS_ENV).is_some() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(VECTORS_PATH);
        fs::write(path, written).unwrap();
        return;
    }
    assert_eq!(
        written, VECTORS,
        "run with {BLESS_ENV}=1 to write the depths found"
    );
}

#[test]
fn every_refused_formula_of_a_workbook_is_found() {
    let mut model = typed(
        &sum(401),
        &names(&[
            ("Deep", "=LAMBDA(n,IF(n=0,0,1+Deep(n-1)))"),
            ("Shallow", "=LAMBDA(n,n+1)"),
        ]),
    );
    model
        .set_user_input(DATA, ROW + 1, COLUMN, sum(400))
        .unwrap();
    model
        .set_user_input(DATA, ROW + 2, COLUMN, "=Deep(3)".to_owned())
        .unwrap();
    model
        .set_user_input(DATA, ROW + 3, COLUMN, "=Shallow(3)".to_owned())
        .unwrap();
    let mut workbook = model.workbook.clone();
    workbook.worksheets[DATA as usize]
        .conditional_formatting
        .push(ConditionalFormatting {
            range: "D1:D3".to_owned(),
            cf_rule: CfRule::Formula {
                formula: format!("{}=1", sum(401)),
                dxf_id: 0,
                stop_if_true: false,
            },
            priority: 1,
        });
    let model = Model::from_workbook(workbook, "en").unwrap();
    assert_eq!(
        refused(&model),
        vec![
            Refused::Name {
                name: "Deep".to_owned(),
                sheet_id: None,
            },
            Refused::Cell {
                sheet: DATA,
                row: ROW,
                column: COLUMN,
            },
            Refused::Cell {
                sheet: DATA,
                row: ROW + 2,
                column: COLUMN,
            },
            Refused::Format {
                sheet: DATA,
                index: 0,
            },
        ]
    );
}
