import { closes, openedBy, type Heredoc } from "@/highlight/heredoc"
import { SHELL, syntaxName } from "@/highlight/languages"
import type { SyntaxClass } from "@/highlight/tokens"

/** Words that shape the commands around them rather than run one. */
const KEYWORDS = new Set(["if", "then", "else", "elif", "fi", "case", "esac", "for", "select", "while", "until", "do", "done", "function", "time", "coproc", "!", "{", "}", "[[", "]]"])
/** Keywords whose next word is a name or a value, not a command. */
const NAMING = new Set(["for", "select", "case", "function"])
/** Keywords whose list of values starts with `in`. */
const LISTING = new Set(["for", "select", "case"])
const IN = "in"
const CLOSING_TEST = "]]"
/** What ends one command and starts the next. */
const OPERATORS = ["&&", "||", ";;", "|&", "|", ";", "&", "(", ")"]
const REDIRECT = /\d*(?:<<-|<<<|<<|&>>|&>|>>|>&|<&|>\||<>|>|<)/y
const HEREDOC_OPERATORS = new Set(["<<", "<<-"])
const VARIABLE = /\$(?:\{[^}\n]*\}|[A-Za-z_][A-Za-z0-9_]*|[0-9#?@*$!-])/y
const SUBSTITUTION = "$("
const BACKTICK = "`"
const ASSIGNMENT = /[A-Za-z_][A-Za-z0-9_]*\+?=/y
const NUMBER = /^\d+$/
const OPTION = /^--?[^=]+/
const BLANKS = /[ \t]*/y
const LEADING_TABS = /^\t*/
const WORD_END = /[\s|&;()<>"'`$\\]/
const DELIMITER_END = /[\s|&;()<>]/
const WHITESPACE = /\s/

/** Where a shell block's colours go: `paint` colours a run, and `embed` colours a heredoc body in
 * the language (from `syntaxName`) it feeds, answering false when that language has no parser loaded. */
export interface ShellPainter {
  paint(from: number, to: number, syntax: SyntaxClass): void
  embed(from: number, to: number, language: string): boolean
}

/** The languages, from `syntaxName`, whose parsers colour the heredoc bodies of shell `text`. */
export function heredocLanguages(text: string): string[] {
  const languages = new Set<string>()
  for (const line of text.split("\n")) {
    const language = syntaxName(openedBy(line)?.language ?? null)
    if (language && language !== SHELL) languages.add(language)
  }
  return [...languages]
}

/** Colours the shell commands in `text` from `from` to `to` the way the web's shell grammar does:
 * comments, keywords and operators, command names, options, variables and strings. A heredoc body
 * takes the colours of the language its command reads, the shell's for a shell, and is one string
 * for any other program, like the TUI and the web. */
export function paintShell(text: string, from: number, to: number, painter: ShellPainter) {
  const { paint } = painter
  let at = from
  let lineStart = from
  /** Whether the line began outside any quote, so a heredoc it opens is a real one. */
  let clean = true
  let command = true
  let wordStart = true
  let naming: string | null = null

  const closeAfter = (end: number) => {
    const last = text.lastIndexOf("\n", end - 1)
    if (last >= at) {
      lineStart = last + 1
      clean = false
    }
    at = end
  }

  while (at < to) {
    const char = text[at]!
    if (char === "\n") {
      const opening = clean ? openedBy(text.slice(lineStart, at).replace(/\r$/, "")) : null
      at += 1
      lineStart = at
      clean = true
      command = true
      wordStart = true
      naming = null
      if (opening) at = lineStart = heredoc(text, at, to, opening, painter)
      continue
    }
    if (WHITESPACE.test(char)) {
      at += 1
      wordStart = true
      continue
    }
    if (char === "#" && wordStart) {
      const end = lineEnd(text, at, to)
      paint(at, end, "comment")
      at = end
      continue
    }
    if (char === "\\") {
      if (text[at + 1] === "\n") lineStart = at + 2
      at = Math.min(at + 2, to)
      wordStart = false
      command = false
      continue
    }
    if (char === "'" || (char === "$" && text[at + 1] === "'")) {
      const ansi = char === "$"
      const end = closingQuote(text, at + (ansi ? 2 : 1), to, "'", ansi)
      paint(at, end, "string")
      closeAfter(end)
      wordStart = false
      command = false
      continue
    }
    if (char === '"') {
      closeAfter(doubleQuoted(text, at, to, paint))
      wordStart = false
      command = false
      continue
    }
    if (text.startsWith(SUBSTITUTION, at) || char === BACKTICK) {
      const length = char === BACKTICK ? 1 : SUBSTITUTION.length
      paint(at, at + length, "keyword")
      at += length
      command = true
      wordStart = true
      continue
    }
    if (char === "$") {
      VARIABLE.lastIndex = at
      const end = VARIABLE.test(text) ? Math.min(VARIABLE.lastIndex, to) : at + 1
      if (end > at + 1) paint(at, end, "variable")
      at = end
      wordStart = false
      command = false
      continue
    }
    REDIRECT.lastIndex = at
    if ((wordStart || char === "<" || char === ">") && REDIRECT.test(text) && REDIRECT.lastIndex <= to) {
      const operator = text.slice(at, REDIRECT.lastIndex).replace(/^\d+/, "")
      const end = HEREDOC_OPERATORS.has(operator) ? delimiterEnd(text, REDIRECT.lastIndex, to) : REDIRECT.lastIndex
      paint(at, end, "keyword")
      at = end
      wordStart = true
      continue
    }
    const operator = OPERATORS.find((candidate) => text.startsWith(candidate, at))
    if (operator) {
      paint(at, at + operator.length, "keyword")
      at += operator.length
      command = true
      wordStart = true
      naming = null
      continue
    }
    let end = at + 1
    while (end < to && !WORD_END.test(text[end]!)) end++
    const word = text.slice(at, end)
    const whole = end >= to || WHITESPACE.test(text[end]!) || OPERATORS.some((candidate) => text.startsWith(candidate, end))
    if (wordStart) {
      const equals = command ? assignment(text, at, end) : null
      if (command && whole && KEYWORDS.has(word)) {
        paint(at, end, "keyword")
        if (NAMING.has(word)) {
          command = false
          naming = LISTING.has(word) ? word : null
        }
      } else if (equals !== null) {
        const sign = text[equals - 2] === "+" ? equals - 2 : equals - 1
        paint(at, sign, "variable")
        paint(sign, equals, "keyword")
      } else if (command) {
        paint(at, end, "entity")
        command = false
      } else if (whole && ((word === IN && naming) || word === CLOSING_TEST)) {
        paint(at, end, "keyword")
        naming = null
      } else if (OPTION.test(word)) {
        paint(at, at + OPTION.exec(word)![0].length, "constant")
      } else if (NUMBER.test(word)) {
        paint(at, end, "constant")
      }
    }
    at = end
    wordStart = false
  }
}

/** Colours the heredoc that starts at `bodyStart` and its closing delimiter: where the shell reads on. */
function heredoc(text: string, bodyStart: number, to: number, opening: Heredoc, painter: ShellPainter): number {
  let closing = bodyStart
  while (closing < to && !closes(opening, text.slice(closing, lineEnd(text, closing, to)))) closing = lineEnd(text, closing, to) + 1
  const bodyEnd = Math.min(closing, to)
  if (bodyEnd > bodyStart) {
    const language = syntaxName(opening.language)
    if (language === SHELL) paintShell(text, bodyStart, bodyEnd, painter)
    else if (!language || !painter.embed(bodyStart, bodyEnd, language)) painter.paint(bodyStart, bodyEnd, "string")
  }
  if (closing >= to) return to
  const end = lineEnd(text, closing, to)
  const delimiter = closing + (opening.stripTabs ? text.slice(closing, end).match(LEADING_TABS)![0].length : 0)
  painter.paint(delimiter, delimiter + opening.delimiter.length, "keyword")
  return end
}

/** Where the `NAME=` that starts the word from `at` to `end` ends, if it starts with one. */
function assignment(text: string, at: number, end: number): number | null {
  ASSIGNMENT.lastIndex = at
  return ASSIGNMENT.test(text) && ASSIGNMENT.lastIndex <= end ? ASSIGNMENT.lastIndex : null
}

function lineEnd(text: string, at: number, to: number): number {
  const end = text.indexOf("\n", at)
  return end === -1 || end > to ? to : end
}

/** Where a quote that `quote` opened before `at` ends, just past its closing quote. */
function closingQuote(text: string, at: number, to: number, quote: string, escapes: boolean): number {
  for (let index = at; index < to; index++) {
    if (escapes && text[index] === "\\") index++
    else if (text[index] === quote) return index + 1
  }
  return to
}

/** Colours a double-quoted string from `at`, with the variables it expands, and answers where it ends. */
function doubleQuoted(text: string, at: number, to: number, paint: ShellPainter["paint"]): number {
  let from = at
  let index = at + 1
  while (index < to) {
    const char = text[index]!
    if (char === "\\") {
      index += 2
      continue
    }
    if (char === '"') {
      paint(from, index + 1, "string")
      return index + 1
    }
    VARIABLE.lastIndex = index
    if (char === "$" && VARIABLE.test(text) && VARIABLE.lastIndex <= to) {
      paint(from, index, "string")
      paint(index, VARIABLE.lastIndex, "variable")
      from = index = VARIABLE.lastIndex
      continue
    }
    index++
  }
  paint(from, to, "string")
  return to
}

/** Where the delimiter word after a heredoc operator at `at` ends, its quotes included. */
function delimiterEnd(text: string, at: number, to: number): number {
  BLANKS.lastIndex = at
  BLANKS.test(text)
  let index = BLANKS.lastIndex
  while (index < to && !DELIMITER_END.test(text[index]!)) {
    const char = text[index]!
    if (char === "'" || char === '"') index = closingQuote(text, index + 1, to, char, false)
    else index += char === "\\" ? 2 : 1
  }
  return Math.min(index, to)
}
