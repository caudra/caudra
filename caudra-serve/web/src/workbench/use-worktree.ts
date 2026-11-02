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
  const instance = useApp(state => sessionId ? state.sessions[sessionId]?.instance : state.group?.instance)
  const cwd = useApp(state => sessionId ? state.sessions[sessionId]?.cwd ?? null : state.group?.root ?? null)
  return selectedWorktree(projects?.filter(project => project.instance === instance) ?? null, sessionId, cwd)
}

export function useWorkbenchClient(id: string, node?: NodeId, instance?: string) {
  return useMemo(() => workbenchClient(id, { node, instance, token: () => localStorage.getItem(DEVICE_TOKEN) }), [id, node, instance])
}
