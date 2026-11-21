import type { ToolOutput } from "@/acp/structured"
import { isAbsolute } from "@/lib/paths"

const SEPARATOR = "/"
const ANY_SEPARATOR = /[\\/]/
const WINDOWS_ROOT = /^[A-Za-z]:\\/
const CURRENT = "."
const PARENT = ".."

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

/** The file an output shows in full, and the line it starts at, where it shows one file: a read, a write, an edit, a patch of one file, or a file's index. */
export function outputFile(output: ToolOutput): { path: string; line?: number } | null {
  if ("ReadCode" in output) return { path: output.ReadCode.path, line: output.ReadCode.start_line }
  if ("WriteCode" in output) return { path: output.WriteCode.path }
  if ("Diff" in output) return { path: output.Diff.path }
  if ("Patch" in output) return output.Patch.files.length === 1 ? { path: output.Patch.files[0]!.path } : null
  if ("Index" in output) return output.Index.kind === "file" ? { path: output.Index.path } : null
  return null
}
