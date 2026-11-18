import type { ToolCallState } from "@/chat/types"
import { isAbsolute } from "@/lib/paths"

const SEPARATOR = "/"
const ANY_SEPARATOR = /[\\/]/
const WINDOWS_ROOT = /^[A-Za-z]:\\/
const CURRENT = "."
const PARENT = ".."
/** The kinds of call whose path argument names one file. */
const FILE_KINDS: ReadonlySet<ToolCallState["kind"]> = new Set(["read", "edit"])
const PATH_ARGUMENTS = ["filePath", "file_path", "path"] as const

/** The file a read or edit call names in its arguments. */
export function callFile({ kind, rawInput }: Pick<ToolCallState, "kind" | "rawInput">): string | null {
  if (!FILE_KINDS.has(kind) || typeof rawInput !== "object" || rawInput === null) return null
  const input = rawInput as Record<string, unknown>
  const named = PATH_ARGUMENTS.map((key) => input[key]).find((value) => typeof value === "string" && value !== "")
  return typeof named === "string" ? named : null
}

/** `segments` with `.` and `..` resolved, or null when `..` climbs above the first. */
function resolved(segments: readonly string[]): string[] | null {
  const kept: string[] = []
  for (const segment of segments) {
    if (segment === "" || segment === CURRENT) continue
    if (segment !== PARENT) kept.push(segment)
    else if (kept.pop() === undefined) return null
  }
  return kept
}

/**
 * Where `path` is inside the worktree at `root`, as the workbench API names files: relative, with
 * forward slashes. A relative `path` is read from `cwd`, the session's directory. Null for a path
 * outside the worktree. A Windows root matches paths with either slash, ignoring case.
 */
export function worktreeFile(path: string, cwd: string | null, root: string): string | null {
  const absolute = isAbsolute(path) ? path : `${cwd ?? root}${SEPARATOR}${path}`
  const file = resolved(absolute.split(ANY_SEPARATOR))
  const base = resolved(root.split(ANY_SEPARATOR))
  if (file === null || base === null || file.length <= base.length) return null
  const fold = WINDOWS_ROOT.test(root) ? (segment: string) => segment.toLowerCase() : (segment: string) => segment
  if (base.some((segment, index) => fold(file[index]!) !== fold(segment))) return null
  return file.slice(base.length).join(SEPARATOR)
}
