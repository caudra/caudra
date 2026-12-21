//! The `--view FILE` module of `statechart SPEC.tla`: an ES module that exports `state(vars)`,
//! `step(action, from, to)`, `group(vars)`, `colors`, and `title`, each optional. It runs in the
//! same sandbox as a mapping: one run serves every label of one chart, the states load into it
//! once, and each label is one request.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value as Json, json};
use workcell_js_runtime::{CallId, Image, Run, SourceKind, Stop};

use super::mapping::{
    ModuleWords, POLLS_PER_REQUEST, RUN_OPTIONS, WALL_TIME_PER_REQUEST, image, located, lock,
    module_body, next, parse,
};
use super::model::Vars;

const PRELUDE: &str = include_str!("view.js");
const STATE: &str = "state";
const STEP: &str = "step";
const GROUP: &str = "group";
const LOAD: &str = "load";
const VIEW_WORDS: ModuleWords = ModuleWords {
    import: "a view cannot import; write what it needs in the view itself",
    default: "export each function by its name, such as `export const state = (v) => ...`, not as default",
    from: "a view cannot re-export from another module",
};

static IMAGE: LazyLock<Result<Image, String>> = LazyLock::new(|| image(PRELUDE));

/// A view's region of a state: its name, empty for a chart without regions, and the path of
/// labels from the outermost parent state down to the state.
pub type Shape = Vec<(String, Vec<String>)>;

/// What the view says about one state or step: its answer, or the value it returned instead.
pub enum Said<T> {
    Answer(T),
    Bad(String),
}

#[derive(Deserialize)]
struct Exports {
    refused: Option<String>,
    #[serde(default)]
    functions: BTreeSet<String>,
    #[serde(default)]
    colors: Vec<(String, String)>,
    title: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Answer {
    Failed { failed: Failure },
    Bad { bad: String },
    Shape { shape: Shape },
    Group { group: Vec<String> },
    Label { label: Vec<String> },
    Loaded { loaded: usize },
}

#[derive(Deserialize)]
struct Failure {
    function: String,
    message: String,
    stack: String,
}

struct Server {
    run: Run,
    waiting: Result<CallId, String>,
}

pub struct View {
    name: String,
    server: Mutex<Server>,
    functions: BTreeSet<String>,
    /// Each group's color, in the order the view gives them.
    pub colors: Vec<(String, String)>,
    pub title: Option<String>,
}

impl View {
    pub fn load(path: &Path, shown: &str) -> Result<Self, String> {
        let source = fs::read_to_string(path)
            .map_err(|error| format!("Cannot read the view file {shown}: {error}"))?;
        Self::parse(shown, &source)
    }

    pub fn parse(name: &str, source: &str) -> Result<Self, String> {
        let failed = |message: String| format!("{name}: {message}");
        let tree = parse(source)
            .map_err(|error| failed(format!("the JavaScript parser failed: {error}")))?;
        let body = module_body(source, &tree, &VIEW_WORDS)
            .map_err(|(line, message)| failed(format!("line {line}: {message}")))?;
        let image = IMAGE.as_ref().map_err(|message| failed(message.clone()))?;
        image
            .check_syntax(source, SourceKind::Module)
            .map_err(|error| failed(error.to_string()))?;
        let mut run = image
            .instantiate(RUN_OPTIONS, |function: &str, _: &str| {
                Err(Stop {
                    reason: format!("the view has no host function {function}"),
                })
            })
            .map_err(|error| failed(error.to_string()))?;
        let progress = run
            .start(&body)
            .map_err(|error| failed(error.to_string()))?;
        let (waiting, exports) =
            next(progress).map_err(|message| failed(format!("the module failed: {message}")))?;
        let exports: Exports =
            serde_json::from_str(&exports).map_err(|error| failed(error.to_string()))?;
        if let Some(message) = exports.refused {
            return Err(message);
        }
        Ok(Self {
            name: name.to_owned(),
            server: Mutex::new(Server {
                run,
                waiting: Ok(waiting),
            }),
            functions: exports.functions,
            colors: exports.colors,
            title: exports.title,
        })
    }

    pub fn has_state(&self) -> bool {
        self.functions.contains(STATE)
    }

    pub fn has_step(&self) -> bool {
        self.functions.contains(STEP)
    }

    pub fn has_group(&self) -> bool {
        self.functions.contains(GROUP)
    }

    /// Hands the run the states whose labels the chart asks for next, by their index here.
    pub fn load_states(&self, states: &[Vars]) -> Result<(), String> {
        let polls = POLLS_PER_REQUEST.saturating_add(states.len() as u64);
        match self.ask(LOAD, &json!({ LOAD: states }), polls)? {
            Answer::Loaded { loaded } if loaded == states.len() => Ok(()),
            _ => Err(self.unexpected(LOAD)),
        }
    }

    pub fn state(&self, index: usize) -> Result<Said<Shape>, String> {
        match self.ask(STATE, &json!({ STATE: index }), POLLS_PER_REQUEST)? {
            Answer::Shape { shape } => Ok(Said::Answer(shape)),
            Answer::Bad { bad } => Ok(Said::Bad(bad)),
            _ => Err(self.unexpected(STATE)),
        }
    }

    /// The state's group, `None` when `group()` returns undefined.
    pub fn group(&self, index: usize) -> Result<Said<Option<String>>, String> {
        match self.ask(GROUP, &json!({ GROUP: index }), POLLS_PER_REQUEST)? {
            Answer::Group { group } => Ok(Said::Answer(group.into_iter().next())),
            Answer::Bad { bad } => Ok(Said::Bad(bad)),
            _ => Err(self.unexpected(GROUP)),
        }
    }

    /// The arrow's label, `None` when `step()` hides the step.
    pub fn step(
        &self,
        action: &str,
        from: usize,
        to: usize,
    ) -> Result<Said<Option<String>>, String> {
        match self.ask(
            STEP,
            &json!({ STEP: [action, from, to] }),
            POLLS_PER_REQUEST,
        )? {
            Answer::Label { label } => Ok(Said::Answer(label.into_iter().next())),
            Answer::Bad { bad } => Ok(Said::Bad(bad)),
            _ => Err(self.unexpected(STEP)),
        }
    }

    fn unexpected(&self, function: &str) -> String {
        format!(
            "{}: {function}() answered something the command cannot read",
            self.name
        )
    }

    fn ask(&self, function: &str, request: &Json, polls: u64) -> Result<Answer, String> {
        let call = |message: String| format!("{}: {function}() failed: {message}", self.name);
        let mut server = lock(&self.server);
        let waiting = server.waiting.clone().map_err(call)?;
        server.run.reset_budget(polls, WALL_TIME_PER_REQUEST);
        let answered = server
            .run
            .settle(waiting, Ok(&request.to_string()))
            .map_err(|error| error.to_string())
            .and_then(next);
        let answer = match answered {
            Ok((waiting, answer)) => {
                server.waiting = Ok(waiting);
                answer
            }
            Err(message) => {
                server.waiting = Err(message.clone());
                return Err(call(message));
            }
        };
        drop(server);
        match read::<Answer>(&answer).map_err(call)? {
            Answer::Failed { failed } => Err(format!(
                "{}: {}() failed: {}",
                self.name,
                failed.function,
                located(&failed.message, &failed.stack)
            )),
            other => Ok(other),
        }
    }
}

fn read<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const VIEW_NAME: &str = "view.mjs";
    const EXTRA_EXPORT: &str = "The view exports cause, which the command does not read. Export only state, step, group, colors and title.";
    const GROUP_WITHOUT_COLORS: &str =
        "The view exports group() but no colors. Give each group a color in colors.";
    const BAD_COLOR: &str = "The view's colors give \"Paid\" the color \"green\". Give each group blue, orange, purple, yellow, teal, tan or pink.";
    const WRONG_KINDS: &str = "The view's state must be a function and title must be a string.";

    fn vars(value: Json) -> Vars {
        value.as_object().cloned().expect("an object")
    }

    #[test_case("export const state = (v) => v.x; export const cause = () => 1;", EXTRA_EXPORT; "an export the command does not read")]
    #[test_case("export const group = () => \"a\";", GROUP_WITHOUT_COLORS; "group without colors")]
    #[test_case("export const colors = { Paid: \"green\" };", BAD_COLOR; "a color outside the theme")]
    #[test_case("export const state = 1; export const title = 2;", WRONG_KINDS; "exports of the wrong kind")]
    fn a_view_is_refused(source: &str, expected: &str) {
        let Err(error) = View::parse(VIEW_NAME, source) else {
            panic!("the view should be refused");
        };

        assert_eq!(error, expected);
    }

    #[test]
    fn a_view_labels_states_regions_and_steps() {
        let view = View::parse(
            VIEW_NAME,
            r#"
            export const title = "Player";
            export const colors = { Busy: "teal" };
            export const group = (v) => (v.x > 0 ? "Busy" : undefined);
            export const state = (v) => ({ Playback: v.x > 0 ? "Playing" : "Stopped", Volume: ["Sound", "Loud"] });
            export const step = (action, from, to) => (to.x === from.x ? null : `you ${action}`);
            "#,
        )
        .expect("the view loads");
        view.load_states(&[vars(json!({"x": 0})), vars(json!({"x": 1}))])
            .expect("the states load");

        let Said::Answer(shape) = view.state(1).expect("state answers") else {
            panic!("a shape");
        };
        let Said::Answer(group) = view.group(1).expect("group answers") else {
            panic!("a group");
        };
        let Said::Answer(none) = view.group(0).expect("group answers") else {
            panic!("no group");
        };
        let Said::Answer(label) = view.step("play", 0, 1).expect("step answers") else {
            panic!("a label");
        };
        let Said::Answer(hidden) = view.step("wait", 0, 0).expect("step answers") else {
            panic!("a hidden step");
        };

        assert_eq!(view.title.as_deref(), Some("Player"));
        assert_eq!(view.colors, [("Busy".to_owned(), "teal".to_owned())]);
        assert_eq!(
            shape,
            [
                ("Playback".to_owned(), vec!["Playing".to_owned()]),
                (
                    "Volume".to_owned(),
                    vec!["Sound".to_owned(), "Loud".to_owned()]
                ),
            ]
        );
        assert_eq!(group.as_deref(), Some("Busy"));
        assert_eq!(none, None);
        assert_eq!(label.as_deref(), Some("you play"));
        assert_eq!(hidden, None);
    }

    #[test_case("export const state = (v) => \"\";", "\"\""; "an empty label")]
    #[test_case("export const state = (v) => `x is ${v.missing}`;", "\"x is undefined\""; "an undefined slipped into a label")]
    #[test_case("export const state = (v) => ({});", "{}"; "no regions")]
    fn a_bad_state_answer_comes_back_as_written(source: &str, expected: &str) {
        let view = View::parse(VIEW_NAME, source).expect("the view loads");
        view.load_states(&[vars(json!({"x": 0}))])
            .expect("the states load");

        let Said::Bad(bad) = view.state(0).expect("state answers") else {
            panic!("the answer should be refused");
        };

        assert_eq!(bad, expected);
    }

    #[test]
    fn a_view_that_imports_is_refused() {
        let Err(error) = View::parse(
            VIEW_NAME,
            "import x from \"./x.mjs\";\nexport const state = () => x;",
        ) else {
            panic!("the view should be refused");
        };

        assert_eq!(error, format!("{VIEW_NAME}: line 1: {}", VIEW_WORDS.import));
    }

    #[test]
    fn a_throwing_view_names_its_function() {
        let view = View::parse(
            VIEW_NAME,
            "export const step = () => { throw new Error(\"no\"); };",
        )
        .expect("the view loads");
        view.load_states(&[vars(json!({"x": 0}))])
            .expect("the states load");

        let Err(error) = view.step("Go", 0, 0) else {
            panic!("the step should fail");
        };

        assert!(
            error.starts_with(&format!("{VIEW_NAME}: step() failed: Error: no")),
            "{error}"
        );
    }
}
