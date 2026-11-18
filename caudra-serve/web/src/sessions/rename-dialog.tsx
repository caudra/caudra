import { lazy, Suspense, useContext, useEffect } from "react"

import { Dialog, DialogContent, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { RENAME_SESSION } from "#web/lib/menu-labels"
import type { ListedSession } from "@/sessions/api"
import { StoreContext, useApp } from "@/store"

const RenameSession = lazy(() => import("#web/sessions/rename-form"))

/** The chat tab that shows the session `id`. */
const chatTabOf = (id: string) => `[data-testid="chat-tab"][data-session-id="${CSS.escape(id)}"]`

/** Renames `session` once a chat tab's menu or its Session menu asks to.
 * Closing it returns focus to the menu's button, else to the chat's tab. */
export function RenameSessionDialog({ session }: { session: ListedSession }) {
  const store = useContext(StoreContext)!
  const open = useApp((state) => state.renaming === session.id)
  const setRenaming = useApp((state) => state.setRenaming)
  const returnFocus = useFocusReturn(open)
  const close = () => setRenaming(null)
  useEffect(
    () => () => {
      if (store.getState().renaming === session.id) store.getState().setRenaming(null)
    },
    [store, session.id]
  )
  return (
    <Dialog open={open} onOpenChange={(next) => !next && close()}>
      <DialogContent
        aria-describedby={undefined}
        data-testid="rename-session-dialog"
        onCloseAutoFocus={(event) => {
          returnFocus(event)
          const focused = document.activeElement
          if (event.defaultPrevented || (focused !== null && focused !== document.body && !(event.target as Node).contains(focused))) return
          event.preventDefault()
          document.querySelector<HTMLElement>(chatTabOf(session.id))?.focus()
        }}
      >
        <DialogHeader>
          <DialogTitle>{RENAME_SESSION}</DialogTitle>
        </DialogHeader>
        {open && (
          <Suspense fallback={null}>
            <RenameSession dialog session={session} close={close} />
          </Suspense>
        )}
      </DialogContent>
    </Dialog>
  )
}
