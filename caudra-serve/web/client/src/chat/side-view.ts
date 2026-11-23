/** A shell command a session's side view shows: by the call that started it in the conversation of the child
 * `lane`, the session's own when null, and by the background task it runs as once it runs as one. */
export interface ShellTarget {
  callId: string
  lane: string | null
  taskId?: string
}

/** What a session shows beside or over its own conversation: a child's conversation, kept under `key`, or what a
 * shell command prints. */
export type SideView = { kind: "child"; key: string } | ({ kind: "shell" } & ShellTarget)

type SideViews = { sideViews: Readonly<Record<string, SideView>> }

/** The key of the child conversation `sessionId` shows beside or over its own, or null. */
export function openChildOf(state: SideViews, sessionId: string): string | null {
  const view = state.sideViews[sessionId]
  return view?.kind === "child" ? view.key : null
}

/** The shell command `sessionId` shows beside or over its own conversation, or null. */
export function openShellOf(state: SideViews, sessionId: string): ShellTarget | null {
  const view = state.sideViews[sessionId]
  return view?.kind === "shell" ? view : null
}
