import { useMemo } from "react"

import { activeTab, isWorktreeTab, worktreeKey, worktreeRef, type WorktreeRef } from "@/center/model"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { shared } from "@/lib/share"
import { useKept } from "@/lib/use-kept"
import type { Worktree } from "@/projects/api"
import { usePanel } from "#web/router"
import { isLocalNode, projectsOf, sessionNode, useApp, type AppState } from "@/store"
import type { CaudraWorktree } from "@/store/center"
import { DEVICE_TOKEN } from "@/store/shell"
import { workbenchClient } from "@/workbench/client"
import { boardWorktree, browsable, noWorktreeReason, selectedWorktree } from "@/workbench/model"
import type { CaudraKind } from "@/workbench/schema"

/** The session's directory, else the picked row's while `sessionId` is null,
 * and the projects of its node. */
function placeIn(state: AppState, sessionId: string | null) {
  const node = sessionId ? sessionNode(state, sessionId) : nodeOf(state.group)
  const cwd = sessionId ? state.sessions[sessionId]?.cwd ?? null : state.group?.root ?? null
  return { projects: nodeProjects(state, node), cwd }
}

/** The projects of `node`, else the server's while a node of this machine has not listed its own. */
function nodeProjects(state: AppState, node: NodeId) {
  return projectsOf(state, projectsOf(state, node) === null && isLocalNode(state, node) ? SELF_NODE : node)
}

/** The listed worktree session `sessionId` works in, with none in its place when it works outside them. */
export function sessionWorktree(state: AppState, sessionId: string): Worktree | null {
  const { projects, cwd } = placeIn(state, sessionId)
  return selectedWorktree(projects, sessionId, cwd)
}

/** The listed worktree of `node` that holds `directory` most closely. */
export function worktreeAt(state: AppState, node: NodeId, directory: string): Worktree | null {
  return selectedWorktree(nodeProjects(state, node), null, directory)
}

function worktreeIn(state: AppState, sessionId: string | null): Worktree | null {
  const session = placeIn(state, sessionId)
  const failed = sessionId !== null && state.sessions[sessionId]?.readiness === "failed"
  const placed = failed || (session.cwd !== null && session.projects !== null)
  const found = selectedWorktree(session.projects, sessionId, session.cwd)
  if (found || !placed) return found
  const row = placeIn(state, null)
  return selectedWorktree(row.projects, null, row.cwd)
}

/** The parts of `tree` that place a session in it, without each session's title and time. */
function placing(tree: Worktree) {
  return { ...tree, sessions: tree.sessions.map(({ id, cwd }) => ({ id, cwd })) }
}

/** `previous` while `next` differs from it in no more than its sessions'
 * titles and times, which move on every turn an agent takes there, else
 * `next`. */
export function keptCheckout(previous: Worktree | null | undefined, next: Worktree | null): Worktree | null {
  if (!previous || !next || previous === next) return next
  const before = placing(previous)
  return shared(before, placing(next)) === before ? previous : next
}

/** The open session's worktree. Once the session is placed outside every
 * worktree, the picked row's. The titles and times of its sessions are those
 * listed when it last changed otherwise, so read them from the store. */
export function useWorktree() {
  const { sessionId } = usePanel()
  return useApp(useKept(state => worktreeIn(state, sessionId), keptCheckout))
}

/** The worktree whose board the palette opens, as {@link boardWorktree} picks
 * it from what {@link useWorktree} found. */
export function useBoardWorktree(worktree: Worktree | null) {
  const { sessionId } = usePanel()
  return useApp(useKept(state => boardWorktree(worktree, [placeIn(state, sessionId), placeIn(state, null)]), keptCheckout))
}

export function useNoWorktreeReason() {
  const { sessionId } = usePanel()
  return useApp(state => {
    const { projects, cwd } = placeIn(state, sessionId)
    return noWorktreeReason(projects, sessionId, cwd)
  })
}

export function useWorkbenchClient(id: string, node?: NodeId) {
  const local = useApp(state => node !== undefined && isLocalNode(state, node))
  return useMemo(() => clientOf(id, node, local), [id, node, local])
}

/** The client of worktree `tree` as the store knows its machine now, for a caller outside a render. */
export function workbenchClientIn(state: AppState, tree: Worktree) {
  const node = nodeOf(tree)
  return clientOf(tree.id, node, isLocalNode(state, node))
}

function clientOf(id: string, node: NodeId | undefined, local: boolean) {
  const token = () => localStorage.getItem(DEVICE_TOKEN)
  const hub = local ? workbenchClient(id, { token }) : undefined
  return workbenchClient(id, { node, token, originsFrom: hub?.origins })
}

export function worktreeRefOf(tree: Worktree): WorktreeRef {
  return worktreeRef({ node: nodeOf(tree), worktree: tree.id })
}

export function keyOf(tree: Worktree): string {
  return worktreeKey(worktreeRefOf(tree))
}

function listedWorktree(state: AppState, ref: WorktreeRef): Worktree | null {
  return projectsOf(state, ref.node)?.flatMap(browsable)
    .find(tree => tree.id === ref.worktree) ?? null
}

/** The listed worktree `ref` names, else the folder outside them a terminal
 * opened a file in, else one of Caudra's own directories, or null while its
 * machine has not listed it. */
export function findWorktree(state: AppState, ref: WorktreeRef): Worktree | null {
  const key = worktreeKey(ref)
  return listedWorktree(state, ref) ?? state.looseWorktrees[key] ?? state.caudraMounts[key] ?? null
}

/** Which of Caudra's directories `ref` names, if it names one. */
export function caudraKind(state: AppState, ref: WorktreeRef): CaudraKind | null {
  return state.caudraMounts[worktreeKey(ref)]?.kind ?? null
}

function shownTabOf(state: AppState, tree: Worktree) {
  const tab = state.center.tabs[activeTab(state.center)]
  return tab && isWorktreeTab(tab) && worktreeKey(tab) === keyOf(tree) ? tab : null
}

/** The file the shown tab holds, while it is a file of `tree`. */
export function useShownFile(tree: Worktree): string | null {
  return useApp(state => {
    const tab = shownTabOf(state, tree)
    return tab?.kind === "file" ? tab.path : null
  })
}

/** The commit the shown tab holds, while it is a commit of `tree`. */
export function useShownCommit(tree: Worktree): string | null {
  return useApp(state => {
    const tab = shownTabOf(state, tree)
    return tab?.kind === "commit" ? tab.id : null
  })
}

/** The Caudra directories `tree` listed last, in the order the panel stacks them. */
export function caudraMountsOf(state: AppState, tree: Worktree): CaudraWorktree[] {
  return (state.caudraListings[keyOf(tree)] ?? []).flatMap(key => state.caudraMounts[key] ?? [])
}

/** Whether `ref` names a folder outside every listed worktree, which a
 * terminal opened a file in. */
export function isLoose(state: AppState, ref: WorktreeRef): boolean {
  const loose = state.looseWorktrees[worktreeKey(ref)]
  return loose !== undefined && listedWorktree(state, ref) === null
    && !projectsOf(state, ref.node)?.some(project => project.root === loose.root)
}
