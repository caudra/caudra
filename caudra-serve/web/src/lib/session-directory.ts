import type { AppState } from "@/store"

export function newTerminalDirectory(state: AppState): string | null {
  const active = state.activeSessionId === null ? null : state.sessions[state.activeSessionId]
  return state.group?.root ?? active?.cwd ?? null
}
