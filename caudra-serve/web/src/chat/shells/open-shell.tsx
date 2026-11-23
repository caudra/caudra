import { PanelRightOpenIcon } from "lucide-react"
import { useContext } from "react"

import { OPEN_OUTPUT, OPENS_SHELL } from "@/chat/shell-view"
import { Button } from "#web/components/ui/button"
import { StoreContext, type ShellTarget } from "@/store"

/** Shows what the shell command `shell` of `sessionId` prints beside or over
 * the conversation. Rows drawn outside the app's store, as a replay's, offer nothing. */
export function OpenShell({ sessionId, shell, label = false }: { sessionId: string; shell: ShellTarget; label?: boolean }) {
  const store = useContext(StoreContext)
  if (store === null) return null
  const marks = { [OPENS_SHELL]: shell.callId, "data-testid": "open-shell", onClick: () => store.getState().openShell(sessionId, shell) }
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
