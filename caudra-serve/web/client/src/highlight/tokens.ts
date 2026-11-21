import type { PartialParse, Tree } from "@lezer/common"
import { highlightTree, tagHighlighter, tags } from "@lezer/highlight"

import { DIFF, loadedParser, SHELL } from "@/highlight/languages"
import { heredocLanguages, paintShell } from "@/highlight/shell"
import { declarationTag, parameterTag, type Palette } from "@/highlight/syntax"

export type SyntaxClass = keyof Palette

/** The classes a run's third number indexes. */
export const SYNTAX_CLASSES: readonly SyntaxClass[] = ["comment", "keyword", "constant", "entity", "string", "regexp", "variable", "green", "red"]
/** Past this many characters a line stays plain. */
export const MAX_HIGHLIGHTED_LINE = 1_000
/** A class that keeps a tag the colour of its text, where its parent tag has one. */
const PLAIN = "plain"
/** How many blocks stay tokenized, and how many part-parsed, so a row scrolled back into view
 * does not parse again. */
const CACHED_BLOCKS = 16
/** How many characters one call colours, between checks of the time left. */
const COLOUR_CHUNK = 4_096
const RUN = 3
const NO_RUNS: readonly number[] = []

/** The diff viewer's colours (`diff/highlight.ts`) as classes. */
const highlighter = tagHighlighter([
  { tag: tags.comment, class: "comment" },
  { tag: [tags.keyword, tags.operator, tags.function(tags.punctuation), tags.special(tags.variableName)], class: "keyword" },
  { tag: tags.derefOperator, class: PLAIN },
  {
    tag: [tags.self, tags.null, tags.atom, tags.bool, tags.number, tags.constant(tags.variableName), tags.standard(tags.variableName), declarationTag, tags.heading, tags.monospace],
    class: "constant",
  },
  {
    tag: [tags.function(tags.variableName), tags.function(tags.propertyName), tags.macroName, tags.className, tags.typeName, tags.namespace, tags.labelName, tags.attributeName],
    class: "entity",
  },
  { tag: [tags.tagName, tags.escape, tags.quote, tags.inserted], class: "green" },
  { tag: [tags.string, tags.attributeValue, tags.url, tags.link], class: "string" },
  { tag: tags.regexp, class: "regexp" },
  { tag: [parameterTag, tags.changed], class: "variable" },
  { tag: [tags.deleted, tags.invalid], class: "red" },
])
const CLASS_INDEX = new Map(SYNTAX_CLASSES.map((name, index) => [name as string, index]))
/** Diff lines by their first character. */
const DIFF_CLASSES = new Map([["+", SYNTAX_CLASSES.indexOf("green")], ["-", SYNTAX_CLASSES.indexOf("red")], ["@", SYNTAX_CLASSES.indexOf("entity")]])

/** A code block's colours, expanded a line at a time. */
export class Highlighted {
  private readonly text: string
  private readonly starts: number[]
  /** Start, end and class of every coloured span of the whole block, in order. */
  private readonly spans: number[]

  constructor(text: string, starts: number[], spans: number[]) {
    this.text = text
    this.starts = starts
    this.spans = spans
  }

  get lineCount(): number {
    return this.starts.length
  }

  /** Line `index`'s coloured runs, three numbers each: start and end within the line, and an
   * index into `SYNTAX_CLASSES`. None for a line longer than `MAX_HIGHLIGHTED_LINE`. */
  runs(index: number): readonly number[] {
    const from = this.starts[index]
    const to = this.lineEnd(index)
    if (to - from > MAX_HIGHLIGHTED_LINE) return NO_RUNS
    const spans = this.spans
    let low = 0
    let high = spans.length / RUN
    while (low < high) {
      const middle = (low + high) >>> 1
      if (spans[middle * RUN + 1] <= from) low = middle + 1
      else high = middle
    }
    const runs: number[] = []
    for (let at = low * RUN; at < spans.length && spans[at] < to; at += RUN) {
      runs.push(Math.max(spans[at], from) - from, Math.min(spans[at + 1], to) - from, spans[at + 2])
    }
    return runs
  }

  /** Lines `from` to `to` (exclusive) cut where their colour changes: each piece with its class, or
   * null where it stays plain. Plain text runs on across line breaks as one piece. */
  pieces(from = 0, to = this.lineCount): [string, SyntaxClass | null][] {
    const pieces: [string, SyntaxClass | null][] = []
    let plain = ""
    for (let line = from; line < to; line++) {
      const start = this.starts[line]
      const runs = this.runs(line)
      let at = 0
      for (let run = 0; run < runs.length; run += RUN) {
        plain += this.text.slice(start + at, start + runs[run])
        if (plain) pieces.push([plain, null])
        plain = ""
        pieces.push([this.text.slice(start + runs[run], start + runs[run + 1]), SYNTAX_CLASSES[runs[run + 2]]])
        at = runs[run + 1]
      }
      plain += this.text.slice(start + at, line + 1 < to ? this.starts[line + 1] : this.lineEnd(line))
    }
    if (plain) pieces.push([plain, null])
    return pieces
  }

  private lineEnd(index: number): number {
    return index + 1 < this.starts.length ? this.starts[index + 1] - 1 : this.text.length
  }
}

function lineStarts(text: string): number[] {
  const starts = [0]
  for (let at = text.indexOf("\n"); at !== -1; at = text.indexOf("\n", at + 1)) starts.push(at + 1)
  return starts
}

/** A block part way through: its parse, then its tree coloured up to `at`. */
interface Pending {
  parse: PartialParse
  tree: Tree | null
  spans: number[]
  at: number
}

function mark(spans: number[], start: number, end: number, index: number) {
  if (end <= start) return
  const last = spans.length - RUN
  if (spans[last + 1] === start && spans[last + 2] === index) spans[last + 1] = end
  else spans.push(start, end, index)
}

/** Colours `tree` from `from` to `to`, its positions moved on by `offset`. */
function colour(tree: Tree, spans: number[], from: number, to: number, offset = 0) {
  highlightTree(tree, highlighter, (start, end, classes) => {
    const index = CLASS_INDEX.get(classes.slice(classes.lastIndexOf(" ") + 1))
    if (index !== undefined) mark(spans, start + offset, end + offset, index)
  }, from, to)
}

/** Works on `pending` until `deadline` (a `Date.now()` time), always a step at least: whether it finished. */
function advance(pending: Pending, length: number, deadline: number): boolean {
  while (!pending.tree) {
    pending.tree = pending.parse.advance()
    if (!pending.tree && Date.now() >= deadline) return false
  }
  while (pending.at < length) {
    const to = Math.min(pending.at + COLOUR_CHUNK, length)
    colour(pending.tree, pending.spans, pending.at, to)
    pending.at = to
    if (pending.at < length && Date.now() >= deadline) return false
  }
  return true
}

function diffSpans(text: string, starts: number[]): number[] {
  const spans: number[] = []
  starts.forEach((start, line) => {
    const index = DIFF_CLASSES.get(text[start])
    const end = line + 1 < starts.length ? starts[line + 1] - 1 : text.length
    if (index !== undefined && end > start) spans.push(start, end, index)
  })
  return spans
}

function shellSpans(text: string): number[] {
  const spans: number[] = []
  paintShell(text, 0, text.length, {
    paint: (start, end, syntax) => mark(spans, start, end, CLASS_INDEX.get(syntax)!),
    embed: (start, end, language) => {
      const parser = loadedParser(language)
      if (parser) colour(parser.parse(text.slice(start, end)), spans, 0, end - start, start)
      return parser !== undefined
    },
  })
  return spans
}

/** The languages whose parsers `text` in `name` needs loaded (`loadParser`) before it is coloured:
 * for shell, those of its heredoc bodies. */
export function parsersFor(text: string, name: string): string[] {
  return name === SHELL ? heredocLanguages(text) : [name]
}

const finished = new Map<string, Highlighted>()
const pending = new Map<string, Pending>()

function remember<T>(blocks: Map<string, T>, key: string, value: T) {
  blocks.delete(key)
  blocks.set(key, value)
  if (blocks.size > CACHED_BLOCKS) blocks.delete(blocks.keys().next().value!)
}

/** `text` in the language `name` (from `syntaxName`) coloured, once it is: none while its parser
 * has not loaded (`loadParser`), or while the block needs more than `budget` more milliseconds of
 * work. Work cut short resumes where it stopped on the next call for the same block. */
export function highlightCode(text: string, name: string, budget = Infinity): Highlighted | null {
  const key = `${name}\n${text}`
  const cached = finished.get(key)
  if (cached) {
    remember(finished, key, cached)
    return cached
  }
  let work = pending.get(key)
  if (!work) {
    if (name === DIFF || name === SHELL) {
      if (name === SHELL && !heredocLanguages(text).every(loadedParser)) return null
      const starts = lineStarts(text)
      const highlighted = new Highlighted(text, starts, name === DIFF ? diffSpans(text, starts) : shellSpans(text))
      remember(finished, key, highlighted)
      return highlighted
    }
    const parser = loadedParser(name)
    if (!parser) return null
    work = { parse: parser.startParse(text), tree: null, spans: [], at: 0 }
  }
  remember(pending, key, work)
  if (!advance(work, text.length, Date.now() + budget)) return null
  pending.delete(key)
  const highlighted = new Highlighted(text, lineStarts(text), work.spans)
  remember(finished, key, highlighted)
  return highlighted
}
