import { useEffect, useState } from "react"

import type { ChangeView, EditRequest } from "@/acp/changes"
import { breaksUpTo, COUNTED_LINES, type Counted } from "@/chat/budget"
import { PROBLEM_LABELS } from "@/chat/tools/model"
import type { OutputOf } from "@/chat/tools/output"

/** Past this many characters, an edit shows as text rather than as a diff. */
export const MAX_DIFF_CHARS = 256 * 1024
export const LINE_KINDS: Record<string, Exclude<LineKind, "context">> = { "+": "added", "-": "removed", "@": "hunk" }
const FILE_HEADERS = ["+++", "---"]
const HUNK = "@@"
const CR = "\r"
const SEPARATOR = "/"
const PARENT = ".."
const CURRENT = "."
export const PROPOSED = "Proposed"
export const NOT_APPLIED = PROBLEM_LABELS.notApplied.state
export const NOTHING_WRITTEN = "Nothing was written."
/** Edits whose diffs this page keeps, so a card scrolled back into view does not ask again. */
const KEPT_VIEWS = 64
const views = new Map<string, Promise<ChangeView | null>>()

export type Edit = OutputOf<"Diff"> | OutputOf<"WriteCode"> | OutputOf<"Patch">
export interface FileEdit {
  path: string
  before?: string
  after?: string
  /** A new file's lines as written, read in place of `after` where they are given. */
  lines?: readonly string[]
  patch?: string
  /** Unknown for a diff whose summary is not a patch. */
  additions?: number
  deletions?: number
  truncated?: boolean
}

export type LineKind = "added" | "removed" | "context" | "hunk"
/** One line of a change as a reader sees it: what it does, the line it is in
 * the file where that is known, and its text. A hunk line opens each hunk and
 * names the scope it sits in, where the server knows one. */
export interface DiffLine {
  kind: LineKind
  line: number | null
  text: string
}

/** How many lines a unified patch adds and removes, and nothing for a summary with no hunk to count. */
function counted(patch: string): Pick<FileEdit, "additions" | "deletions"> {
  const lines = patch.split("\n")
  if (!lines.some((line) => line.startsWith(HUNK))) return {}
  let additions = 0
  let deletions = 0
  for (const line of lines) {
    if (FILE_HEADERS.some((header) => line.startsWith(header))) continue
    if (line[0] === "+") additions++
    else if (line[0] === "-") deletions++
  }
  return { additions, deletions }
}

/** The files an edit changed. A diff's summary is its patch, so it is only counted. */
export function filesOf(value: Edit): FileEdit[] {
  if ("lines" in value) return [{ path: value.path, before: "", after: value.lines.join("\n"), additions: value.lines.length, deletions: 0 }]
  return fileEdits(value, Infinity)
}

/** The files an edit changed, read without copying what they hold: a new
 * file's lines as written, and a diff's summary counted only up to
 * `countUpTo` characters, by default where it is small enough to diff. */
export function fileEdits(value: Edit, countUpTo = MAX_DIFF_CHARS): FileEdit[] {
  if ("files" in value) return value.files
  if ("lines" in value) return [{ path: value.path, before: "", lines: value.lines, additions: value.lines.length, deletions: 0 }]
  return [{ path: value.path, before: value.before, after: value.after, ...(value.summary.length > countUpTo ? {} : counted(value.summary)) }]
}

/** How many characters `lines` hold joined by line breaks, counted only
 * until past `cap`: then any count past it. */
export function writtenSize(lines: readonly string[], cap: number): number {
  let size = -1
  for (const line of lines) {
    size += line.length + 1
    if (size > cap) return size
  }
  return Math.max(size, 0)
}

/** Whether two paths name the same file, one relative to the session and one absolute. */
export function sameFile(path: string, named: string): boolean {
  return path === named || path.endsWith(`/${named}`) || named.endsWith(`/${path}`)
}

export interface KeyedFile {
  key: string
  path: string
}

/** `path` made absolute against `cwd` where it is relative and `cwd` is an absolute POSIX path. */
export function resolvedPath(path: string, cwd: string | null): string {
  if (path.startsWith(SEPARATOR) || !cwd?.startsWith(SEPARATOR)) return path
  const parts: string[] = []
  for (const part of `${cwd}${SEPARATOR}${path}`.split(SEPARATOR)) {
    if (part === PARENT) parts.pop()
    else if (part !== "" && part !== CURRENT) parts.push(part)
  }
  return SEPARATOR + parts.join(SEPARATOR)
}

/** The tails of `path` that start after one of its separators. */
function tails(path: string): string[] {
  const found: string[] = []
  for (let at = path.indexOf(SEPARATOR); at !== -1; at = path.indexOf(SEPARATOR, at + 1)) if (at + 1 < path.length) found.push(path.slice(at + 1))
  return found
}

function listUnder<V>(map: Map<string, V[]>, key: string, value: V) {
  const listed = map.get(key)
  if (listed) listed.push(value)
  else map.set(key, [value])
}

/** For each of `paths`, the one file of `free` it surely names by a tail of
 * one path or the other, where no other path or file could be meant. */
function suffixMatches(paths: readonly (string | null)[], free: Iterable<KeyedFile>): (KeyedFile | undefined)[] {
  const byPath = new Map<string, KeyedFile[]>()
  const byTail = new Map<string, KeyedFile[]>()
  for (const file of free) {
    listUnder(byPath, file.path, file)
    for (const tail of tails(file.path)) listUnder(byTail, tail, file)
  }
  const candidates = paths.map((path) => (path === null ? [] : [...new Set([...tails(path).flatMap((tail) => byPath.get(tail) ?? []), ...(byTail.get(path) ?? [])])]))
  const claims = new Map<KeyedFile, number>()
  for (const listed of candidates) for (const file of listed) claims.set(file, (claims.get(file) ?? 0) + 1)
  return candidates.map((listed) => (listed.length === 1 && claims.get(listed[0]!) === 1 ? listed[0] : undefined))
}

/** A key for each file of `paths` that stays with it from `prior`, the files
 * drawn last. A file keeps its key where it is surely the same file: the
 * same path once both are made absolute against `cwd`, or, where `cwd` is
 * not known and `whole` says both lists are complete, the one file a tail of
 * one path or the other names, as a path proposed relative and applied
 * absolute. Any other file gets a key of its own, never one of `prior`'s. */
export function fileKeys(paths: readonly string[], prior: readonly KeyedFile[], cwd: string | null, whole: boolean): KeyedFile[] {
  const free = new Set(prior)
  const byResolved = new Map<string, KeyedFile[]>()
  for (const file of prior) listUnder(byResolved, resolvedPath(file.path, cwd), file)
  const claimed = paths.map((path) => {
    const match = byResolved.get(resolvedPath(path, cwd))?.find((file) => free.has(file))
    if (match) free.delete(match)
    return match
  })
  if (whole && !cwd?.startsWith(SEPARATOR)) {
    const matched = suffixMatches(paths.map((path, index) => (claimed[index] ? null : path)), free)
    matched.forEach((match, index) => match && (claimed[index] = match))
  }
  const used = new Set(prior.map((file) => file.key))
  return paths.map((path, index) => {
    const match = claimed[index]
    if (match) return { key: match.key, path }
    let key = path
    for (let copy = 1; used.has(key); copy++) key = `${path}#${copy}`
    used.add(key)
    return { key, path }
  })
}

/** The line `at` of one side of a view is in its file, where the view holds only excerpts of it. */
export function fileLine(excerpt: ChangeView["excerpt"], side: "old" | "new", at: number): number {
  const run = excerpt?.[side].findLast(([start]) => start <= at)
  return run ? run[1] + at - run[0] : at
}

/** The line of `text` that starts at `start`, without its line break. */
function lineAt(text: string, start: number): { text: string; next: number } {
  const stop = text.indexOf("\n", start)
  const end = stop === -1 ? text.length : stop
  return { text: text.slice(start, end > start && text[end - 1] === CR ? end - 1 : end), next: stop === -1 ? -1 : stop + 1 }
}

/** Line `at`, from 1, of `text`, or nothing past its end. Reads on from the
 * line asked for last, so lines asked for in order cost one pass. */
function lineReader(text: string): (at: number) => string {
  let line = 1
  let start = 0
  return (at) => {
    if (at < line) {
      line = 1
      start = 0
    }
    for (; line < at && start !== -1; line++) start = lineAt(text, start).next
    return start === -1 ? "" : lineAt(text, start).text
  }
}

/** The lines of `text` read one at a time, each as `line` makes it, and how many there are. */
function listed(text: string, line: (text: string, index: number) => DiffLine): Counted<DiffLine> {
  const breaks = breaksUpTo(text, COUNTED_LINES)
  return {
    lines: {
      *[Symbol.iterator]() {
        for (let start = 0, index = 0; start !== -1; index++) {
          const read = lineAt(text, start)
          yield line(read.text, index)
          start = read.next
        }
      },
    },
    total: Math.min(breaks, COUNTED_LINES) + 1,
    uncounted: breaks > COUNTED_LINES,
  }
}

/** Each hunk of a view the server diffed, line by line, numbered as in the
 * file: a removed line by its old number, any other by its new one. Lines
 * are read as they are drawn. */
export function diffLines({ structure, before, after, excerpt }: ChangeView): Counted<DiffLine> {
  const total = structure.hunks.reduce((sum, hunk) => sum + 1 + hunk.rows.reduce((rows, row) => rows + (row[0] === "~" ? 2 : 1), 0), 0)
  return {
    lines: {
      *[Symbol.iterator]() {
        const old = lineReader(before)
        const next = lineReader(after)
        const removed = (at: number): DiffLine => ({ kind: "removed", line: fileLine(excerpt, "old", at), text: old(at) })
        const shown = (kind: "added" | "context", at: number): DiffLine => ({ kind, line: fileLine(excerpt, "new", at), text: next(at) })
        for (const hunk of structure.hunks) {
          yield { kind: "hunk", line: null, text: hunk.scope ?? "" }
          for (const row of hunk.rows) {
            if (row[0] === "=") yield shown("context", row[2])
            else if (row[0] === "~") yield* [removed(row[1]), shown("added", row[2])]
            else yield row[0] === "-" ? removed(row[1]) : shown("added", row[1])
          }
        }
      },
    },
    total,
    uncounted: false,
  }
}

/** A file's text, or its lines as written, line by line as `kind`, numbered
 * from the first: added for a new file. */
export function writtenLines(after: string | readonly string[], kind: LineKind = "added"): Counted<DiffLine> {
  const numbered = (text: string, index: number): DiffLine => ({ kind, line: index + 1, text })
  if (typeof after === "string") return listed(after, numbered)
  return {
    lines: {
      *[Symbol.iterator]() {
        for (const [index, text] of after.entries()) yield numbered(text, index)
      },
    },
    total: after.length,
    uncounted: false,
  }
}

/** A unified patch line by line, each by what its first character says it does. */
export function patchLines(patch: string): Counted<DiffLine> {
  return listed(patch, (text) => ({ kind: LINE_KINDS[text[0]] ?? "context", line: null, text }))
}

/** The view `editDiff` gives of the edit `request` names: undefined while it is asked for, null
 * where it cannot be had. */
export function useEditView(editDiff: ((request: EditRequest) => Promise<ChangeView | null>) | undefined, request: EditRequest | null) {
  const key = request && editDiff ? JSON.stringify(request) : null
  const [view, setView] = useState<{ key: string; view: ChangeView | null }>()
  useEffect(() => {
    if (!key || !editDiff || !request) return
    let current = true
    let asked = views.get(key)
    if (!asked) {
      asked = editDiff(request).catch(() => null)
      void asked.then((view) => view ?? views.delete(key))
      views.set(key, asked)
      for (const old of views.keys()) if (views.size > KEPT_VIEWS) views.delete(old)
    }
    void asked.then((view) => current && setView({ key, view }))
    return () => {
      current = false
    }
  }, [key, editDiff])
  return key === null ? null : view?.key === key ? view.view : undefined
}
