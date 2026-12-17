/** Heredoc bodies a shell line hands to another language, such as the Python
 * in `python3 - <<'PY'`. A port of `caudra-highlight/src/heredoc.rs`; both
 * read the cases in `caudra-highlight/testdata/heredoc.json`. */

/** Commands a heredoc commonly feeds, and the token of the language its body
 * is written in. A command is matched by name, then without a version suffix. */
const LANGUAGES = new Map([
  ["python", "python"],
  ["pypy", "python"],
  ["node", "js"],
  ["nodejs", "js"],
  ["deno", "js"],
  ["bun", "js"],
  ["ruby", "ruby"],
  ["perl", "perl"],
  ["php", "php"],
  ["lua", "lua"],
  ["bash", "bash"],
  ["sh", "bash"],
  ["zsh", "bash"],
  ["psql", "sql"],
  ["sqlite3", "sql"],
  ["mysql", "sql"],
])
const OPERATOR = "<<"
const HERE_STRING = "<"
const STRIP_TABS = "-"
const COMMENT = "#"
const ESCAPE = "\\"
const ASSIGNMENT = "="
const PATH_SEPARATOR = "/"
const QUOTES = ["'", '"']
const LEADING_BLANKS = /^[ \t]*/
const LEADING_TABS = /^\t*/
const TRAILING_LINE_ENDINGS = /[\n\r]*$/
const VERSION_SUFFIX = /[\d.]*$/
const WHITESPACE = /\s/
const WORDS = /\s+/
/** What ends one command and starts the next, so the last of these before the
 * operator starts the command the heredoc feeds. */
const COMMAND_BREAKS = ["|", "&", ";", "(", ")"]
const WORD_ENDS = [...COMMAND_BREAKS, "<", ">"]

export interface Heredoc {
  delimiter: string
  stripTabs: boolean
  /** The body's language token, or null when the shell colours it. */
  language: string | null
}

/** The first heredoc `line` opens outside quotes and comments. A here-string
 * (`<<<`) feeds one word, not the lines after it, so it opens nothing. */
export function openedBy(line: string): Heredoc | null {
  if (!line.includes(OPERATOR)) return null
  let quote: string | null = null
  let escaped = false
  let command = 0
  let wordStart = true
  for (let index = 0; index < line.length; index++) {
    const character = line[index]!
    const startsWord = wordStart
    wordStart = WHITESPACE.test(character)
    if (escaped) {
      escaped = false
    } else if (quote !== null) {
      if (character === quote) quote = null
      else if (quote !== "'" && character === ESCAPE) escaped = true
    } else if (character === ESCAPE) {
      escaped = true
    } else if (QUOTES.includes(character)) {
      quote = character
    } else if (character === COMMENT && startsWord) {
      return null
    } else if (line.startsWith(OPERATOR, index)) {
      const rest = line.slice(index + OPERATOR.length)
      if (!rest.startsWith(HERE_STRING)) return opening(line.slice(command, index), rest)
      index += OPERATOR.length
    } else if (COMMAND_BREAKS.includes(character)) {
      command = index + 1
      wordStart = true
    }
  }
  return null
}

/** Whether `line` is the delimiter, after the leading tabs `<<-` strips. */
export function closes(heredoc: Heredoc, line: string) {
  const trimmed = line.replace(TRAILING_LINE_ENDINGS, "")
  return (heredoc.stripTabs ? trimmed.replace(LEADING_TABS, "") : trimmed) === heredoc.delimiter
}

function opening(command: string, rest: string): Heredoc | null {
  const stripTabs = rest.startsWith(STRIP_TABS)
  const delimiter = delimiterOf(stripTabs ? rest.slice(STRIP_TABS.length) : rest)
  if (!delimiter) return null
  const name = command.split(WORDS).find((word) => word && !word.includes(ASSIGNMENT))
  return { delimiter, stripTabs, language: name === undefined ? null : language(name) }
}

/** The delimiter word with its quotes and escapes removed, which is the line
 * that ends the body. */
export function delimiterOf(rest: string) {
  let delimiter = ""
  let quote: string | null = null
  for (const character of rest.replace(LEADING_BLANKS, "")) {
    if (quote !== null) {
      if (character === quote) quote = null
      else delimiter += character
    } else if (QUOTES.includes(character)) {
      quote = character
    } else if (WHITESPACE.test(character) || WORD_ENDS.includes(character)) {
      break
    } else if (character !== ESCAPE) {
      delimiter += character
    }
  }
  return delimiter
}

function language(command: string) {
  const name = command.slice(command.lastIndexOf(PATH_SEPARATOR) + 1)
  return LANGUAGES.get(name) ?? LANGUAGES.get(name.replace(VERSION_SUFFIX, "")) ?? null
}
