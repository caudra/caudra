/** Shell commands laid out for reading: one statement to a line, long `&&`/`||` chains and
 * pipelines broken after their operators, and the variables a long command sets each on a line of
 * its own, so its name starts one. Bash reads the result as it read the source. Anything this does
 * not follow is left as written: what nests stays whole, as do the lines that open a heredoc.
 * `caudra-highlight/src/shell_format.rs` is a port; both read the cases in
 * `caudra-highlight/testdata/shell-format.json`. */

import { closes, delimiterOf, type Heredoc } from "@/highlight/heredoc"

const MAX_SOURCE = 16_384
const MAX_WIDTH = 80
/** How many pipelines an `&&`/`||` chain needs before it breaks however short it is. */
const MIN_CHAIN = 3
const INDENT = "  "
const CONTINUATION = " \\"
const ASSIGNMENT = /^[A-Za-z_][A-Za-z0-9_]*\+?=/
/** What a `#` follows when it starts a comment. */
const WORD_STARTS = " \t\n;&|()"
/** What ends a keyword. */
const WORD_ENDS = " \t\n;&|()<>"
/** What ends a run of plain characters. */
const PLAIN_ENDS = `${WORD_ENDS}"'\`$\\`
/** Keywords that open a compound command, and the word that closes each. */
const OPENERS = new Map([
  ["if", "fi"],
  ["case", "esac"],
  ["for", "done"],
  ["select", "done"],
  ["while", "done"],
  ["until", "done"],
  ["{", "}"],
  ["[[", "]]"],
])
const CLOSERS = new Set(OPENERS.values())
/** Openers whose next word is not a command. */
const NAMING = new Set(["case", "for", "select", "[["])
/** Keywords a command follows. */
const LEADING = new Set(["then", "do", "else", "elif", "!", "time"])
const REDIRECTS = ["<<<", "&>>", "<&", "<>", ">>", ">&", ">|", "&>", "<", ">"]
const OPERATORS = ["&&", "||", "|&", "|", "&"]
const CHAINS = new Set(["&&", "||"])
const HEREDOC = "<<"
const HERE_STRING = "<<<"
const STRIP_TABS = "-"
const DOUBLE = '"'
const SINGLE = "'"
const ANSI = "$'"
const ESCAPE = "\\"
const BACKTICK = "`"
const SUBSTITUTION = "$("
const ARITHMETIC = "$(("
const ARITHMETIC_COMMAND = "(("
const EXPANSION = "${"
const EXPANSION_END = "}"
const SUBSHELL = "("
const SUBSHELL_END = ")"
const CASE_END = "esac"
const TEST_END = "]]"
const COMMENT = "#"
const NESTING = [ARITHMETIC, SUBSTITUTION, EXPANSION]

interface Span {
  start: number
  end: number
}

interface Operator extends Span {
  text: string
}

interface Command extends Span {
  words: Span[]
}

interface Statement extends Span {
  commands: Command[]
  /** What joins each command to the next: `&&`, `||`, `|` or `|&`. */
  operators: Operator[]
  /** The `;` or `&` that ends it, when one does. */
  separator: Operator | null
}

interface Pipeline {
  commands: Command[]
  pipes: Operator[]
  /** The `&&` or `||` after it. */
  chain: Operator | null
}

interface Edit extends Span {
  text: string
}

/** `source` laid out for reading, or null when it reads well already, is longer than this lays
 * out, or is not whole shell this follows, such as a draft that stops inside a quote. */
export function formatShell(source: string): string | null {
  if (width(source) > MAX_SOURCE) return null
  const scanner = new Scanner(source)
  if (!scanner.scan()) return null
  const edits = layout(source, scanner.statements, scanner.frozen)
  return edits.length === 0 ? null : apply(source, edits)
}

/** Reads the statements of a shell source at its top level, outside everything that nests. */
class Scanner {
  at = 0
  /** What the scanner is inside: quotes, substitutions, or the word that closes a compound command. */
  readonly stack: string[] = []
  commandStart = true
  wordStart: number | null = null
  words: Span[] = []
  commands: Command[] = []
  operators: Operator[] = []
  readonly statements: Statement[] = []
  /** Where each line that opens a heredoc starts. */
  readonly frozen = new Set<number>()
  pending: Heredoc[] = []

  readonly text: string

  constructor(text: string) {
    this.text = text
  }

  scan(): boolean {
    while (this.at < this.text.length) if (!this.step()) return false
    if (this.stack.length > 0 || this.pending.length > 0) return false
    this.endWord()
    if (this.words.length > 0) return this.finish(null)
    return this.commands.length === 0
  }

  private step(): boolean {
    const top = this.stack.at(-1)
    if (top === DOUBLE) return this.quoted()
    if (top === EXPANSION) return this.expansion()
    return this.command(top)
  }

  private quoted(): boolean {
    const char = this.text[this.at]
    if (char === DOUBLE) {
      this.stack.pop()
      this.at++
    } else if (char === ESCAPE) {
      this.at += 2
    } else if (!this.nest()) {
      this.at++
    }
    return true
  }

  private expansion(): boolean {
    const char = this.text[this.at]
    if (char === EXPANSION_END) {
      this.stack.pop()
      this.at++
    } else if (char === ESCAPE) {
      this.at += 2
    } else if (char === DOUBLE) {
      this.stack.push(DOUBLE)
      this.at++
    } else if (char === SINGLE && !this.stack.includes(DOUBLE)) {
      return this.single()
    } else if (!this.nest()) {
      this.at++
    }
    return true
  }

  private command(top: string | undefined): boolean {
    const { text, at } = this
    const char = text[at]!
    const outer = top === undefined
    if (char === "\n") return this.newline(outer)
    if (char === " " || char === "\t") {
      if (outer) this.endWord()
      this.at++
      return true
    }
    if (char === COMMENT && (at === 0 || WORD_STARTS.includes(text[at - 1]!))) {
      const end = text.indexOf("\n", at)
      this.at = end === -1 ? text.length : end
      return true
    }
    if (char === ESCAPE) {
      if (at + 1 >= text.length) return false
      this.plain(2)
      return true
    }
    if (char === SINGLE || text.startsWith(ANSI, at)) {
      this.touch()
      this.commandStart = false
      return this.single()
    }
    if (char === DOUBLE) {
      this.touch()
      this.stack.push(DOUBLE)
      this.at++
      this.commandStart = false
      return true
    }
    if (this.nest()) return true
    if (char === SUBSHELL) return this.open(top)
    if (char === SUBSHELL_END) return this.close(top)
    if (char === ";") return this.semicolon(top)
    if (char === "<" || char === ">" || text.startsWith("&>", at)) return this.redirect(top)
    const operator = OPERATORS.find((candidate) => text.startsWith(candidate, at))
    if (operator === undefined) return this.word(top)
    if (outer) return CHAINS.has(operator) || operator.startsWith("|") ? this.join(operator) : this.separate(operator)
    this.at += operator.length
    this.commandStart = true
    return true
  }

  /** Opens or closes what nests inside a word: substitutions, expansions and backticks. */
  private nest(): boolean {
    const { text, at } = this
    if (text[at] === BACKTICK) {
      const closing = this.stack.at(-1) === BACKTICK
      this.touch()
      if (closing) this.stack.pop()
      else this.stack.push(BACKTICK)
      this.at++
      this.commandStart = !closing
      return true
    }
    const opener = NESTING.find((candidate) => text.startsWith(candidate, at))
    if (opener === undefined) return false
    this.touch()
    this.stack.push(opener)
    this.at += opener.length
    this.commandStart = opener === SUBSTITUTION
    return true
  }

  /** Skips a single-quoted or ANSI-C string, false when it never closes. */
  private single(): boolean {
    const { text } = this
    const ansi = text.startsWith(ANSI, this.at)
    for (let index = this.at + (ansi ? ANSI.length : SINGLE.length); index < text.length; index++) {
      if (ansi && text[index] === ESCAPE) index++
      else if (text[index] === SINGLE) {
        this.at = index + 1
        return true
      }
    }
    return false
  }

  private open(top: string | undefined): boolean {
    if (top === CASE_END) {
      this.at++
      return true
    }
    this.touch()
    if (this.commandStart && this.text[this.at + 1] === SUBSHELL) {
      this.stack.push(ARITHMETIC_COMMAND)
      this.at += ARITHMETIC_COMMAND.length
      this.commandStart = false
      return true
    }
    this.stack.push(SUBSHELL)
    this.at++
    this.commandStart = true
    return true
  }

  private close(top: string | undefined): boolean {
    if (top === CASE_END || top === SUBSHELL || top === SUBSTITUTION) {
      if (top !== CASE_END) this.stack.pop()
      this.at++
      this.commandStart = top !== SUBSTITUTION
      return true
    }
    if ((top === ARITHMETIC || top === ARITHMETIC_COMMAND) && this.text[this.at + 1] === SUBSHELL_END) {
      this.stack.pop()
      this.at += 2
      this.commandStart = false
      return true
    }
    return false
  }

  private semicolon(top: string | undefined): boolean {
    const { text, at } = this
    if (text.startsWith(";;", at)) {
      if (top !== CASE_END) return false
      this.at += text.startsWith(";;&", at) ? 3 : 2
    } else if (top === undefined) {
      return this.separate(";")
    } else {
      this.at += top === CASE_END && text[at + 1] === "&" ? 2 : 1
    }
    this.commandStart = true
    return true
  }

  private redirect(top: string | undefined): boolean {
    const { text, at } = this
    this.touch()
    this.commandStart = false
    const arithmetic = top === ARITHMETIC || top === ARITHMETIC_COMMAND
    if (!text.startsWith(HEREDOC, at) || text.startsWith(HERE_STRING, at) || arithmetic) {
      this.at += REDIRECTS.find((candidate) => text.startsWith(candidate, at))!.length
      return true
    }
    this.at += HEREDOC.length
    const stripTabs = text.startsWith(STRIP_TABS, this.at)
    if (stripTabs) this.at += STRIP_TABS.length
    const lineEnd = text.indexOf("\n", this.at)
    const delimiter = delimiterOf(text.slice(this.at, lineEnd === -1 ? text.length : lineEnd))
    if (delimiter === "") return false
    this.pending.push({ delimiter, stripTabs, language: null })
    this.frozen.add(lineStart(text, at))
    return true
  }

  private word(top: string | undefined): boolean {
    const word = this.bareWord()
    if (word !== "" && word === top && (this.commandStart || word === TEST_END)) {
      this.stack.pop()
      this.at += word.length
      this.commandStart = false
      return true
    }
    if (this.commandStart && CLOSERS.has(word)) return false
    const closer = this.commandStart ? OPENERS.get(word) : undefined
    if (closer !== undefined) {
      this.touch()
      this.stack.push(closer)
      this.at += word.length
      this.commandStart = !NAMING.has(word)
      return true
    }
    if (this.commandStart && LEADING.has(word)) {
      this.touch()
      this.at += word.length
      return true
    }
    this.plain(1)
    return true
  }

  /** The word of plain characters at the scanner, or "" when it runs on into a quote or an expansion. */
  private bareWord(): string {
    const { text, at } = this
    let end = at
    while (end < text.length && !PLAIN_ENDS.includes(text[end]!)) end++
    return end === text.length || WORD_ENDS.includes(text[end]!) ? text.slice(at, end) : ""
  }

  private plain(length: number) {
    this.touch()
    this.at += length
    this.commandStart = false
  }

  private newline(outer: boolean): boolean {
    if (outer) {
      this.endWord()
      if (this.words.length > 0 && !this.finish(null)) return false
    }
    this.at++
    this.commandStart = true
    return this.bodies()
  }

  /** Skips the bodies of the heredocs the line just ended opened, false when one never closes. */
  private bodies(): boolean {
    const { text } = this
    for (const heredoc of this.pending) {
      for (;;) {
        if (this.at >= text.length) return false
        const end = text.indexOf("\n", this.at)
        const line = text.slice(this.at, end === -1 ? text.length : end)
        this.at = end === -1 ? text.length : end + 1
        if (closes(heredoc, line)) break
      }
    }
    this.pending = []
    return true
  }

  private touch() {
    if (this.stack.length === 0 && this.wordStart === null) this.wordStart = this.at
  }

  private endWord() {
    if (this.wordStart === null) return
    this.words.push({ start: this.wordStart, end: this.at })
    this.wordStart = null
  }

  private endCommand(): boolean {
    this.endWord()
    const { words } = this
    if (words.length === 0) return false
    this.commands.push({ start: words[0]!.start, end: words.at(-1)!.end, words })
    this.words = []
    return true
  }

  private join(text: string): boolean {
    if (!this.endCommand()) return false
    this.operators.push({ text, start: this.at, end: this.at + text.length })
    this.at += text.length
    this.commandStart = true
    return true
  }

  private separate(text: string): boolean {
    const separator = { text, start: this.at, end: this.at + text.length }
    if (!this.finish(separator)) return false
    this.at = separator.end
    this.commandStart = true
    return true
  }

  private finish(separator: Operator | null): boolean {
    if (!this.endCommand()) return false
    const { commands, operators } = this
    this.statements.push({ start: commands[0]!.start, end: commands.at(-1)!.end, commands, operators, separator })
    this.commands = []
    this.operators = []
    return true
  }
}

/** The edits that give each statement a line of its own and break the long ones. */
function layout(text: string, statements: Statement[], frozen: Set<number>): Edit[] {
  const edits: Edit[] = []
  let indent = ""
  statements.forEach((statement, index) => {
    const previous = statements[index - 1]
    const separator = previous?.separator
    const joined = separator != null && !text.slice(separator.end, statement.start).includes("\n") && !frozen.has(lineStart(text, separator.start))
    if (joined) edits.push({ start: previous!.end, end: statement.start, text: `${separator.text === "&" ? " &" : ""}\n${indent}` })
    else indent = indentOf(text, statement.start)
    const single = !text.slice(statement.start, statement.end).includes("\n") && !frozen.has(lineStart(text, statement.start))
    if (single) edits.push(...arrange(text, statement, indent))
  })
  return edits
}

/** The edits that break a statement standing on a line of its own after `indent`. */
function arrange(text: string, statement: Statement, indent: string): Edit[] {
  const edits: Edit[] = []
  const pipelines = pipelinesOf(statement)
  const flat = width(indent) + width(text.slice(statement.start, statement.end))
  const chained = pipelines.length > 1 && (pipelines.length >= MIN_CHAIN || flat > MAX_WIDTH)
  pipelines.forEach((pipeline, index) => {
    const pipelineIndent = chained && index > 0 ? indent + INDENT : indent
    const chain = chained && pipeline.chain !== null ? ` ${pipeline.chain.text}` : ""
    const first = pipeline.commands[0]!
    const last = pipeline.commands.at(-1)!
    const lineWidth = chained ? width(pipelineIndent) + width(text.slice(first.start, last.end)) + width(chain) : flat
    if (chain !== "") edits.push({ start: last.end, end: pipelines[index + 1]!.commands[0]!.start, text: `${chain}\n${indent}${INDENT}` })
    const piped = pipeline.commands.length > 1 && lineWidth > MAX_WIDTH
    pipeline.commands.forEach((command, position) => {
      const commandIndent = piped && position > 0 ? pipelineIndent + INDENT : pipelineIndent
      const pipe = pipeline.pipes[position]
      const suffix = pipe === undefined ? chain : ` ${pipe.text}`
      const commandWidth = piped ? width(commandIndent) + width(text.slice(command.start, command.end)) + width(suffix) : lineWidth
      if (piped && pipe !== undefined) edits.push({ start: command.end, end: pipeline.commands[position + 1]!.start, text: `${suffix}\n${pipelineIndent}${INDENT}` })
      if (commandWidth > MAX_WIDTH) edits.push(...unassigned(text, command, commandIndent))
    })
  })
  return edits
}

function pipelinesOf({ commands, operators }: Statement): Pipeline[] {
  const pipelines: Pipeline[] = [{ commands: [commands[0]!], pipes: [], chain: null }]
  operators.forEach((operator, index) => {
    const current = pipelines.at(-1)!
    const next = commands[index + 1]!
    if (CHAINS.has(operator.text)) {
      current.chain = operator
      pipelines.push({ commands: [next], pipes: [], chain: null })
    } else {
      current.pipes.push(operator)
      current.commands.push(next)
    }
  })
  return pipelines
}

/** The edits that put each variable a command sets on a line of its own, when a command name follows them. */
function unassigned(text: string, { words }: Command, indent: string): Edit[] {
  let count = 0
  while (count < words.length && ASSIGNMENT.test(text.slice(words[count]!.start, words[count]!.end))) count++
  if (count === words.length) return []
  return words.slice(0, count).map((word, index) => ({ start: word.end, end: words[index + 1]!.start, text: `${CONTINUATION}\n${indent}` }))
}

function apply(text: string, edits: Edit[]): string {
  let formatted = ""
  let from = 0
  for (const edit of edits.sort((a, b) => a.start - b.start)) {
    formatted += text.slice(from, edit.start) + edit.text
    from = edit.end
  }
  return formatted + text.slice(from)
}

function lineStart(text: string, at: number): number {
  return at === 0 ? 0 : text.lastIndexOf("\n", at - 1) + 1
}

function indentOf(text: string, at: number): string {
  const start = lineStart(text, at)
  let end = start
  while (text[end] === " " || text[end] === "\t") end++
  return text.slice(start, end)
}

/** How many columns `text` takes, a code point to a column. */
function width(text: string): number {
  let count = 0
  for (const _ of text) count++
  return count
}
