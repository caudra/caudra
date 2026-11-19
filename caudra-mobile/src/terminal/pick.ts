import { nodeOf, type NodeId } from "@/lib/node"
import type { NodeInstance } from "@/nodes/api"
import { withinRoot } from "@/nodes/routing"
import type { Project } from "@/projects/api"
import type { TerminalInfo } from "@/terminal/api"

/** Known checkouts and shared roots, limited to directories a linked terminal can reach. */
export function shellDirectories(projects: Project[] | null, instances?: NodeInstance[]): string[] {
  const roots = instances?.flatMap(({ policy }) => !policy.paused && policy.services.includes("terminal") ? policy.roots : [])
  const paths = (projects ?? []).flatMap(project => [project.root, ...(project.worktrees ?? []).map(tree => tree.root)])
  return [...new Set([...paths.filter(path => !roots || roots.some(root => withinRoot(path, root))), ...(roots ?? [])])]
}

function sameTerminal(left: TerminalInfo, right: TerminalInfo): boolean {
  return left.id === right.id && nodeOf(left) === nodeOf(right)
}

/** A login shell `node` still runs in `cwd`, which the chat's Terminal action shows again instead of starting another. */
export function runningShell(terminals: readonly TerminalInfo[], node: NodeId, cwd: string): TerminalInfo | null {
  return terminals.findLast((terminal) => nodeOf(terminal) === node && terminal.cwd === cwd && terminal.command === null && !terminal.exited) ?? null
}

/** The shell in `cwd` that `after` lists and `before` did not: the one a request just started. */
export function startedShell(before: readonly TerminalInfo[], after: readonly TerminalInfo[], node: NodeId, cwd: string): TerminalInfo | null {
  return runningShell(after.filter((terminal) => !before.some((known) => sameTerminal(known, terminal))), node, cwd)
}
