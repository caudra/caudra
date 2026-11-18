import { router } from "expo-router"

import { projectsOf, sessionNode, type AppState, type AppStore } from "@/store"
import { selectedWorktree } from "@/workbench/model"
import { nativeNotifier } from "~/servers/notifier"
import { worktreeFile } from "~/workbench/place"
import { fileHref, type FilePlace } from "~/navigation/routes"

export const OUTSIDE_WORKTREE = "Only files in the session's Git worktree open here."

/** Where `path`, which session `sessionId` names, opens: in the session's worktree, as the web's workbench finds it. */
function filePlace(state: AppState, sessionId: string, path: string, line?: number): FilePlace | null {
  const node = sessionNode(state, sessionId)
  const session = state.sessions[sessionId]
  const cwd = session?.cwd ?? null
  const projects = projectsOf(state, node)?.filter((project) => project.instance === session?.instance) ?? null
  const tree = selectedWorktree(projects, sessionId, cwd)
  const file = tree === null ? null : worktreeFile(path, cwd, tree.root)
  if (tree === null || file === null) return null
  return { node, worktree: tree.id, path: file, ...(tree.instance === undefined ? {} : { instance: tree.instance }), ...(line === undefined ? {} : { line }) }
}

/** Opens a file the session named in the editor. On a miss it lists the server's projects again first, as they may be new. */
export async function openSessionFile(store: AppStore, sessionId: string, path: string, line?: number) {
  let place = filePlace(store.getState(), sessionId, path, line)
  if (place === null) {
    await store.getState().refreshProjects()
    place = filePlace(store.getState(), sessionId, path, line)
  }
  if (place === null) nativeNotifier.message(OUTSIDE_WORKTREE)
  else router.push(fileHref(place))
}
