import { useMemo, type ReactNode } from "react"

import { CodeBlock } from "@/chat/code-block"
import { FileLink, LineLink } from "@/chat/file-link"
import { Entries, type BodyProps, type OutputOf } from "@/chat/tools/bodies/kit"
import { Badge } from "@/components/ui/badge"

/** The inline flag a Rust pattern turns case off with, which JavaScript takes as a flag instead. */
const IGNORE_CASE = "(?i)"
/** Past this many characters a line shows unmarked. */
export const MAX_MARKED_LINE = 2_000
/** Marks drawn in one line at most. */
export const MAX_MARKS_PER_LINE = 50
/** Matching lines a body marks at most, the first ones in order. */
export const MAX_MARKED_LINES = 500
/** What lets a pattern repeat or refer back, the only ways its matching outgrows the pattern times the line. */
const REPETITION = new Set(["*", "+", "?", "{"])
const BACKREFERENCE = /[1-9k]/

type Line = OutputOf<"GrepResult">["entries"][number]["groups"][number]["lines"][number]

function plural(count: number, one: string, many: string): string {
  return `${count.toLocaleString()} ${count === 1 ? one : many}`
}

/** Whether `source` has no quantifier and no backreference, which keeps a
 * backtracking match within its length times the line's. Read
 * conservatively: a quantifier character inside a class counts too. */
function boundedPattern(source: string): boolean {
  for (let at = 0; at < source.length; at++) {
    if (source[at] === "\\") {
      at++
      if (BACKREFERENCE.test(source[at] ?? "")) return false
    } else if (REPETITION.has(source[at])) return false
  }
  return true
}

/** The pattern a search ran, as a JavaScript expression that finds the same
 * text, where it can and where matching it here is sure to stay quick. */
function matcherOf(input: unknown): RegExp | null {
  const pattern = typeof input === "object" && input !== null && "pattern" in input && typeof input.pattern === "string" ? input.pattern : ""
  const ignoreCase = pattern.startsWith(IGNORE_CASE)
  const source = ignoreCase ? pattern.slice(IGNORE_CASE.length) : pattern
  if (source === "" || !boundedPattern(source)) return null
  try {
    return new RegExp(source, ignoreCase ? "gi" : "g")
  } catch {
    return null
  }
}

/** `text` with the first marks of what `matcher` finds in it, unless the line is too long to read. */
function marked(text: string, matcher: RegExp): ReactNode {
  if (text.length > MAX_MARKED_LINE) return text
  const parts: ReactNode[] = []
  let at = 0
  for (const match of text.matchAll(matcher)) {
    if (match[0] === "") continue
    parts.push(text.slice(at, match.index), <mark key={match.index}>{match[0]}</mark>)
    at = match.index + match[0].length
    if (parts.length / 2 >= MAX_MARKS_PER_LINE) break
  }
  return at === 0 ? text : [...parts, text.slice(at)]
}

/** The matching lines a body marks: the first few, so a huge result costs no more than a page of them. */
function markedLines(value: OutputOf<"GrepResult">): Set<Line> {
  const lines = new Set<Line>()
  for (const entry of value.entries)
    for (const group of entry.groups)
      for (const line of group.lines) {
        if (lines.size === MAX_MARKED_LINES) return lines
        if (line.is_match) lines.add(line)
      }
  return lines
}

/** The lines a search found, under links to their files and lines, what the pattern matched marked. */
export function GrepBody({ value, input }: BodyProps<OutputOf<"GrepResult">>) {
  const matcher = useMemo(() => matcherOf(input), [input])
  const marks = useMemo(() => (matcher === null ? new Set<Line>() : markedLines(value)), [matcher, value])
  const matches = value.entries.reduce((sum, entry) => sum + entry.groups.reduce((lines, group) => lines + group.lines.filter((line) => line.is_match).length, 0), 0)
  return (
    <>
      <p className="text-muted-foreground" data-testid="search-counts">
        {plural(matches, "match", "matches")} in {plural(value.entries.length, "file", "files")}
        {value.capped && ` · capped after ${plural(value.capped.files_scanned, "file", "files")} searched`}
      </p>
      <Entries entries={value.entries}>
        {(entry) => (
          <section key={entry.path} className="overflow-hidden rounded border p-2">
            <FileLink path={entry.path} />
            <Entries entries={entry.groups}>
              {(group, index) => (
                <div key={index} className="my-1 border-t pt-1">
                  <Entries entries={group.lines}>
                    {(line, index) => (
                      <div key={index} className="flex gap-3 font-mono leading-5" data-hit={line.is_match}>
                        <LineLink path={entry.path} line={line.line_nr} />
                        <span className="min-w-0 whitespace-pre-wrap break-words">{matcher !== null && marks.has(line) ? marked(line.text, matcher) : line.text}</span>
                      </div>
                    )}
                  </Entries>
                </div>
              )}
            </Entries>
          </section>
        )}
      </Entries>
    </>
  )
}

export function GraphBody({ value }: BodyProps<OutputOf<"SourceCodeGraph">>) {
  return (
    <>
      <h4>{value.headline}</h4>
      <Entries entries={value.rows}>
        {(row, index) => (
          <div key={index} className="rounded border p-2">
            <FileLink path={row.path} line={row.line_start}>
              {row.name}
            </FileLink>{" "}
            <Badge variant="secondary">{row.kind}</Badge>
            <p className="text-muted-foreground">
              {row.path}:{row.line_start}–{row.line_end}
              {row.inbound !== undefined && ` · ${plural(row.inbound, "caller", "callers")}`}
              {row.outbound !== undefined && ` · ${plural(row.outbound, "call", "calls")}`}
              {row.test_scope && " · test"}
            </p>
          </div>
        )}
      </Entries>
      {value.source && <CodeBlock text={value.source.lines.join("\n")} startLine={value.source.line_start} language={value.source.path.split(".").at(-1)} />}
      <p>{value.footer}</p>
    </>
  )
}
