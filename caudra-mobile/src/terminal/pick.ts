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

/** A login shell `node` still runs in `cwd`, which the chat's Terminal action shows again instead of starting another.
 * A shell inside a computer is in the computer's file system, so it never matches. */
export function runningShell(terminals: readonly TerminalInfo[], node: NodeId, cwd: string): TerminalInfo | null {
  return terminals.findLast((terminal) => nodeOf(terminal) === node && terminal.computer === undefined && terminal.cwd === cwd && terminal.command === null && !terminal.exited) ?? null
}
