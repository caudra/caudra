use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::PathBuf;

use ironcalc::base::Model;
use ironcalc::base::cf_types::{CfRule, ConditionalFormatting, ValueOperator};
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
/// The depth of a vector IronCalc fails to parse, which it never evaluates.
const UNPARSED: &str = "unparsed";
const SHEETS: [&str; 3] = ["Q1", "My Sheet", "Data"];
const DATA: u32 = 2;
const ROW: i32 = 1;
const COLUMN: i32 = 4;

/// Formulas made from [`GENERATED_SEED`], each with the depth found here, which the web viewer's
/// estimate is checked against as well.
const GENERATED: &str = include_str!("../../../../testdata/formula-depth-generated.json");
const GENERATED_PATH: &str = "testdata/formula-depth-generated.json";
const GENERATED_SEED: u64 = 0x005E_ED0F_DE97;
const GENERATED_COUNT: usize = 600;
const LONGEST_GENERATED_SUM: u64 = 220;
const LETS: [&str; 7] = [
    "LET",
    "let",
    "_xlfn.LET",
    "_xlfn._xlws.LET",
    "_XLFN.Let",
    "_xlpm.LET",
    "_XLPM.let",
];
const LAMBDAS: [&str; 6] = [
    "LAMBDA",
    "Lambda",
    "_xlfn.LAMBDA",
    "_xlfn._xlws.LAMBDA",
    "_xlfn.lambda",
    "_xlpm.Lambda",
];
const VARIABLES: [&str; 8] = [
    "\u{1D453}",
    "f",
    "F",
    "_xlpm.f",
    "_xlop.f",
    "_xlpm._xlop.f",
    "_xlop._xlpm.f",
    "_xlpm._xlpm.f",
];
/// Parameters named `k`, as no function IronCalc knows is, so that a call of one calls it.
const PARAMETERS: [&str; 7] = [
    "k",
    "K",
    "[k]",
    "_xlpm.k",
    "_xlop.k",
    "[_xlpm.k]",
    "_xlpm._xlop.k",
];
const PARAMETER_USES: [&str; 4] = ["k", "K", "_xlpm.k", "_xlop.k"];
const SPACES: [&str; 3] = ["", " ", "\n"];
/// Bodies of the generated LAMBDA, where `{n}` uses its parameter, `{f}` the LET variable,
/// `{sum}` adds ones, and `{groups}` adds parenthesized sums IronCalc writes back without their
/// parentheses.
const BODIES: [&str; 12] = [
    "{n}{groups}",
    "MAP({n},A2)",
    "_xlpm.MAP({n},{f})",
    "IF({n}=0,0,1+{f}({n}-1))",
    "{n}{sum}",
    "MAP({n},{f})",
    "REDUCE(0,{n},{f})",
    "[{n}{sum}]",
    "IF({n},{n}{sum},[{n}])",
    "LET(g,LAMBDA(x,x{sum}),g(g({n})))",
    "{n}({n})",
    "Q[{n}]{sum}",
];
const CALLS: [&str; 6] = [
    "{f}(1)",
    "{f}({f}(1))",
    "{f} (2)",
    "MAP(A1:A3,{f})",
    "{f}(1){groups}",
    "_xlpm.MAP(A1:A3,{f})",
];
const PARAMETER_MARK: &str = "{n}";
const VARIABLE_MARK: &str = "{f}";
const SUM_MARK: &str = "{sum}";
const ONE_MORE: &str = "+1";
const GROUPS_MARK: &str = "{groups}";
const GROUP: &str = "+((((1+1)+1)+1)+1)";
/// How many terms of a generated sum one [`GROUP`] stands for.
const TERMS_PER_GROUP: usize = 2;
const SPLITMIX_GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;
const SPLITMIX_MIXES: [(u32, u64); 2] = [(30, 0xBF58_476D_1CE4_E5B9), (27, 0x94D0_49BB_1331_11EB)];
const SPLITMIX_LAST_SHIFT: u32 = 31;
/// How many defined names the one measured for the count of walks calls.
const CALLED_NAMES: usize = 50;
/// The forms a definition is measured in: as parsed, and as written back and parsed again.
const FORMS: usize = 2;
/// A LET that IronCalc reads as a call of no name the workbook has, and writes back as `let(`,
/// which it reads as LET next time: a LET variable called in its own value.
const WRITTEN_BACK_LET: &str = "_xlpm.LET(f,LAMBDA(n,IF(n=0,0,1+f(n-1))),f(200))";

#[derive(Deserialize, Serialize)]
struct Vector {
    text: String,
    names: BTreeMap<String, String>,
    /// Names defined for the sheet the formula is in alone.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    local: BTreeMap<String, String>,
    /// Names defined for another sheet alone, which the formula can't reach.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    elsewhere: BTreeMap<String, String>,
    depth: Value,
}

/// SplitMix64, so the generated formulas are the same on every run.
struct Seeded(u64);

impl Seeded {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(SPLITMIX_GAMMA);
        let [first, second] = SPLITMIX_MIXES;
        let mixed = (self.0 ^ (self.0 >> first.0)).wrapping_mul(first.1);
        let mixed = (mixed ^ (mixed >> second.0)).wrapping_mul(second.1);
        mixed ^ (mixed >> SPLITMIX_LAST_SHIFT)
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[(self.next() % items.len() as u64) as usize]
    }
}

/// A workbook with the sheets of [`SHEETS`] and `names`, as a file holds them, which IronCalc
/// would refuse to add when they are no LAMBDA or reference, and `text` typed in `Data!D1`,
/// uncomputed.
fn typed<'a>(
    text: &str,
    names: impl IntoIterator<Item = (&'a String, &'a String)>,
) -> Model<'static> {
    typed_with_scoped(text, names, [], [])
}

/// [`typed`], with `local` defined for the sheet [`DATA`] alone and `elsewhere` for the first
/// sheet alone.
fn typed_with_scoped<'a>(
    text: &str,
    names: impl IntoIterator<Item = (&'a String, &'a String)>,
    local: impl IntoIterator<Item = (&'a String, &'a String)>,
    elsewhere: impl IntoIterator<Item = (&'a String, &'a String)>,
) -> Model<'static> {
    let mut model = Model::new_empty("depth", "en", "UTC", "en").unwrap();
    model.rename_sheet_by_index(0, SHEETS[0]).unwrap();
    for sheet in &SHEETS[1..] {
        model.add_sheet(sheet).unwrap();
    }
    let mut workbook = model.workbook.clone();
    let local_id = workbook.worksheets[DATA as usize].sheet_id;
    let elsewhere_id = workbook.worksheets[0].sheet_id;
    let scoped = names
        .into_iter()
        .map(|named| (named, None))
        .chain(local.into_iter().map(|named| (named, Some(local_id))))
        .chain(
            elsewhere
                .into_iter()
                .map(|named| (named, Some(elsewhere_id))),
        );
    for ((name, formula), sheet_id) in scoped {
        workbook.defined_names.push(DefinedName {
            name: name.clone(),
            formula: formula.trim_start_matches(FORMULA_START).to_owned(),
            sheet_id,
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

/// The depth of `vector` as typed, and as IronCalc writes it back and parses it again, its local
/// names defined for the sheet it is typed in and those `elsewhere` for another.
fn vector_depth(vector: &Vector) -> Value {
    let model = typed_with_scoped(
        &vector.text,
        &vector.names,
        &vector.local,
        &vector.elsewhere,
    );
    let formula = model.workbook.worksheets[DATA as usize]
        .cell(ROW, COLUMN)
        .and_then(|cell| cell.get_formula())
        .unwrap();
    if let Node::ParseErrorKind { .. } = *model.parsed_formulas[DATA as usize][formula as usize].0 {
        return Value::from(UNPARSED);
    }
    match of_cell(&model, DATA, ROW, COLUMN) {
        Depth::Bounded(depth) => Value::from(depth),
        Depth::Unbounded => Value::from(UNBOUNDED),
    }
}

/// `vectors` with the depths found here, written to `path` under [`BLESS_ENV`] and checked
/// against `stored` otherwise.
fn check_vectors(mut vectors: Vec<Vector>, stored: &str, path: &str) {
    for vector in &mut vectors {
        vector.depth = vector_depth(vector);
    }
    let lines: Vec<String> = vectors
        .iter()
        .map(|vector| serde_json::to_string(vector).unwrap())
        .collect();
    let written = format!("[\n{}\n]\n", lines.join(",\n"));
    if env::var_os(BLESS_ENV).is_some() {
        fs::write(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path),
            written,
        )
        .unwrap();
        return;
    }
    assert_eq!(
        written, stored,
        "run with {BLESS_ENV}=1 to write the depths found"
    );
}

/// A LET binding a LAMBDA and calling it, spelled each time with other prefixes, case, spaces,
/// brackets, names past the Basic Multilingual Plane, parentheses IronCalc drops when it writes
/// the formula back, and bodies, from [`GENERATED_SEED`].
fn generated() -> Vec<Vector> {
    let mut seeded = Seeded(GENERATED_SEED);
    (0..GENERATED_COUNT)
        .map(|_| {
            let terms = (seeded.next() % LONGEST_GENERATED_SUM) as usize;
            let variable = seeded.pick(&VARIABLES);
            let used = seeded.pick(&VARIABLES);
            let parameter_use = seeded.pick(&PARAMETER_USES);
            let body = seeded
                .pick(&BODIES)
                .replace(PARAMETER_MARK, parameter_use)
                .replace(VARIABLE_MARK, used)
                .replace(SUM_MARK, &ONE_MORE.repeat(terms))
                .replace(GROUPS_MARK, &GROUP.repeat(terms / TERMS_PER_GROUP));
            let call = seeded
                .pick(&CALLS)
                .replace(VARIABLE_MARK, seeded.pick(&VARIABLES))
                .replace(GROUPS_MARK, &GROUP.repeat(terms / TERMS_PER_GROUP));
            let [a, b, c, d] = [(); 4].map(|()| seeded.pick(&SPACES));
            let text = format!(
                "={}({a}{variable}{b},{c}{}({a}{}{b},{c}{body}{d}){d},{a}{call}{b})",
                seeded.pick(&LETS),
                seeded.pick(&LAMBDAS),
                seeded.pick(&PARAMETERS),
            );
            Vector {
                text,
                names: BTreeMap::new(),
                local: BTreeMap::new(),
                elsewhere: BTreeMap::new(),
                depth: Value::Null,
            }
        })
        .collect()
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
#[test_case(&format!("=LET({},4,5)", &sum(401)[1..]), Depth::Bounded(409) ; "a_let_declaration_counts_as_deep_as_it_is_written")]
#[test_case(&format!("=LET(v,1,IF(FALSE,_xlfn.lambda({},0),1))", &sum(401)[1..]), Depth::Bounded(425) ; "a_declaration_a_file_lambda_cannot_bind_counts_as_deep_as_it_is_written")]
#[test_case(&format!("=1{}", "+((((1+1)+1)+1)+1)".repeat(385)), Depth::Bounded(1926) ; "parentheses_ironcalc_drops_when_it_writes_the_formula_back")]
#[test_case(&format!("={WRITTEN_BACK_LET}"), Depth::Unbounded ; "a_call_ironcalc_reads_as_let_once_written_back")]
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
    check_vectors(
        serde_json::from_str(VECTORS).unwrap(),
        VECTORS,
        VECTORS_PATH,
    );
}

#[test]
fn the_generated_vectors_hold_the_depths_found_here() {
    check_vectors(generated(), GENERATED, GENERATED_PATH);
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

/// A workbook of [`typed`] `=1` with `formats` on the sheet [`DATA`], as IronCalc builds it.
fn formatted(names: &BTreeMap<String, String>, formats: Vec<CfRule>) -> Model<'static> {
    let mut workbook = typed("=1", names).workbook;
    workbook.worksheets[DATA as usize]
        .conditional_formatting
        .extend(formats.into_iter().map(|cf_rule| ConditionalFormatting {
            range: "D1".to_owned(),
            cf_rule,
            priority: 1,
        }));
    Model::from_workbook(workbook, "en").unwrap()
}

#[test]
fn a_conditional_formats_operand_is_measured_trimmed_as_ironcalc_evaluates_it() {
    let model = formatted(
        &BTreeMap::new(),
        vec![CfRule::CellIs {
            operator: ValueOperator::Equal,
            formula: format!(" {}", sum(401)),
            formula2: None,
            dxf_id: 0,
            stop_if_true: false,
        }],
    );
    assert_eq!(
        refused(&model),
        [Refused::Format {
            sheet: DATA,
            index: 0
        }]
    );
}

#[test]
fn a_defined_name_is_measured_as_ironcalc_writes_it_back() {
    let model = typed("=1", &names(&[("Recurses", WRITTEN_BACK_LET)]));
    assert_eq!(
        refused(&model),
        [Refused::Name {
            name: "Recurses".to_owned(),
            sheet_id: None
        }]
    );
}

#[test]
fn a_definition_is_walked_at_most_twice_however_many_names_it_calls() {
    let mut called: Vec<(String, String)> = (0..CALLED_NAMES)
        .map(|at| (format!("Leaf_{at}"), "=LAMBDA(x,x+1)".to_owned()))
        .collect();
    let calls: Vec<String> = called
        .iter()
        .map(|(name, _)| format!("{name}(x)"))
        .collect();
    called.push(("Top".to_owned(), format!("=LAMBDA(x,{})", calls.join("+"))));
    let called: BTreeMap<String, String> = called.into_iter().collect();
    let model = typed("=1", &called);
    let (_, mut depths) = measuring(&model);
    let top = model
        .workbook
        .defined_names
        .iter()
        .position(|defined| defined.name == "Top")
        .unwrap();
    depths.definition(top);
    assert_eq!(depths.walks.get(), FORMS * (2 + CALLED_NAMES));
}
