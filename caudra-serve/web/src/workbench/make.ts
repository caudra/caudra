import { indentUnit, LanguageSupport, StreamLanguage, type StreamParser, type StringStream } from "@codemirror/language"
import { EditorState, Prec } from "@codemirror/state"

const TAB = "\t"
const TAB_SIZE = 4
const DIRECTIVES = new Set(["include", "-include", "sinclude", "export", "unexport", "override", "private", "undefine", "vpath", "define", "endef"])
/** Directives after which the line may still be an assignment. */
const QUALIFIERS = new Set(["export", "override", "private"])
const CONDITIONALS = new Set(["ifeq", "ifneq", "ifdef", "ifndef", "else", "endif"])
const SPECIAL_TARGETS = new Set([".PHONY", ".SUFFIXES", ".DEFAULT", ".PRECIOUS", ".INTERMEDIATE", ".NOTINTERMEDIATE", ".SECONDARY", ".SECONDEXPANSION", ".DELETE_ON_ERROR", ".IGNORE", ".LOW_RESOLUTION_TIME", ".SILENT", ".EXPORT_ALL_VARIABLES", ".NOTPARALLEL", ".ONESHELL", ".POSIX"])
const FUNCTIONS = new Set(["subst", "patsubst", "strip", "findstring", "filter", "filter-out", "sort", "word", "words", "wordlist", "firstword", "lastword", "dir", "notdir", "suffix", "basename", "addsuffix", "addprefix", "join", "wildcard", "realpath", "abspath", "info", "error", "warning", "shell", "foreach", "if", "or", "and", "intcmp", "let", "call", "eval", "value", "file", "origin", "flavor", "guile"])
const BUILTIN_VARIABLES = new Set(["MAKE", "MAKEFLAGS", "MFLAGS", "MAKECMDGOALS", "MAKEFILES", "MAKEFILE_LIST", "MAKELEVEL", "MAKE_VERSION", "MAKE_HOST", "MAKE_RESTARTS", "MAKE_TERMOUT", "MAKE_TERMERR", "MAKESHELL", "CURDIR", "SHELL", "VPATH", "SUFFIXES", "GPATH", ".DEFAULT_GOAL", ".RECIPEPREFIX", ".VARIABLES", ".FEATURES", ".INCLUDE_DIRS", ".EXTRA_PREREQS", ".SHELLFLAGS", ".LOADED"])
const SHELL_KEYWORDS = new Set(["if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done", "case", "esac", "in", "function", "select"])
const DIRECTIVE = /^-?[a-z]+(?=\s|$)(?!\s*[:+?!]*=)/
const ASSIGNMENT_OPERATOR = /^(?::::=|::=|:=|\+=|\?=|!=|=)/
const ASSIGNMENT_AT = /:::=|::=|:=|\+=|\?=|!=|=/y
const RULE_COLON = /^(?:&:|::?)/
const CONTINUED = /(?:^|[^\\])(?:\\\\)*\\$/
const BLANK = /^\s*$/
const COMMENT_LINE = /^\s*#/
const LEADING_WORD = /^\s*(-?[\w.-]+)/
const AUTOMATIC = /^\$[@<^+?*|%]/
const AUTOMATIC_NAME = /^[@<^+?*|%][DF]?(?=[)}])/
const FUNCTION_NAME = /^[a-z-]+(?=\s)/
const VARIABLE_NAME = /^[^\s$:=#,(){}]+/
const REFERENCE_TEXT = /^[^\s$,(){}]+/
const SHELL_VARIABLE = /^\$\$(?:\{[^}]*\}?|[A-Za-z_]\w*|[?#@*!$0-9-])?/
const TRAILING_BACKSLASH = /^\\$/
const SHELL_OPERATOR = /^(?:&&|\|\||>>|[|;<>&])/
const SHELL_WORD = /^[^\s$'"#;&|<>\\()`]+/
const SHELL_WORD_BOUNDARY = /[\s;&|(]/
const RECIPE_MODIFIERS = /^[@+-]+/
const NAME = /^[^\s$:+?!=#]+/
const TARGET = /^(?:[^\s:$#;%&]|&(?!:))+/
const PREREQUISITE = /^[^\s$#;|:%]+/
const VALUE_TEXT = /^[^\s$#\\]+/
const DIRECTIVE_TEXT = /^[^\s$#"'(),]+/
const DEFINE_TEXT = /^[^$]+/
const DIRECTIVE_STRING = /^(?:"[^"]*"?|'[^']*'?)/
const CLOSERS: Record<string, string> = { "(": ")", "{": "}" }

/** What the rest of the current logical line is: `start` until the first word says, `pending`
 * a line that has not yet shown a `:` or an assignment and continues on the next. */
type Mode = "start" | "pending" | "name" | "targets" | "prerequisites" | "value" | "recipe" | "directive" | "comment" | "define"

interface State {
  mode: Mode
  /** Inside a rule's recipe block, where a tab-led line is a recipe line. */
  recipe: boolean
  /** The current line ends in an unescaped `\`, so the next line keeps `mode`. */
  continues: boolean
  /** The closers of the open `$(`, `${`, and the parentheses inside them, innermost last. */
  refs: string[]
  /** The shell quote open in a recipe, or null outside one. */
  quote: string | null
  /** How many `define` bodies the line sits inside. */
  define: number
  /** The next recipe token may be an `@`, `-`, or `+` modifier. */
  prefix: boolean
}

function matched(stream: StringStream, pattern: RegExp): string | null {
  const match = stream.match(pattern) as RegExpMatchArray | null
  return match ? match[0] : null
}

/** Whether `text` assigns a variable or states a rule, judged by whichever of an assignment
 * operator or a `:` comes first outside references. */
function classify(text: string): "assignment" | "rule" | null {
  let depth = 0
  for (let at = 0; at < text.length; at++) {
    const char = text[at]
    if (char === "$") {
      if (CLOSERS[text[at + 1]] !== undefined) depth++
      at++
    } else if (depth > 0) {
      if (char === "(" || char === "{") depth++
      else if (char === ")" || char === "}") depth--
    } else if (char === "\\") at++
    else if (char === "#" || char === ";") return null
    else {
      ASSIGNMENT_AT.lastIndex = at
      if (ASSIGNMENT_AT.test(text)) return "assignment"
      if (char === ":") return "rule"
    }
  }
  return null
}

/** A `$` reference: `$(…)` and `${…}` open, the rest is one token. */
function dollar(stream: StringStream, state: State): string | null {
  const opener = stream.string[stream.pos + 1]
  if (opener !== undefined && CLOSERS[opener] !== undefined) {
    stream.pos += 2
    state.refs.push(CLOSERS[opener])
    return "punctuation"
  }
  if (state.mode === "recipe" && state.refs.length === 0) {
    if (state.quote === "'" && stream.match("$$")) return "string"
    if (stream.match(SHELL_VARIABLE)) return "variableName"
  }
  if (stream.match("$$")) return "escape"
  if (stream.match(AUTOMATIC)) return "variableName.special"
  stream.next()
  return stream.next() === undefined ? null : "variableName"
}

function referenceName(stream: StringStream): string | null {
  if (stream.match(AUTOMATIC_NAME)) return "variableName.special"
  const call = stream.match(FUNCTION_NAME, false) as RegExpMatchArray | null
  if (call !== null && FUNCTIONS.has(call[0])) {
    stream.pos += call[0].length
    return "variableName.function"
  }
  const name = matched(stream, VARIABLE_NAME)
  if (name === null) return null
  return BUILTIN_VARIABLES.has(name) ? "variableName.standard" : "variableName"
}

function reference(stream: StringStream, state: State): string | null {
  const before = stream.string.slice(stream.pos - 2, stream.pos)
  if (before === "$(" || before === "${") {
    const name = referenceName(stream)
    if (name !== null) return name
  }
  if (stream.eatSpace()) return null
  const char = stream.peek()!
  const closer = state.refs[state.refs.length - 1]
  if (char === "$") return dollar(stream, state)
  stream.next()
  if (char === closer) {
    state.refs.pop()
    return "punctuation"
  }
  if (CLOSERS[char] === closer) {
    state.refs.push(closer)
    return "punctuation"
  }
  if (char === ",") return "separator"
  stream.match(REFERENCE_TEXT)
  return null
}

function comment(stream: StringStream, state: State): string {
  state.mode = "comment"
  stream.skipToEnd()
  return "lineComment"
}

function start(stream: StringStream, state: State): string | null {
  if (stream.eatSpace()) return null
  const directive = stream.match(DIRECTIVE, false) as RegExpMatchArray | null
  const word = directive?.[0]
  if (word !== undefined && (DIRECTIVES.has(word) || CONDITIONALS.has(word))) {
    stream.pos += word.length
    if (CONDITIONALS.has(word)) {
      if (word !== "else") state.mode = "directive"
      return "controlKeyword"
    }
    if (word === "define") state.define++
    if (word === "endef") state.define = Math.max(0, state.define - 1)
    if (word === "define" || word === "undefine") state.mode = "name"
    else if (!QUALIFIERS.has(word)) state.mode = "directive"
    return "keyword"
  }
  const kind = classify(stream.string.slice(stream.pos))
  if (kind === "rule") {
    state.mode = "targets"
    state.recipe = true
    return targets(stream, state)
  }
  if (kind === "assignment") {
    state.mode = "name"
    return name(stream, state)
  }
  state.mode = state.continues ? "pending" : "value"
  return value(stream, state)
}

function name(stream: StringStream, state: State): string | null {
  if (stream.eatSpace()) return null
  if (stream.peek() === "$") return dollar(stream, state)
  if (stream.match(ASSIGNMENT_OPERATOR)) {
    state.mode = "value"
    return "operator"
  }
  if (!stream.match(NAME)) stream.next()
  return "variableName.definition"
}

function targets(stream: StringStream, state: State): string | null {
  if (stream.eatSpace()) return null
  if (stream.peek() === "$") return dollar(stream, state)
  if (stream.match(RULE_COLON)) {
    if (classify(stream.string.slice(stream.pos)) === "assignment") {
      state.mode = "start"
      state.recipe = false
    } else state.mode = "prerequisites"
    return "operator"
  }
  if (stream.eat("%")) return "variableName.special"
  const target = matched(stream, TARGET)
  if (target === null) {
    stream.next()
    return null
  }
  return SPECIAL_TARGETS.has(target) ? "keyword" : "variableName.function.definition"
}

function prerequisites(stream: StringStream, state: State): string | null {
  if (stream.eatSpace()) return null
  const char = stream.peek()
  if (char === "$") return dollar(stream, state)
  if (char === "#") return comment(stream, state)
  if (char === ";") {
    stream.next()
    state.mode = "recipe"
    state.prefix = true
    return "operator"
  }
  if (stream.eat("%")) return "variableName.special"
  if (stream.match(PREREQUISITE)) return null
  stream.next()
  return "operator"
}

function value(stream: StringStream, state: State): string | null {
  if (stream.eatSpace()) return null
  const char = stream.peek()
  if (char === "$") return dollar(stream, state)
  if (char === "#") return comment(stream, state)
  if (stream.match("\\#")) return "escape"
  if (!stream.match(VALUE_TEXT)) stream.next()
  return null
}

function directive(stream: StringStream, state: State): string | null {
  if (stream.eatSpace()) return null
  const char = stream.peek()
  if (char === "$") return dollar(stream, state)
  if (char === "#") return comment(stream, state)
  if (stream.match(DIRECTIVE_STRING)) return "string"
  if (stream.eat(",")) return "separator"
  if (stream.eat("(") || stream.eat(")")) return "punctuation"
  if (!stream.match(DIRECTIVE_TEXT)) stream.next()
  return null
}

function defineBody(stream: StringStream, state: State): string | null {
  if (stream.peek() === "$") return dollar(stream, state)
  stream.match(DEFINE_TEXT)
  return null
}

/** The rest of a shell string, up to its closing quote or a `$` that make expands first. */
function quoted(stream: StringStream, state: State): string {
  const quote = state.quote!
  while (!stream.eol() && stream.peek() !== "$") {
    const char = stream.next()
    if (char === "\\" && quote === "\"") stream.next()
    else if (char === quote) {
      state.quote = null
      break
    }
  }
  return "string"
}

function shellWordStart(stream: StringStream): boolean {
  return stream.pos === 0 || SHELL_WORD_BOUNDARY.test(stream.string[stream.pos - 1])
}

function recipe(stream: StringStream, state: State): string | null {
  if (state.quote !== null) return stream.peek() === "$" ? dollar(stream, state) : quoted(stream, state)
  if (stream.eatSpace()) return null
  if (state.prefix) {
    state.prefix = false
    if (stream.match(RECIPE_MODIFIERS)) return "modifier"
  }
  const char = stream.peek()!
  if (char === "$") return dollar(stream, state)
  if (char === "'" || char === "\"") {
    stream.next()
    state.quote = char
    return quoted(stream, state)
  }
  if (char === "#" && shellWordStart(stream)) {
    stream.skipToEnd()
    return "lineComment"
  }
  if (stream.match(TRAILING_BACKSLASH)) return "escape"
  if (stream.match(SHELL_OPERATOR)) return "operator"
  const word = matched(stream, SHELL_WORD)
  if (word !== null) return SHELL_KEYWORDS.has(word) ? "keyword" : null
  stream.next()
  if (char === "\\") stream.next()
  return null
}

/** Sets the mode a physical line starts in, unless it continues the line before. */
function beginLine(stream: StringStream, state: State) {
  const continued = state.continues
  state.continues = CONTINUED.test(stream.string)
  if (state.define > 0) {
    state.refs = []
    const word = stream.string.match(LEADING_WORD)?.[1]
    state.mode = word === "define" || word === "endef" ? "start" : "define"
    return
  }
  if (continued) {
    if (state.mode === "pending") state.mode = "start"
    return
  }
  state.refs = []
  state.quote = null
  if (state.recipe && stream.peek() === TAB) {
    state.mode = "recipe"
    state.prefix = true
    return
  }
  if (BLANK.test(stream.string)) {
    state.mode = "start"
    return
  }
  if (COMMENT_LINE.test(stream.string)) {
    state.mode = "comment"
    return
  }
  if (!CONDITIONALS.has(stream.string.match(LEADING_WORD)?.[1] ?? "")) state.recipe = false
  state.mode = "start"
}

const MODES: Record<Mode, (stream: StringStream, state: State) => string | null> = {
  start,
  pending: value,
  name,
  targets,
  prerequisites,
  value,
  recipe,
  directive,
  comment,
  define: defineBody,
}

/** A line-by-line GNU make highlighter: rules, assignments, directives, `define` bodies,
 * references and function calls, and recipes as shell, across `\` continuations. */
const parser: StreamParser<State> = {
  name: "make",
  startState: () => ({ mode: "start", recipe: false, continues: false, refs: [], quote: null, define: 0, prefix: false }),
  copyState: state => ({ ...state, refs: [...state.refs] }),
  blankLine: state => {
    state.continues = false
    state.quote = null
    state.refs = []
  },
  token(stream, state) {
    if (stream.sol()) beginLine(stream, state)
    if (state.refs.length > 0) return reference(stream, state)
    return MODES[state.mode](stream, state)
  },
  indent: (state, _textAfter, context) => state.recipe ? context.unit : null,
  languageData: { commentTokens: { line: "#" } },
}

const makeLanguage = StreamLanguage.define(parser)

/** Make needs real tabs before recipes, whatever indentation the file seems to use. */
export function make(): LanguageSupport {
  return new LanguageSupport(makeLanguage, [Prec.high(indentUnit.of(TAB)), Prec.high(EditorState.tabSize.of(TAB_SIZE))])
}
