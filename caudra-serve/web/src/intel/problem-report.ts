import { groupByPath, type Problem } from "./problems"

const MAX_PROBLEMS = 500
const MAX_EXCERPT_CHARS = 160
const EXCERPT_LEAD_CHARS = 60
const ELLIPSIS = "…"
const MIN_FENCE = 3
const LONGEST_BACKTICKS = /`+/g

/** What is known about one file beyond its problems. */
/** `unsaved` when the problems come from an editor whose contents differ from the file on disk. */
export type FileFacts = { lines?: readonly string[]; unsaved?: boolean; truncated?: boolean }
export type ProblemReport = {
  problems: readonly Problem[]
  files: Readonly<Record<string, FileFacts>>
  root?: string
  branch?: string | null
  /** The problems before filters, when the report shows a filtered list. */
  total?: number
  /** Whether every file of the worktree has been checked. */
  complete: boolean
}

const counted = (count: number, one: string) => `${count} ${one}${count === 1 ? "" : "s"}`
export const problemLocation = ({ path, diagnostic: { range: { start } } }: Problem) => `${path}:${start.line + 1}:${start.character + 1}`
const kind = ({ source, code }: Problem["diagnostic"]) => source && code && source !== code ? `${source}/${code}` : source || code

/** One problem as a compiler would print it, `path:line:column: severity (kind): message`. */
export function problemLine(problem: Problem): string {
  const { diagnostic } = problem
  const exactness = diagnostic.exactness === "exact" ? "" : `, ${diagnostic.exactness}`
  return `${problemLocation(problem)}: ${diagnostic.severity} (${kind(diagnostic)}${exactness}): ${diagnostic.message}`
}

/** The problem's source line with a caret run under its range, clipped around the range when long. */
function excerpt({ diagnostic: { range: { start, end } } }: Problem, lines: readonly string[] | undefined, extension: string): string[] {
  const line = lines?.[start.line]
  if (line === undefined) return []
  const from = line.length > MAX_EXCERPT_CHARS ? Math.max(0, start.character - EXCERPT_LEAD_CHARS) : 0
  const to = Math.min(line.length, from + MAX_EXCERPT_CHARS)
  const head = from > 0 ? ELLIPSIS : ""
  const shown = `${head}${line.slice(from, to)}${to < line.length ? ELLIPSIS : ""}`
  const column = Math.min(Math.max(start.character, from), to)
  const stop = end.line === start.line ? Math.min(end.character, to) : to
  const indent = line.slice(from, column).replace(/[^\t]/g, " ")
  const caret = `${" ".repeat(head.length)}${indent}${"^".repeat(Math.max(1, stop - column))}`
  const number = String(start.line + 1)
  const fence = "`".repeat(Math.max(MIN_FENCE, ...[...shown.matchAll(LONGEST_BACKTICKS)].map(run => run[0].length + 1)))
  return [`  ${fence}${extension}`, `  ${number} | ${shown}`.trimEnd(), `  ${" ".repeat(number.length)} | ${caret}`, `  ${fence}`]
}

function extensionOf(path: string): string {
  const name = path.slice(path.lastIndexOf("/") + 1)
  const dot = name.lastIndexOf(".")
  return dot > 0 ? name.slice(dot + 1) : ""
}

function fileNote(facts: FileFacts | undefined): string {
  const scope = facts?.unsaved ? "Checked from unsaved editor contents, so the file on disk may differ." : "Checked from the file on disk."
  return facts?.truncated ? `${scope} The checker stopped early, so the file has more problems than these.` : scope
}

/**
 * Problems as Markdown for pasting into an agent chat: a header saying what checked them and how far to
 * trust it, then each file's problems as `path:line:column` lines with the source line and a caret.
 */
export function formatProblems(report: ProblemReport): string {
  const kept = report.problems.slice(0, MAX_PROBLEMS)
  const groups = groupByPath(kept)
  const where = report.root ? ` in \`${report.root}\`${report.branch ? ` (branch \`${report.branch}\`)` : ""}` : ""
  const shown = report.total !== undefined && report.total > report.problems.length ? `${report.problems.length} of ${report.total} problems (filtered)` : counted(report.problems.length, "problem")
  const out = [
    `## Syntax problems${where}`,
    "",
    `${shown} in ${counted(groups.length, "file")}. Found by Caudra code intel, which parses each file with tree-sitter and does no type checking or linting. A parser can reject valid code it does not support. Paths are relative to the worktree root. Lines and columns start at 1.`,
  ]
  if (!report.complete) out.push("", "The worktree is not fully indexed yet, so other files may have problems too.")
  if (report.problems.length > kept.length) out.push("", `Only the first ${kept.length} problems are listed.`)
  for (const { path, items } of groups) {
    const facts = Object.hasOwn(report.files, path) ? report.files[path] : undefined
    out.push("", `### \`${path}\``, "", fileNote(facts), "")
    for (const problem of items) out.push(`- ${problemLine(problem)}`, ...excerpt(problem, facts?.lines, extensionOf(path)))
  }
  return `${out.join("\n")}\n`
}
