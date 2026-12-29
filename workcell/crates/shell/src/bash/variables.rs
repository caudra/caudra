//! Builtins that change only the shell's own variables and options, read for what they leave the
//! commands after them on the same line. Their changes end with the line.

const UNSET: &str = "unset";
const SET: &str = "set";
const EXPORT: &str = "export";
const READONLY: &str = "readonly";
const DECLARE: &str = "declare";
const TYPESET: &str = "typeset";
const LOCAL: &str = "local";
const DECLARATIONS: &[&str] = &[EXPORT, DECLARE, TYPESET, READONLY, LOCAL];
const LET: &str = "let";
const READ: &str = "read";
const MAPFILE: &str = "mapfile";
const READARRAY: &str = "readarray";
const COMPGEN: &str = "compgen";
const PRINTF: &str = "printf";
const WAIT: &str = "wait";
/// `test` and `[` read the operand of these as a variable name, subscript included.
const TEST_BUILTINS: [&str; 2] = ["test", "["];
const TEST_NAME_OPERATORS: [&str; 2] = ["-v", "-R"];
/// Opens the subscript of a variable name. An operator that does not decode can be one of
/// `TEST_NAME_OPERATORS`, so the operand after it is read as a name when it can hold one.
const SUBSCRIPT: char = '[';
/// `printf -v NAME` and `printf -vNAME` assign the output to a variable.
const PRINTF_VARIABLE_FLAG: &str = "-v";
/// `printf %n NAME` assigns the number of characters before it to a variable.
const PRINTF_COUNT: char = 'n';
/// `printf %%` prints a percent sign, which starts no directive.
const PRINTF_PERCENT: &str = "%%";
/// What stands between the `%` of a `printf` directive and its letter, besides digits.
const PRINTF_MODIFIERS: &str = "#'-+ .*hjlLtz";
/// The flag letter with which `wait -p NAME` assigns a variable.
const NAME_FLAG: char = 'p';
/// The attribute whose values Bash evaluates as arithmetic on every assignment.
const INTEGER_FLAG: char = 'i';
/// The `mapfile` flag letter that names a command it calls back.
const MAPFILE_CALLBACK_FLAGS: &str = "C";
/// The `compgen` flag letters that name a command or function it runs, or a word list it expands.
const COMPGEN_CODE_FLAGS: &str = "CFW";
/// The `read` flag letters that take a value, and the one whose value names an array.
const READ_VALUED_FLAGS: &str = "adinNptu";
const READ_ARRAY_FLAG: char = 'a';
const PRINT_FLAG: &str = "-p";
const UNSET_VARIABLE_FLAG: &str = "-v";
const END_OF_OPTIONS: &str = "--";
const OPTION_PREFIXES: [char; 2] = ['-', '+'];
const NAMED_OPTION_FLAG: char = 'o';
/// `set` flags that only decide whether a failure or an unset variable ends the line, and whether
/// commands are traced. Startup withholds `PS4`, so tracing expands nothing the line did not set.
const INERT_SET_FLAGS: &str = "eux";
const INERT_SET_OPTIONS: &[&str] = &["errexit", "nounset", "xtrace", "pipefail"];
const ASSIGNMENT: char = '=';
const APPEND: char = '+';

/// What a variable builtin leaves the commands after it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VariableEffect<'a> {
    /// `unset` of variables the source names.
    Clears(Vec<&'a str>),
    /// `set` options that only decide when the line stops and whether it is traced.
    Options,
    /// Prints variables or options and changes nothing.
    Prints,
    /// Sets a variable, an attribute, a function, or an option, or clears something the source
    /// does not name.
    Changes,
}

impl VariableEffect<'_> {
    /// Whether it leaves every option and every variable in `read` as the line found them.
    pub fn keeps(&self, read: &[&str]) -> bool {
        match self {
            Self::Clears(names) => !names.iter().any(|name| read.contains(name)),
            Self::Options | Self::Prints => true,
            Self::Changes => false,
        }
    }
}

/// The effect of `argv` when it runs a variable builtin, or `None` when it does not.
pub fn variable_effect<'a>(argv: &[&'a str]) -> Option<VariableEffect<'a>> {
    let (&builtin, operands) = argv.split_first()?;
    Some(match builtin {
        UNSET => unset_effect(operands),
        SET => set_effect(operands),
        EXPORT | READONLY if operands.iter().all(|operand| *operand == PRINT_FLAG) => {
            VariableEffect::Prints
        }
        EXPORT | READONLY => VariableEffect::Changes,
        builtin if DECLARATIONS.contains(&builtin) => declaration_effect(operands),
        _ => return None,
    })
}

/// Whether `name` is a variable builtin, so that `variable_effect` reads it.
pub fn variable_builtin(name: &str) -> bool {
    name == SET || names_variables(name)
}

/// Whether the operands of `builtin` name variables.
pub fn names_variables(builtin: &str) -> bool {
    builtin == UNSET || DECLARATIONS.contains(&builtin)
}

/// The name an operand of `builtin` names: the whole operand for `unset`, and the part before its
/// assignment for a declaration, `A` in `A`, `A=1`, and `A+=1`.
pub fn variable_name<'a>(builtin: &str, operand: &'a str) -> &'a str {
    if builtin == UNSET {
        return operand;
    }
    operand.split_once(ASSIGNMENT).map_or(operand, |(name, _)| {
        name.strip_suffix(APPEND).unwrap_or(name)
    })
}

/// A name Bash reads as nothing but itself. Anything else, such as `a[$(id)]`, is read as a
/// subscript, which Bash evaluates as arithmetic and so runs any substitution inside.
pub fn plain_identifier(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && characters.all(|character| character == '_' || character.is_ascii_alphanumeric())
}

/// Whether a builtin evaluates code its words carry: `let`'s arithmetic, a command or function
/// `mapfile` or `compgen` calls back or a word list `compgen` expands, an integer declaration
/// whose values Bash evaluates as arithmetic, or a variable name `read`, `printf -v`, `test -v`,
/// or `wait -p` assigns or tests that is not a plain identifier, whose subscript runs any
/// substitution inside. A word that does not decode, given as `None`, can be any such name, as
/// `printf`'s first word it can be `-v` itself, and as an operator of `test` it can be `-v` or
/// `-R`.
pub fn evaluates_code(argv: &[Option<&str>]) -> bool {
    let Some((Some(builtin), operands)) = argv.split_first() else {
        return false;
    };
    match *builtin {
        LET => true,
        MAPFILE | READARRAY => option_letters_in(operands, MAPFILE_CALLBACK_FLAGS),
        COMPGEN => option_letters_in(operands, COMPGEN_CODE_FLAGS),
        DECLARE | TYPESET | LOCAL => operands.iter().any(|operand| {
            operand
                .and_then(|operand| operand.strip_prefix('-'))
                .is_some_and(|letters| letters.contains(INTEGER_FLAG))
        }),
        READ => read_names_code(operands),
        PRINTF => match operands {
            [Some(PRINTF_VARIABLE_FLAG), name, ..] => !plain_name(*name),
            [Some(flag), ..] => flag
                .strip_prefix(PRINTF_VARIABLE_FLAG)
                .is_some_and(|name| !name.is_empty() && !plain_identifier(name)),
            [None, ..] => true,
            [] => false,
        },
        WAIT => operands.windows(2).any(|pair| {
            pair[0]
                .and_then(|flag| flag.strip_prefix('-'))
                .is_some_and(|letters| letters.ends_with(NAME_FLAG))
                && !plain_name(pair[1])
        }),
        builtin if TEST_BUILTINS.contains(&builtin) => {
            operands.windows(2).any(|pair| match pair[0] {
                Some(operator) => TEST_NAME_OPERATORS.contains(&operator) && !plain_name(pair[1]),
                None => pair[1].is_none_or(|name| name.contains(SUBSCRIPT)),
            })
        }
        _ => false,
    }
}

/// Whether `test`, `[`, or `printf` with these words only tests or prints: no name `test` reads
/// can hold a subscript, and `printf` assigns no variable.
pub fn tests_or_prints(argv: &[&str]) -> bool {
    match argv.split_first() {
        Some((&PRINTF, [END_OF_OPTIONS, format, ..])) => !counts_characters(format),
        Some((&PRINTF, [format, ..])) => {
            !format.starts_with(PRINTF_VARIABLE_FLAG) && !counts_characters(format)
        }
        Some((&PRINTF, [])) => true,
        Some((builtin, _)) if TEST_BUILTINS.contains(builtin) => {
            !evaluates_code(&argv.iter().copied().map(Some).collect::<Vec<_>>())
        }
        _ => false,
    }
}

/// Whether a `printf` format holds a `PRINTF_COUNT` directive.
fn counts_characters(format: &str) -> bool {
    let format = format.replace(PRINTF_PERCENT, "");
    format.split('%').skip(1).any(|directive| {
        directive
            .trim_start_matches(|letter: char| {
                letter.is_ascii_digit() || PRINTF_MODIFIERS.contains(letter)
            })
            .starts_with(PRINTF_COUNT)
    })
}

fn plain_name(name: Option<&str>) -> bool {
    name.is_some_and(plain_identifier)
}

fn option_letters_in(operands: &[Option<&str>], letters: &str) -> bool {
    operands.iter().any(|operand| {
        operand
            .and_then(|operand| operand.strip_prefix('-'))
            .is_some_and(|cluster| cluster.chars().any(|letter| letters.contains(letter)))
    })
}

/// Whether `read` names a variable, through `-a` or as an operand, that is not a plain identifier.
fn read_names_code(operands: &[Option<&str>]) -> bool {
    let mut operands = operands.iter().copied();
    while let Some(operand) = operands.next() {
        let Some(operand) = operand else {
            return true;
        };
        if operand == END_OF_OPTIONS {
            break;
        }
        let Some(cluster) = operand
            .strip_prefix('-')
            .filter(|cluster| !cluster.is_empty())
        else {
            return !plain_identifier(operand) || operands.any(|name| !plain_name(name));
        };
        for (offset, letter) in cluster.char_indices() {
            if !READ_VALUED_FLAGS.contains(letter) {
                continue;
            }
            let attached = &cluster[offset + letter.len_utf8()..];
            let value = if attached.is_empty() {
                operands.next().flatten()
            } else {
                Some(attached)
            };
            if letter == READ_ARRAY_FLAG && !plain_name(value) {
                return true;
            }
            break;
        }
    }
    operands.any(|name| !plain_name(name))
}

fn unset_effect<'a>(operands: &[&'a str]) -> VariableEffect<'a> {
    let mut operands = operands.iter().copied().peekable();
    while let Some(option) = operands.next_if(|operand| operand.starts_with('-')) {
        match option {
            END_OF_OPTIONS => break,
            UNSET_VARIABLE_FLAG => {}
            _ => return VariableEffect::Changes,
        }
    }
    let names: Vec<_> = operands.collect();
    if names.iter().all(|name| plain_identifier(name)) {
        VariableEffect::Clears(names)
    } else {
        VariableEffect::Changes
    }
}

fn set_effect(operands: &[&str]) -> VariableEffect<'static> {
    if matches!(operands, [] | ["-o" | "+o"]) {
        return VariableEffect::Prints;
    }
    let mut operands = operands.iter();
    while let Some(option) = operands.next() {
        let Some(cluster) = option.strip_prefix(OPTION_PREFIXES) else {
            return VariableEffect::Changes;
        };
        let (flags, named) = cluster
            .strip_suffix(NAMED_OPTION_FLAG)
            .map_or((cluster, false), |flags| (flags, true));
        if (flags.is_empty() && !named) || !flags.chars().all(|flag| INERT_SET_FLAGS.contains(flag))
        {
            return VariableEffect::Changes;
        }
        if named
            && !operands
                .next()
                .is_some_and(|name| INERT_SET_OPTIONS.contains(name))
        {
            return VariableEffect::Changes;
        }
    }
    VariableEffect::Options
}

/// `declare`, `typeset`, and `local` print with `-p`, of every variable or of the ones named, and
/// with no operands at all.
fn declaration_effect(operands: &[&str]) -> VariableEffect<'static> {
    let options = operands
        .iter()
        .take_while(|operand| operand.starts_with(OPTION_PREFIXES))
        .count();
    let (options, names) = operands.split_at(options);
    let prints = options.iter().all(|option| *option == PRINT_FLAG)
        && (names.is_empty() || !options.is_empty())
        && names.iter().all(|name| plain_identifier(name));
    if prints {
        VariableEffect::Prints
    } else {
        VariableEffect::Changes
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        VariableEffect, evaluates_code, names_variables, plain_identifier, tests_or_prints,
        variable_builtin, variable_effect, variable_name,
    };

    const UNDECODABLE: &str = "?";

    fn effect(source: &str) -> Option<VariableEffect<'_>> {
        variable_effect(&source.split_whitespace().collect::<Vec<_>>())
    }

    #[test]
    fn unset_clears_only_the_variables_the_source_names() {
        for (source, names) in [
            ("unset", &[][..]),
            ("unset FOO", &["FOO"][..]),
            ("unset -v FOO _bar2", &["FOO", "_bar2"][..]),
            ("unset -- PATH", &["PATH"][..]),
        ] {
            assert_eq!(
                effect(source),
                Some(VariableEffect::Clears(names.to_vec())),
                "{source}"
            );
        }
        for source in [
            "unset -f f",
            "unset -n ref",
            "unset a[0]",
            "unset 1x",
            "unset FOO -f",
        ] {
            assert_eq!(effect(source), Some(VariableEffect::Changes), "{source}");
        }
    }

    #[test]
    fn set_is_inert_only_for_failure_and_tracing_options() {
        for source in [
            "set -e",
            "set -euo pipefail",
            "set +x",
            "set -o errexit -o nounset",
            "set +o pipefail",
            "set -ex -u",
        ] {
            assert_eq!(effect(source), Some(VariableEffect::Options), "{source}");
        }
        for source in ["set", "set -o", "set +o"] {
            assert_eq!(effect(source), Some(VariableEffect::Prints), "{source}");
        }
        for source in [
            "set -k",
            "set -a",
            "set -f",
            "set -P",
            "set -",
            "set --",
            "set -- a",
            "set -o posix",
            "set -eo",
            "set -oe pipefail",
            "set foo",
        ] {
            assert_eq!(effect(source), Some(VariableEffect::Changes), "{source}");
        }
    }

    #[test]
    fn a_declaration_prints_only_without_setting_anything() {
        for source in [
            "export",
            "export -p",
            "readonly -p",
            "declare",
            "declare -p",
            "declare -p HOME PATH",
            "typeset -p x",
            "local",
        ] {
            assert_eq!(effect(source), Some(VariableEffect::Prints), "{source}");
        }
        for source in [
            "export A=1",
            "export A",
            "export -p A",
            "export -f f",
            "readonly A",
            "declare A",
            "declare -x A",
            "declare -i n=1",
            "declare -p A=1",
            "declare -p a[0]",
            "local x=1",
            "local -r x",
            "typeset +x A",
        ] {
            assert_eq!(effect(source), Some(VariableEffect::Changes), "{source}");
        }
    }

    #[test]
    fn only_variable_builtins_have_an_effect() {
        for source in ["printenv", "env A=1", "/usr/bin/unset A"] {
            assert_eq!(effect(source), None, "{source}");
        }
    }

    #[test]
    fn keeping_reads_the_cleared_names_and_every_option() {
        assert!(VariableEffect::Clears(vec!["FOO"]).keeps(&["PATH"]));
        assert!(!VariableEffect::Clears(vec!["FOO", "PATH"]).keeps(&["PATH"]));
        assert!(VariableEffect::Options.keeps(&["PATH"]));
        assert!(VariableEffect::Prints.keeps(&["PATH"]));
        assert!(!VariableEffect::Changes.keeps(&[]));
    }

    #[test]
    fn a_declared_name_ends_before_its_assignment_and_an_unset_one_never_does() {
        for (operand, name) in [
            ("A", "A"),
            ("A=1", "A"),
            ("A+=x", "A"),
            ("a[1]=x", "a[1]"),
            ("=x", ""),
        ] {
            assert_eq!(variable_name("export", operand), name, "{operand}");
        }
        assert_eq!(variable_name("unset", "A=1"), "A=1");
    }

    #[test]
    fn set_is_a_variable_builtin_whose_operands_name_no_variables() {
        assert!(variable_builtin("set") && !names_variables("set"));
        for builtin in ["unset", "export", "declare", "typeset", "readonly", "local"] {
            assert!(
                variable_builtin(builtin) && names_variables(builtin),
                "{builtin}"
            );
        }
        assert!(!variable_builtin("env"));
    }

    /// `?` stands for a word that does not decode.
    #[test_case("let x=1+2", true; "let")]
    #[test_case("read a[$(id)]", true; "read_into_a_subscript")]
    #[test_case("read -r line a[0]", true; "read_into_a_second_subscript")]
    #[test_case("read -a a[$(id)]", true; "read_into_an_array_subscript")]
    #[test_case("read -ra a[$(id)]", true; "read_into_a_clustered_array_subscript")]
    #[test_case("read ?", true; "read_into_an_undecodable_name")]
    #[test_case("printf -v a[$(id)] x", true; "printf_into_a_subscript")]
    #[test_case("printf -va[$(id)] x", true; "printf_into_an_attached_subscript")]
    #[test_case("printf -v ? x", true; "printf_into_an_undecodable_name")]
    #[test_case("printf ? x", true; "printf_with_an_undecodable_first_word")]
    #[test_case("test -v a[$(id)]", true; "test_of_a_subscript")]
    #[test_case("[ -R a[$(id)] ]", true; "bracket_test_of_a_subscript")]
    #[test_case("[ ? a[$(id)] ]", true; "bracket_test_with_an_undecodable_operator")]
    #[test_case("test ? a[$(id)]", true; "test_with_an_undecodable_operator")]
    #[test_case("wait -n -p a[$(id)]", true; "wait_into_a_subscript")]
    #[test_case("mapfile -C cb arr", true; "mapfile_callback")]
    #[test_case("readarray -tC cb arr", true; "readarray_clustered_callback")]
    #[test_case("compgen -C cb x", true; "compgen_command")]
    #[test_case("compgen -F f x", true; "compgen_function")]
    #[test_case("compgen -W $(id) x", true; "compgen_words")]
    #[test_case("declare -i n=y", true; "declare_integer")]
    #[test_case("local -ri n", true; "local_clustered_integer")]
    #[test_case("read -r line", false; "read_into_a_name")]
    #[test_case("read -p ? -r line", false; "read_with_an_undecodable_prompt")]
    #[test_case("read -a arr", false; "read_into_an_array")]
    #[test_case("printf -v out %s x", false; "printf_into_a_name")]
    #[test_case("printf %s ?", false; "printf_of_an_undecodable_argument")]
    #[test_case("test -v name", false; "test_of_a_name")]
    #[test_case("test -f a[0]", false; "test_of_a_file")]
    #[test_case("[ ? = b ]", false; "bracket_test_of_an_undecodable_string")]
    #[test_case("[ ? -eq 1 ]", false; "bracket_test_of_an_undecodable_number")]
    #[test_case("[ -n ? ]", false; "bracket_test_of_an_undecodable_operand")]
    #[test_case("[ ? ]", false; "bracket_test_of_an_undecodable_word")]
    #[test_case("wait -n -p pid", false; "wait_into_a_name")]
    #[test_case("wait 1", false; "wait_for_a_job")]
    #[test_case("mapfile -t arr", false; "mapfile_without_a_callback")]
    #[test_case("compgen -c x", false; "compgen_of_commands")]
    #[test_case("declare -x a=b", false; "declare_exported")]
    #[test_case("declare +i n", false; "declare_integer_removed")]
    #[test_case("echo let", false; "echo")]
    fn builtins_that_evaluate_their_words_are_told_apart(source: &str, evaluates: bool) {
        let argv: Vec<_> = source
            .split(' ')
            .map(|word| (word != UNDECODABLE).then_some(word))
            .collect();
        assert_eq!(evaluates_code(&argv), evaluates);
    }

    #[test_case("test -f x", true; "test_of_a_file")]
    #[test_case("[ -d x ]", true; "bracket_test_of_a_directory")]
    #[test_case("test -v name", true; "test_of_a_name")]
    #[test_case("printf %s x", true; "printf")]
    #[test_case("printf", true; "printf_alone")]
    #[test_case("test -v a[$(id)]", false; "test_of_a_subscript")]
    #[test_case("printf -v out x", false; "printf_into_a_name")]
    #[test_case("printf -vout x", false; "printf_into_an_attached_name")]
    #[test_case("printf -- -vout", true; "printf_of_a_format_that_looks_like_a_flag")]
    #[test_case("printf %d%%\\n 5", true; "printf_of_a_percentage")]
    #[test_case("printf %%n", true; "printf_of_a_percent_sign")]
    #[test_case("printf %%%n name", false; "printf_counting_behind_a_percent_sign")]
    #[test_case("printf %sx%n a name", false; "printf_counting_into_a_name")]
    #[test_case("printf -- %-05.3lln name", false; "printf_counting_with_modifiers")]
    #[test_case("echo x", false; "echo")]
    fn only_tests_and_prints_leave_the_shell_alone(source: &str, leaves_alone: bool) {
        assert_eq!(
            tests_or_prints(&source.split(' ').collect::<Vec<_>>()),
            leaves_alone
        );
    }

    #[test]
    fn a_plain_identifier_cannot_hold_a_subscript() {
        for name in ["A", "_", "_a1", "PATH"] {
            assert!(plain_identifier(name), "{name}");
        }
        for name in ["", "1a", "a[0]", "a[$(id)]", "a-b", "a.b", "é"] {
            assert!(!plain_identifier(name), "{name}");
        }
    }
}
