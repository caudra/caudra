import { LanguageSupport, StreamLanguage, type StreamParser, type StringStream } from "@codemirror/language"

const KEYWORDS = new Set(["let", "set", "show", "if", "else", "for", "in", "while", "break", "continue", "return", "import", "include", "context", "as"])
/** Keywords that, after a `#` in markup, open code running to the end of the line or a `;`. */
const STATEMENTS = new Set(["let", "set", "show", "if", "for", "while", "import", "include", "context", "return", "break", "continue"])
const OPERATOR_WORDS = new Set(["and", "or", "not"])
const BOOLEANS = new Set(["true", "false"])
const ATOMS = new Set(["none", "auto"])
const IDENTIFIER = /^[\p{XID_Start}_][\p{XID_Continue}-]*/u
const FIELD_START = /^\.(?=[\p{XID_Start}_])/u
const NAMED_ARGUMENT = /^\s*:/
const NUMBER = /^(?:0x[\da-fA-F]+|0o[0-7]+|0b[01]+|(?:\d+(?:\.\d+)?|\.\d+)(?:e[+-]?\d+)?(?:pt|mm|cm|in|em|fr|deg|rad|%)?)/
const MATH_NUMBER = /^\d+(?:\.\d+)?/
const MATH_IDENTIFIER = /^\p{L}+(?:\.\p{L}+)*/u
const MATH_OPERATOR = /^[-+*/=<>!^_&|,;:'.~]+/
const OPERATOR = /^(?:=>|\.\.|[-+*/=<>!]=?|[.,;:])/
const HEADING = /^[ \t]*=+(?=\s|$)/
const LIST_MARKER = /^[ \t]*(?:[-+]|\d+\.|\/)(?=\s|$)/
const LABEL = /^<[\p{XID_Start}_][\p{XID_Continue}\-:.]*>/u
const REFERENCE = /^@[\p{XID_Start}_](?:[\p{XID_Continue}-]|[:.](?=\p{XID_Continue}))*/u
const URL = /^https?:\/\/[^\s<>"()[\]]+/
const ESCAPE = /^\\(?:u\{[\da-fA-F]+\}|\S)?/
const TEXT = /^(?:(?!https?:\/\/)[^\s\\#*_`$<@[\]/])+/u
const WORD_CHAR = /[\p{L}\p{N}]/u
const TICKS = /^`+/
/** Two backticks are an empty raw; three or more open a block that the same run closes. */
const EMPTY_RAW_TICKS = 2
const INLINE_RAW = "`"
const OPENERS: Record<string, Frame> = { "(": "paren", "[": "content", "{": "code" }
const BRACKET_STYLES: Record<string, string> = { "(": "paren", ")": "paren", "[": "squareBracket", "]": "squareBracket", "{": "brace", "}": "brace" }
const CLOSERS: Record<string, Frame> = { ")": "paren", "}": "code" }

/** `markup` is the document, `content` a `[…]` block, `code` a `{…}` block, `paren` a `(…)`
 * group, `statement` the code a `#let` or such opens in markup, `expr` an embedded `#name`
 * that `.field`, `(…)`, and `[…]` may still continue, and `math` a `$…$`. */
type Frame = "markup" | "content" | "code" | "paren" | "statement" | "expr" | "math"

interface State {
  stack: Frame[]
  /** How many `/*` the current position sits inside. */
  comment: number
  /** The backticks that close the open raw, or null outside one. */
  raw: string | null
  string: boolean
  heading: boolean
  strong: boolean
  emphasis: boolean
  /** The next name in code is the one a `let` binds. */
  defining: boolean
}

const top = (state: State) => state.stack[state.stack.length - 1]

function matched(stream: StringStream, pattern: RegExp): string | null {
  const match = stream.match(pattern) as RegExpMatchArray | null
  return match ? match[0] : null
}

function blockComment(stream: StringStream, state: State): string {
  while (!stream.eol()) {
    if (stream.match("/*")) state.comment++
    else if (stream.match("*/")) {
      if (--state.comment === 0) break
    } else stream.next()
  }
  return "blockComment"
}

function comment(stream: StringStream, state: State): string | null {
  if (stream.match("//")) {
    stream.skipToEnd()
    return "lineComment"
  }
  if (!stream.match("/*")) return null
  state.comment = 1
  return blockComment(stream, state)
}

function rawBody(stream: StringStream, state: State): string {
  const fence = state.raw!
  const end = stream.string.indexOf(fence, stream.pos)
  if (end < 0) stream.skipToEnd()
  else {
    stream.pos = end + fence.length
    state.raw = null
  }
  return "monospace"
}

function raw(stream: StringStream, state: State): string {
  const ticks = matched(stream, TICKS)!
  if (ticks.length === EMPTY_RAW_TICKS) return "monospace"
  state.raw = ticks.length > EMPTY_RAW_TICKS ? ticks : INLINE_RAW
  return rawBody(stream, state)
}

function stringBody(stream: StringStream, state: State): string {
  state.string = true
  while (!stream.eol()) {
    const char = stream.next()
    if (char === "\\") stream.next()
    else if (char === "\"") {
      state.string = false
      break
    }
  }
  return "string"
}

function identifier(stream: StringStream, state: State, word: string, from: number): string {
  if (KEYWORDS.has(word)) {
    state.defining = word === "let"
    return "keyword"
  }
  if (OPERATOR_WORDS.has(word)) return "operatorKeyword"
  if (BOOLEANS.has(word)) return "bool"
  if (ATOMS.has(word)) return "null"
  const next = stream.peek()
  const called = next === "(" || next === "["
  if (state.defining) {
    state.defining = false
    return called ? "variableName.function.definition" : "variableName.definition"
  }
  if (stream.string[from - 1] === ".") return called ? "propertyName.function" : "propertyName"
  if (top(state) === "paren" && NAMED_ARGUMENT.test(stream.string.slice(stream.pos))) return "propertyName"
  return called ? "variableName.function" : "variableName"
}

function open(stream: StringStream, state: State): string | null {
  const bracket = stream.peek()
  const frame = bracket === undefined ? undefined : OPENERS[bracket]
  if (frame === undefined) return null
  stream.next()
  state.stack.push(frame)
  return BRACKET_STYLES[bracket!]
}

/** The code a `#` embeds in markup or math, read after the `#`. */
function embed(stream: StringStream, state: State): string | null {
  const from = stream.pos
  const word = matched(stream, IDENTIFIER)
  if (word !== null) {
    state.stack.push(STATEMENTS.has(word) ? "statement" : "expr")
    return identifier(stream, state, word, from)
  }
  state.stack.push("expr")
  const bracket = open(stream, state)
  if (bracket !== null) return bracket
  if (stream.match(NUMBER)) return "number"
  if (stream.eat("\"")) return stringBody(stream, state)
  state.stack.pop()
  return null
}

/** The next piece of an embedded expression, or undefined once it ended. */
function continued(stream: StringStream, state: State): string | null | undefined {
  const bracket = stream.peek() === "{" ? null : open(stream, state)
  if (bracket !== null) return bracket
  if (stream.match(FIELD_START)) return "operator"
  const from = stream.pos
  const word = stream.string[from - 1] === "." ? matched(stream, IDENTIFIER) : null
  if (word !== null) return identifier(stream, state, word, from)
  state.stack.pop()
  return undefined
}

function markupStyle(state: State): string | null {
  const styles = [state.heading && "heading", state.strong && "strong", state.emphasis && "emphasis"].filter(Boolean)
  return styles.length ? styles.join(" ") : null
}

function inWord(stream: StringStream): boolean {
  const before = stream.string[stream.pos - 1]
  const after = stream.string[stream.pos + 1]
  return before !== undefined && after !== undefined && WORD_CHAR.test(before) && WORD_CHAR.test(after)
}

function markup(stream: StringStream, state: State): string | null {
  if (stream.sol()) {
    if (stream.match(HEADING)) {
      state.heading = true
      return "heading"
    }
    if (stream.match(LIST_MARKER)) return "list"
  }
  if (stream.eatSpace()) return markupStyle(state)
  const commented = comment(stream, state)
  if (commented !== null) return commented
  const next = stream.peek()
  if (next === "\\") {
    stream.match(ESCAPE)
    return "escape"
  }
  if (next === "`") return raw(stream, state)
  if (stream.eat("$")) {
    state.stack.push("math")
    return "processingInstruction"
  }
  if (stream.eat("#")) return embed(stream, state)
  if (stream.match(LABEL)) return "labelName"
  if (stream.match(REFERENCE)) return "link"
  if (stream.match(URL)) return "url"
  if ((next === "*" || next === "_") && !inWord(stream)) {
    stream.next()
    const before = markupStyle(state)
    if (next === "*") state.strong = !state.strong
    else state.emphasis = !state.emphasis
    return markupStyle(state) ?? before
  }
  if (next === "]" && top(state) === "content") {
    stream.next()
    state.stack.pop()
    return "squareBracket"
  }
  if (!stream.match(TEXT)) stream.next()
  return markupStyle(state)
}

function code(stream: StringStream, state: State): string | null {
  if (stream.eatSpace()) return null
  const commented = comment(stream, state)
  if (commented !== null) return commented
  const next = stream.peek()!
  if (stream.eat("\"")) return stringBody(stream, state)
  if (next === "`") return raw(stream, state)
  if (stream.eat("$")) {
    state.stack.push("math")
    return "processingInstruction"
  }
  if (stream.match(NUMBER)) return "number"
  const from = stream.pos
  const word = matched(stream, IDENTIFIER)
  if (word !== null) return identifier(stream, state, word, from)
  const bracket = open(stream, state)
  if (bracket !== null) return bracket
  if (CLOSERS[next] !== undefined) {
    stream.next()
    if (top(state) === CLOSERS[next]) state.stack.pop()
    return BRACKET_STYLES[next]
  }
  const operator = matched(stream, OPERATOR)
  if (operator === null) {
    stream.next()
    return null
  }
  if (operator === "=") state.defining = false
  if (operator === ";" && top(state) === "statement") state.stack.pop()
  return "operator"
}

function math(stream: StringStream, state: State): string | null {
  if (stream.eatSpace()) return null
  const commented = comment(stream, state)
  if (commented !== null) return commented
  if (stream.eat("$")) {
    state.stack.pop()
    return "processingInstruction"
  }
  if (stream.peek() === "\\") {
    stream.match(ESCAPE)
    return "escape"
  }
  if (stream.eat("\"")) return stringBody(stream, state)
  if (stream.eat("#")) return embed(stream, state)
  if (stream.match(MATH_NUMBER)) return "number"
  const word = matched(stream, MATH_IDENTIFIER)
  if (word !== null) {
    if ([...word].length === 1) return "variableName"
    return stream.peek() === "(" ? "variableName.function" : "variableName.standard"
  }
  if (stream.match(MATH_OPERATOR)) return "operator"
  stream.next()
  return null
}

/** Embedded code ends with its line, unless a bracket it opened is still open. */
function endLine(state: State) {
  state.heading = false
  while (top(state) === "statement" || top(state) === "expr") state.stack.pop()
}

/** A line-by-line Typst highlighter: markup with strong, emphasis, headings, lists, raw, labels,
 * references, and links; code after `#` and inside its brackets; and math between `$`. It
 * tracks brackets to tell the modes apart but builds no syntax tree. */
const parser: StreamParser<State> = {
  name: "typst",
  startState: () => ({ stack: ["markup"], comment: 0, raw: null, string: false, heading: false, strong: false, emphasis: false, defining: false }),
  copyState: state => ({ ...state, stack: [...state.stack] }),
  blankLine: state => {
    endLine(state)
    state.strong = false
    state.emphasis = false
  },
  token(stream, state) {
    if (stream.sol() && state.comment === 0 && state.raw === null && !state.string) endLine(state)
    if (state.comment > 0) return blockComment(stream, state)
    if (state.raw !== null) return rawBody(stream, state)
    if (state.string) return stringBody(stream, state)
    if (top(state) === "expr") {
      const style = continued(stream, state)
      if (style !== undefined) return style
    }
    const frame = top(state)
    if (frame === "math") return math(stream, state)
    if (frame === "markup" || frame === "content") return markup(stream, state)
    return code(stream, state)
  },
  languageData: { commentTokens: { line: "//", block: { open: "/*", close: "*/" } } },
}

const typstLanguage = StreamLanguage.define(parser)

export function typst(): LanguageSupport {
  return new LanguageSupport(typstLanguage)
}
