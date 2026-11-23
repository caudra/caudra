import { PanelRightOpenIcon } from "lucide-react"
import { useContext } from "react"

import { SHELL_CONTROL_FEATURE } from "@/acp/shell"
import { OPEN_OUTPUT, OPENS_SHELL } from "@/chat/shell-view"
import { ServicesContext } from "@/chat/transcript"
import { Button } from "#web/components/ui/button"
import { sessionFeatures, sessionWritable, StoreContext, type AppState, type ShellTarget } from "@/store"

/** The shell command the call `callId` of the rows around started, in the session they belong to and the
 * conversation of the child they are, or null where no view can show it: rows drawn outside the app's
 * store, as a replay's, and a side thread's. */
export function useShellOf(callId: string, taskId?: string): { sessionId: string; shell: ShellTarget } | null {
  const { sessionId, rootSessionId = sessionId, lane, sideThread } = useContext(ServicesContext)
  const store = useContext(StoreContext)
  if (store === null || sideThread || !rootSessionId) return null
  return { sessionId: rootSessionId, shell: { callId, lane: lane ?? null, ...(taskId !== undefined && { taskId }) } }
}

/** Whether `sessionId` takes Stop and Move to background for a command that holds its turn now. */
export function takesShellControl(state: AppState, sessionId: string): boolean {
  return sessionFeatures(state, sessionId).includes(SHELL_CONTROL_FEATURE) && sessionWritable(state, sessionId) && state.sessions[sessionId]?.readiness === "ready"
}

/** Shows what the shell command the call `callId` started prints beside or over the conversation. */
export function OpenShell({ callId, taskId, label = false }: { callId: string; taskId?: string; label?: boolean }) {
  const store = useContext(StoreContext)
  const opened = useShellOf(callId, taskId)
  if (opened === null) return null
  const marks = { [OPENS_SHELL]: callId, "data-testid": "open-shell", onClick: () => store!.getState().openShell(opened.sessionId, opened.shell) }
  return label ? (
    <Button type="button" variant="outline" size="xs" className="pointer-coarse:min-h-11" {...marks}>
      <PanelRightOpenIcon aria-hidden />
      {OPEN_OUTPUT}
    </Button>
  ) : (
    <Button type="button" variant="ghost" size="icon-xs" className="tool-action pointer-coarse:size-11" aria-label={OPEN_OUTPUT} title={OPEN_OUTPUT} {...marks}>
      <PanelRightOpenIcon />
    </Button>
  )
}
