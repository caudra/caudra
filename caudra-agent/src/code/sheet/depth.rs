//! How deep IronCalc's evaluation of a formula can go, read from IronCalc's own parse, for the
//! web viewer's engine: IronCalc compiled to WebAssembly on a fixed stack, which one formula past
//! [`BROWSER_FORMULA_DEPTH`] or one recursive LAMBDA overruns, stopping every workbook the page
//! shows with it.
//!
//! The depth is the heaviest path from a formula's root, each node weighing what evaluating it
//! costs that stack in units of one `+`: a function or a LAMBDA call [`CALL_WEIGHT`], any other
//! node [`NODE_WEIGHT`]. A call of a defined name, or of a LET variable bound to a LAMBDA, adds the
//! depth of that LAMBDA, and so does such a name or variable in the lambda slot of MAP, REDUCE,
//! SCAN, BYROW, BYCOL or MAKEARRAY. A reference to a defined name adds the depth of its formula.
//!
//! Every LAMBDA a formula invokes has to be one its text names: a literal LAMBDA, a LET variable
//! bound to one before, or a defined name. Anything else can recurse without bound: a call
//! through a LAMBDA parameter, any other value in a lambda slot, a LET variable inside its own
//! value, a cycle of names, and a chain of more than [`MAX_LAMBDA_NAME_CHAIN`] names.

#[cfg(test)]
use std::cell::Cell;
use std::collections::HashMap;
use std::ptr;
use std::rc::Rc;

use ironcalc::base::Model;
use ironcalc::base::cf_types::ConditionalFormatting;
use ironcalc::base::expressions::lexer::LexerMode;
use ironcalc::base::expressions::parser::stringify::{to_english_string, to_rc_format};
use ironcalc::base::expressions::parser::{NamedVariable, Node, Parser, new_parser_english};
use ironcalc::base::expressions::types::CellReferenceRC;
use ironcalc::base::language::{Language, get_default_language};

use super::book::rule_formulas;
use super::formula::FORMULA_START;

/// The deepest formula the web viewer's engine takes. IronCalc 0.9.1's wasm build overruns its
/// stack at a depth of 877 between cells and 1175 within one formula, so this keeps over twice
/// that margin.
pub const BROWSER_FORMULA_DEPTH: u32 = 400;
/// The longest chain of defined names calling each other that a formula may go through. The
/// wasm build overruns its stack at 600.
pub const MAX_LAMBDA_NAME_CHAIN: usize = 64;
const CALL_WEIGHT: u32 = 8;
const NODE_WEIGHT: u32 = 1;
const LET: &str = "LET";
const LAMBDA: &str = "LAMBDA";
/// The functions whose last argument is a LAMBDA they call.
const LAMBDA_SLOTS: [&str; 6] = ["MAP", "REDUCE", "SCAN", "BYROW", "BYCOL", "MAKEARRAY"];
/// What the parameter of a LAMBDA a file wrote as a function may start with: `_xlop.` for an
/// optional one.
const PARAMETER_PREFIXES: [&str; 2] = ["_xlop.", "_xlpm."];
const OPTIONAL_PARAMETER: [char; 2] = ['[', ']'];
const ARGUMENT_SEPARATOR: char = ',';
/// What IronCalc prints a LAMBDA as, up to its parameters.
const LAMBDA_PRINTED: &str = "LAMBDA(";
/// How many times a formula is written back and parsed again, as IronCalc does on each structural
/// edit, before its text has to settle: past it, the formula counts as unbounded.
const MAX_WRITE_BACKS: usize = 8;

/// How deep a formula's evaluation can go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    Bounded(u32),
    /// It can recurse without bound.
    Unbounded,
}

impl Depth {
    /// Whether the web viewer's engine refuses it.
    pub fn refused(self) -> bool {
        match self {
            Self::Bounded(depth) => depth > BROWSER_FORMULA_DEPTH,
            Self::Unbounded => true,
        }
    }

    fn max(self, other: Self) -> Self {
        match (self, other) {
            (Self::Bounded(one), Self::Bounded(other)) => Self::Bounded(one.max(other)),
            _ => Self::Unbounded,
        }
    }
}

/// A formula of a workbook that the web viewer's engine refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// A cell's, by the index of its sheet.
    Cell { sheet: u32, row: i32, column: i32 },
    /// A defined name's, with the id of the sheet it is local to.
    Name { name: String, sheet_id: Option<u32> },
    /// A conditional format's, by the index of its sheet and its own there.
    Format { sheet: u32, index: usize },
}

/// Every formula of `model` that the web viewer's engine refuses: its cells', defined names' and
/// conditional formats'.
pub fn refused(model: &Model) -> Vec<Refused> {
    let formats: Vec<&[ConditionalFormatting]> = model
        .workbook
        .worksheets
        .iter()
        .map(|sheet| sheet.conditional_formatting.as_slice())
        .collect();
    refused_with_formats(model, &formats)
}

/// [`refused`], with the conditional formats of each sheet of `model`, by its index, taken from
/// `formats`, for a model built without them so that IronCalc never evaluated them (ironcalc_base
/// 0.9.1 `model.rs` `from_workbook` evaluates every conditional format). A cell's formula comes as
/// IronCalc parsed it; the others are parsed again, as IronCalc keeps their parse to itself. Each
/// is measured in every form IronCalc writes it back as and parses again, as it does on each
/// structural edit (`new_empty.rs` `rename_sheet_by_index`, `reset_parsed_structures`), which can
/// nest it deeper: the writing drops parentheses and calls a name it read as no function in
/// lowercase, which can read as one next time (`parser/stringify.rs:918-919`,
/// `parser/mod.rs:964-989`).
pub fn refused_with_formats(model: &Model, formats: &[&[ConditionalFormatting]]) -> Vec<Refused> {
    let workbook = &model.workbook;
    let (mut parser, mut depths) = measuring(model);
    let mut refused = Vec::new();
    for (index, defined) in workbook.defined_names.iter().enumerate() {
        if depths.definition(index).refused() {
            refused.push(Refused::Name {
                name: defined.name.clone(),
                sheet_id: defined.sheet_id,
            });
        }
    }
    for (index, sheet) in workbook.worksheets.iter().enumerate() {
        let Ok(sheet_index) = u32::try_from(index) else {
            continue;
        };
        let formulas: Vec<bool> = model
            .parsed_formulas
            .get(index)
            .into_iter()
            .flatten()
            .map(|(node, _)| cell_depth(&mut depths, &mut parser, node, &sheet.name).refused())
            .collect();
        for (row, column, cell) in sheet.sheet_data.cells() {
            let formula = cell
                .get_formula()
                .and_then(|formula| usize::try_from(formula).ok());
            if formula.and_then(|formula| formulas.get(formula)) == Some(&true) {
                refused.push(Refused::Cell {
                    sheet: sheet_index,
                    row,
                    column,
                });
            }
        }
        for (format_index, format) in formats
            .get(index)
            .copied()
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            if rule_formulas(&format.cf_rule).into_iter().any(|text| {
                let forms = written_back_english(&mut parser, text.trim(), &sheet.name);
                depths.of_forms(forms.as_deref()).refused()
            }) {
                refused.push(Refused::Format {
                    sheet: sheet_index,
                    index: format_index,
                });
            }
        }
    }
    refused
}

/// A parser for the formulas of `model`, and the depths of formulas there, its defined names
/// parsed as IronCalc parses them, on its first sheet (`new_empty.rs` `parse_defined_names`).
fn measuring(model: &Model) -> (Parser<'static>, Depths) {
    let workbook = &model.workbook;
    let sheets: Vec<String> = workbook
        .worksheets
        .iter()
        .map(|sheet| sheet.name.clone())
        .collect();
    let first = sheets.first().cloned().unwrap_or_default();
    let mut parser = new_parser_english(
        sheets,
        workbook.get_defined_names_with_scope(),
        workbook.tables.clone(),
    );
    let names: Vec<(&str, Option<Vec<Node>>)> = workbook
        .defined_names
        .iter()
        .map(|defined| {
            let forms = written_back_english(&mut parser, &defined.formula, &first);
            (defined.name.as_str(), forms)
        })
        .collect();
    (parser, Depths::new(names))
}

fn context(sheet: &str) -> CellReferenceRC {
    CellReferenceRC {
        sheet: sheet.to_owned(),
        row: 1,
        column: 1,
    }
}

/// `formula`, with or without its leading `=`, as IronCalc parses it on the sheet `sheet`, then
/// each form it writes it back as in A1 and parses again, as it does a defined name's and a
/// conditional format's. None when the text never settles.
fn written_back_english(parser: &mut Parser, formula: &str, sheet: &str) -> Option<Vec<Node>> {
    let context = context(sheet);
    let first = parser.parse(
        formula.strip_prefix(FORMULA_START).unwrap_or(formula),
        &context,
    );
    let mut forms = written_back(parser, &first, &context, |node| {
        to_english_string(node, &context)
    })?;
    forms.insert(0, first);
    Some(forms)
}

/// Each form IronCalc's writing `write` gives `first`, parsed again on `context`, until the text
/// settles. None when it does not within [`MAX_WRITE_BACKS`].
fn written_back(
    parser: &mut Parser,
    first: &Node,
    context: &CellReferenceRC,
    write: impl Fn(&Node) -> String,
) -> Option<Vec<Node>> {
    let mut text = write(first);
    let mut forms = Vec::new();
    for _ in 0..MAX_WRITE_BACKS {
        let form = parser.parse(&text, context);
        let again = write(&form);
        forms.push(form);
        if again == text {
            return Some(forms);
        }
        text = again;
    }
    None
}

/// The depth of a cell's formula IronCalc parsed as `node` on the sheet `sheet`, and of each form
/// it writes it back as in R1C1 and parses again (`new_empty.rs` `parse_formulas`,
/// `rename_sheet_by_index`, `model.rs` `update_defined_name`).
fn cell_depth(depths: &mut Depths, parser: &mut Parser, node: &Node, sheet: &str) -> Depth {
    parser.set_lexer_mode(LexerMode::R1C1);
    let forms = written_back(parser, node, &context(sheet), to_rc_format);
    parser.set_lexer_mode(LexerMode::A1);
    depths.of(node).max(depths.of_forms(forms.as_deref()))
}

/// The depth of the formula of the cell at `row` and `column` of the sheet `sheet` of `model`, as
/// IronCalc parsed it and parses it again.
#[cfg(test)]
pub fn of_cell(model: &Model, sheet: u32, row: i32, column: i32) -> Depth {
    let index = model.workbook.worksheets[sheet as usize]
        .cell(row, column)
        .and_then(|cell| cell.get_formula())
        .expect("a formula cell");
    let (mut parser, mut depths) = measuring(model);
    let name = &model.workbook.worksheets[sheet as usize].name;
    cell_depth(
        &mut depths,
        &mut parser,
        &model.parsed_formulas[sheet as usize][index as usize].0,
        name,
    )
}

/// What a name in scope is bound to.
#[derive(Clone, Copy)]
enum Binding<'n> {
    Parameter,
    /// A LET variable inside its own value, where IronCalc binds it too.
    Pending,
    /// A LET variable bound to anything but a literal LAMBDA.
    Value,
    /// A LET variable bound to this literal LAMBDA.
    Lambda(&'n Node),
}

/// The names bound where a node is, innermost first.
type Scope<'n> = Option<Rc<Bound<'n>>>;

struct Bound<'n> {
    name: String,
    binding: Binding<'n>,
    outer: Scope<'n>,
}

fn bind<'n>(scope: &Scope<'n>, name: Option<String>, binding: Binding<'n>) -> Scope<'n> {
    match name {
        Some(name) => Some(Rc::new(Bound {
            name,
            binding,
            outer: scope.clone(),
        })),
        None => scope.clone(),
    }
}

/// What `name` is bound to in `scope`, matched as IronCalc does, case and all.
fn lookup<'n>(scope: &Scope<'n>, name: &str) -> Option<Binding<'n>> {
    let mut at = scope.as_deref();
    while let Some(bound) = at {
        if bound.name == name {
            return Some(bound.binding);
        }
        at = bound.outer.as_deref();
    }
    None
}

/// A node on the walk, and what is known of the children walked so far.
struct Frame<'n> {
    node: &'n Node,
    children: Vec<(&'n Node, Scope<'n>)>,
    next: usize,
    weight: u32,
    deepest: u32,
}

/// A formula that can recurse without bound.
struct Unbounded;

/// What a walk found of the defined names its formula reaches.
#[derive(Default)]
struct Reached {
    /// The longest chain of names reached.
    chain: usize,
    /// The definitions, by index, it reaches that are not measured yet, each counted as adding
    /// nothing until they are.
    needs: Vec<usize>,
}

/// A formula measured: its depth, and the longest chain of defined names it calls, itself
/// counted when it is a defined name's.
#[derive(Clone, Copy)]
struct Measured {
    depth: Depth,
    chain: usize,
}

impl Measured {
    const NONE: Self = Self {
        depth: Depth::Bounded(0),
        chain: 0,
    };
    const UNBOUNDED: Self = Self {
        depth: Depth::Unbounded,
        chain: 0,
    };

    fn max(self, other: Self) -> Self {
        Self {
            depth: self.depth.max(other.depth),
            chain: self.chain.max(other.chain),
        }
    }

    /// The depth, unbounded past a chain of [`MAX_LAMBDA_NAME_CHAIN`] names.
    fn capped(self) -> Depth {
        match self.chain > MAX_LAMBDA_NAME_CHAIN {
            true => Depth::Unbounded,
            false => self.depth,
        }
    }
}

/// How far the measure of one definition of a defined name has come.
#[derive(Clone, Copy)]
enum State {
    Unmeasured,
    /// On the chain of names being measured, each reached from the one before: reaching it again
    /// is a cycle.
    Measuring,
    Measured(Measured),
}

/// The depths of formulas in a workbook whose defined names it was made with. A definition is
/// measured once, every name it reaches measured before it, so its depth and the chain of names
/// it starts hold whichever formula reaches it first.
struct Depths {
    language: &'static Language,
    /// Each definition's formula in every form IronCalc parses it in, in the workbook's order,
    /// none for one whose text never settles.
    formulas: Rc<Vec<Option<Vec<Node>>>>,
    /// The indices in `formulas` of each name's definitions, by the name in lowercase. IronCalc
    /// binds a call to the one local to the calling cell's sheet, else the workbook's, so a call
    /// takes the deepest of them.
    definitions: HashMap<String, Vec<usize>>,
    states: Vec<State>,
    /// How many walks it made.
    #[cfg(test)]
    walks: Cell<usize>,
}

impl Depths {
    fn new(names: Vec<(&str, Option<Vec<Node>>)>) -> Self {
        let mut definitions: HashMap<String, Vec<usize>> = HashMap::new();
        let mut formulas = Vec::with_capacity(names.len());
        for (index, (name, forms)) in names.into_iter().enumerate() {
            definitions
                .entry(name.to_lowercase())
                .or_default()
                .push(index);
            formulas.push(forms);
        }
        Self {
            language: get_default_language(),
            states: vec![State::Unmeasured; formulas.len()],
            formulas: Rc::new(formulas),
            definitions,
            #[cfg(test)]
            walks: Cell::default(),
        }
    }

    /// The depth of the definition at `index` of the workbook's defined names.
    fn definition(&mut self, index: usize) -> Depth {
        self.measure(index);
        match self.states[index] {
            State::Measured(measured) => measured.depth,
            State::Unmeasured | State::Measuring => Depth::Unbounded,
        }
    }

    /// The depth of the formula `root`, each defined name it reaches measured first: a walk that
    /// reaches names not measured yet runs once more after they are.
    fn of(&mut self, root: &Node) -> Depth {
        let mut reached = Reached::default();
        if self.walk(root, &mut reached).is_err() {
            return Depth::Unbounded;
        }
        if reached.needs.is_empty() {
            return self.measured(root);
        }
        for index in reached.needs {
            self.measure(index);
        }
        self.measured(root)
    }

    /// The depth of `root`, every defined name it reaches measured.
    fn measured(&self, root: &Node) -> Depth {
        let mut reached = Reached::default();
        match self.walk(root, &mut reached) {
            Ok(measured) => Measured {
                chain: reached.chain,
                ..measured
            }
            .capped(),
            Err(Unbounded) => Depth::Unbounded,
        }
    }

    /// The deepest of `forms`, unbounded for none.
    fn of_forms(&mut self, forms: Option<&[Node]>) -> Depth {
        let Some(forms) = forms else {
            return Depth::Unbounded;
        };
        forms.iter().fold(Depth::Bounded(0), |deepest, form| {
            deepest.max(self.of(form))
        })
    }

    /// Measures the definition at `index`, and before it each definition it reaches, without
    /// recursion: a walk notes every definition it reaches not measured yet, and runs once more
    /// after they are, so each definition is walked at most twice.
    fn measure(&mut self, index: usize) {
        let formulas = Rc::clone(&self.formulas);
        let mut pending = vec![index];
        while let Some(&at) = pending.last() {
            if let State::Measured(_) = self.states[at] {
                pending.pop();
                continue;
            }
            self.states[at] = State::Measuring;
            let mut measured = Measured::NONE;
            let mut needs = Vec::new();
            for form in formulas[at].as_deref().unwrap_or_default() {
                let mut reached = Reached::default();
                match self.walk(form, &mut reached) {
                    Ok(walked) => {
                        measured = measured.max(Measured {
                            chain: reached.chain,
                            ..walked
                        });
                        needs.extend(reached.needs);
                    }
                    Err(Unbounded) => {
                        measured = Measured::UNBOUNDED;
                        needs.clear();
                        break;
                    }
                }
            }
            if formulas[at].is_none() {
                measured = Measured::UNBOUNDED;
            }
            if !needs.is_empty() {
                pending.extend(needs);
                continue;
            }
            let chain = measured.chain.saturating_add(1);
            let depth = Measured { chain, ..measured }.capped();
            self.states[at] = State::Measured(Measured { depth, chain });
            pending.pop();
        }
    }

    /// The defined name `name`, the deepest and longest of its definitions, none for a name the
    /// workbook lacks. A definition on the chain being measured is a cycle; one not measured yet
    /// adds nothing, noted in `reached`.
    fn name(&self, name: &str, reached: &mut Reached) -> Option<Measured> {
        let indices = self.definitions.get(&name.to_lowercase())?;
        let mut found = Measured::NONE;
        for &index in indices {
            found = found.max(match self.states[index] {
                State::Measured(measured) => measured,
                State::Measuring => Measured::UNBOUNDED,
                State::Unmeasured => {
                    reached.needs.push(index);
                    Measured::NONE
                }
            });
        }
        Some(found)
    }

    /// The depth the defined name `name` adds where a formula reaches it, none for a name the
    /// workbook lacks, its chain of names taken into `reached`.
    fn reach(&self, name: &str, reached: &mut Reached) -> Result<Option<u32>, Unbounded> {
        let Some(measured) = self.name(name, reached) else {
            return Ok(None);
        };
        reached.chain = reached.chain.max(measured.chain);
        match measured.depth {
            Depth::Bounded(depth) => Ok(Some(depth)),
            Depth::Unbounded => Err(Unbounded),
        }
    }

    /// The formula `root` measured, walked without recursion, the chain it reaches in `reached`.
    fn walk(&self, root: &Node, reached: &mut Reached) -> Result<Measured, Unbounded> {
        #[cfg(test)]
        self.walks.set(self.walks.get() + 1);
        let mut lambdas: HashMap<*const Node, u32> = HashMap::new();
        let mut stack = vec![self.enter(root, None, &lambdas, reached)?];
        while let Some(frame) = stack.last_mut() {
            if let Some((child, scope)) = frame.children.get(frame.next).cloned() {
                frame.next += 1;
                let child = self.enter(child, scope, &lambdas, reached)?;
                stack.push(child);
                continue;
            }
            let Some(done) = stack.pop() else { break };
            let depth = done.weight.saturating_add(done.deepest);
            if literal_lambda(done.node) {
                lambdas.insert(ptr::from_ref(done.node), depth);
            }
            match stack.last_mut() {
                Some(parent) => parent.deepest = parent.deepest.max(depth),
                None => {
                    return Ok(Measured {
                        depth: Depth::Bounded(depth),
                        chain: 0,
                    });
                }
            }
        }
        Ok(Measured::NONE)
    }

    /// The frame of `node`, in `scope`. `lambdas` holds the depth of each literal LAMBDA walked
    /// so far, and `reached` what the walk found of defined names.
    fn enter<'n>(
        &self,
        node: &'n Node,
        scope: Scope<'n>,
        lambdas: &HashMap<*const Node, u32>,
        reached: &mut Reached,
    ) -> Result<Frame<'n>, Unbounded> {
        let around = |children: &mut dyn Iterator<Item = &'n Node>| -> Vec<(&'n Node, Scope<'n>)> {
            children.map(|child| (child, scope.clone())).collect()
        };
        let (weight, children) = match node {
            Node::FunctionKind { kind, args } => {
                let name = kind.to_localized_name(self.language);
                match name.as_str() {
                    LET => (CALL_WEIGHT, let_children(args, &scope)),
                    LAMBDA => (CALL_WEIGHT, imported_lambda_children(args, &scope)),
                    slot if LAMBDA_SLOTS.contains(&slot) => {
                        let invoked = match args.last() {
                            Some(last) => self.invoked(last, &scope, lambdas, reached)?,
                            None => 0,
                        };
                        (
                            CALL_WEIGHT.saturating_add(invoked),
                            around(&mut args.iter()),
                        )
                    }
                    _ => (CALL_WEIGHT, around(&mut args.iter())),
                }
            }
            Node::LambdaDefKind { parameters, body } => {
                let mut inner = scope.clone();
                for name in parameter_names(parameters) {
                    inner = bind(&inner, Some(name), Binding::Parameter);
                }
                (NODE_WEIGHT, vec![(&**body, inner)])
            }
            Node::LambdaCallKind { lambda, args } => {
                if !literal_lambda(lambda) {
                    return Err(Unbounded);
                }
                (
                    CALL_WEIGHT,
                    around(&mut std::iter::once(&**lambda).chain(args)),
                )
            }
            Node::NamedFunctionKind { name, args, .. } => {
                let called = self.called(name, &scope, lambdas, reached)?;
                (CALL_WEIGHT.saturating_add(called), around(&mut args.iter()))
            }
            Node::DefinedNameKind((name, _, _)) => {
                let depth = self.reach(name, reached)?.unwrap_or_default();
                (NODE_WEIGHT.saturating_add(depth), Vec::new())
            }
            Node::OpRangeKind { left, right }
            | Node::OpConcatenateKind { left, right }
            | Node::OpSumKind { left, right, .. }
            | Node::OpProductKind { left, right, .. }
            | Node::OpPowerKind { left, right }
            | Node::CompareKind { left, right, .. } => {
                (NODE_WEIGHT, around(&mut [&**left, &**right].into_iter()))
            }
            Node::ImplicitIntersection { child, .. }
            | Node::SpillRangeOperator { child }
            | Node::UnaryKind { right: child, .. } => {
                (NODE_WEIGHT, around(&mut std::iter::once(&**child)))
            }
            _ => (NODE_WEIGHT, Vec::new()),
        };
        Ok(Frame {
            node,
            children,
            next: 0,
            weight,
            deepest: 0,
        })
    }

    /// The depth a call of `name` adds: that of the LAMBDA a LET variable is bound to, or of the
    /// defined name, none for a name the workbook lacks, which IronCalc refuses. Unbounded when
    /// the target can be any LAMBDA.
    fn called(
        &self,
        name: &str,
        scope: &Scope,
        lambdas: &HashMap<*const Node, u32>,
        reached: &mut Reached,
    ) -> Result<u32, Unbounded> {
        match lookup(scope, name) {
            Some(Binding::Lambda(lambda)) => lambdas
                .get(&ptr::from_ref(lambda))
                .copied()
                .ok_or(Unbounded),
            Some(Binding::Parameter | Binding::Pending | Binding::Value) => Err(Unbounded),
            None => Ok(self.reach(name, reached)?.unwrap_or_default()),
        }
    }

    /// The depth the LAMBDA in a lambda slot adds beyond the slot's own node: none for a literal
    /// one, which is walked as a child, else that of the variable or name holding it. Unbounded
    /// for anything else, which can be any LAMBDA.
    fn invoked(
        &self,
        slot: &Node,
        scope: &Scope,
        lambdas: &HashMap<*const Node, u32>,
        reached: &mut Reached,
    ) -> Result<u32, Unbounded> {
        match slot {
            _ if literal_lambda(slot) => Ok(0),
            Node::NamedVariableKind { name, .. } => match lookup(scope, name) {
                Some(Binding::Lambda(lambda)) => lambdas
                    .get(&ptr::from_ref(lambda))
                    .copied()
                    .ok_or(Unbounded),
                Some(_) => Err(Unbounded),
                None => Ok(0),
            },
            Node::DefinedNameKind((name, _, _)) => {
                Ok(self.reach(name, reached)?.unwrap_or_default())
            }
            _ => Err(Unbounded),
        }
    }
}

/// Whether `node` is a LAMBDA written out, as typed or as a file names it.
fn literal_lambda(node: &Node) -> bool {
    match node {
        Node::LambdaDefKind { .. } => true,
        Node::FunctionKind { kind, .. } => kind.to_localized_name(get_default_language()) == LAMBDA,
        _ => false,
    }
}

/// The declarations, values and body of a LET with `args`, each in the scope IronCalc evaluates
/// it in: a value with the variables before it bound, its own too, and the body with all of them.
/// A declaration counts as deep as it is written, since IronCalc clones every argument before it
/// reads any (`functions/logical/let.rs:100-101`). A variable is
/// bound by the exact name it is declared with (`fn_let` and `assign_variable_ids` in
/// ironcalc_base 0.9.1 `functions/logical/let.rs:15-19,109-110,136-139`), the parser having
/// taken `_xlpm.` off it as off every use (`expressions/parser/mod.rs:1016`).
fn let_children<'n>(args: &'n [Node], scope: &Scope<'n>) -> Vec<(&'n Node, Scope<'n>)> {
    let Some((body, pairs)) = args.split_last() else {
        return Vec::new();
    };
    let mut scope = scope.clone();
    let mut children = Vec::new();
    for pair in pairs.chunks(2) {
        let (name, value) = match pair {
            [declared, value] => {
                children.push((declared, scope.clone()));
                (declared_name(declared), value)
            }
            [value] => (None, value),
            _ => continue,
        };
        children.push((value, bind(&scope, name.clone(), Binding::Pending)));
        let binding = match literal_lambda(value) {
            true => Binding::Lambda(value),
            false => Binding::Value,
        };
        scope = bind(&scope, name, binding);
    }
    children.push((body, scope));
    children
}

/// The declarations and body of a LAMBDA a file wrote as a function, with its parameters bound
/// by their names less one `_xlop.` or `_xlpm.`, as `fn_lambda` takes them (ironcalc_base 0.9.1
/// `functions/logical/lambda.rs:131-142`). A declaration counts as deep as it is written, even one
/// `fn_lambda` would not bind, since a LET around it clones every argument
/// (`functions/logical/let.rs:100-103`).
fn imported_lambda_children<'n>(args: &'n [Node], scope: &Scope<'n>) -> Vec<(&'n Node, Scope<'n>)> {
    let Some((body, parameters)) = args.split_last() else {
        return Vec::new();
    };
    let mut inner = scope.clone();
    let mut children = Vec::with_capacity(args.len());
    for parameter in parameters {
        children.push((parameter, scope.clone()));
        inner = bind(&inner, imported_parameter(parameter), Binding::Parameter);
    }
    children.push((body, inner));
    children
}

fn declared_name(node: &Node) -> Option<String> {
    match node {
        Node::NamedVariableKind { name, .. } => Some(name.clone()),
        _ => None,
    }
}

fn imported_parameter(node: &Node) -> Option<String> {
    let name = declared_name(node)?;
    Some(
        PARAMETER_PREFIXES
            .iter()
            .find_map(|prefix| name.strip_prefix(prefix))
            .unwrap_or(&name)
            .to_owned(),
    )
}

/// The names of a LAMBDA's `parameters`, which IronCalc shows only in the LAMBDA it prints.
fn parameter_names(parameters: &[NamedVariable]) -> Vec<String> {
    let printed = to_rc_format(&Node::LambdaDefKind {
        parameters: parameters.to_vec(),
        body: Box::new(Node::EmptyArgKind),
    });
    let Some(inner) = printed.strip_prefix(LAMBDA_PRINTED) else {
        return Vec::new();
    };
    let mut names: Vec<String> = inner
        .split(ARGUMENT_SEPARATOR)
        .map(|name| name.trim_matches(OPTIONAL_PARAMETER).to_owned())
        .collect();
    names.pop();
    names
}

#[cfg(test)]
mod tests;
