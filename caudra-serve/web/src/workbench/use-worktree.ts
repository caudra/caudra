import { useMemo } from "react"

import { usePanel } from "@/router"
import { useApp } from "@/store"
import { DEVICE_TOKEN } from "@/store/shell"
import { workbenchClient } from "./client"
import { selectedWorktree } from "./model"

export function useWorktree() {
  const { sessionId } = usePanel()
  const projects = useApp(state => state.projectTree)
  const cwd = useApp(state => sessionId ? state.sessions[sessionId]?.cwd ?? null : state.group?.root ?? null)
  return selectedWorktree(projects, sessionId, cwd)
}

export function useWorkbenchClient(id: string) {
  return useMemo(() => workbenchClient(id, { token: () => localStorage.getItem(DEVICE_TOKEN) }), [id])
}
