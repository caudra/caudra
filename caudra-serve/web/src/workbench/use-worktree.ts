import { useMemo } from "react"

import { nodeOf, type NodeId } from "@/lib/node"
import { usePanel } from "@/router"
import { projectsOf, sessionNode, useApp } from "@/store"
import { DEVICE_TOKEN } from "@/store/shell"
import { workbenchClient } from "./client"
import { selectedWorktree } from "./model"

export function useWorktree() {
  const { sessionId } = usePanel()
  const node = useApp(state => sessionId ? sessionNode(state, sessionId) : nodeOf(state.group))
  const projects = useApp(state => projectsOf(state, node))
  const cwd = useApp(state => sessionId ? state.sessions[sessionId]?.cwd ?? null : state.group?.root ?? null)
  return selectedWorktree(projects, sessionId, cwd)
}

export function useWorkbenchClient(id: string, node?: NodeId) {
  return useMemo(() => workbenchClient(id, { node, token: () => localStorage.getItem(DEVICE_TOKEN) }), [id, node])
}
