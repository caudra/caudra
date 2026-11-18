import { useContext } from "react"

import { EMPTY_DRAFT, joinedDrafts } from "@/composer/draft"
import { RETURNED_SEPARATOR } from "@/composer/task-lanes"
import { Button } from "#web/components/ui/button"
import { returnedOf, StoreContext, useApp } from "@/store"

import { MOVE_TO_COMPOSER, UNREAD_GUIDANCE } from "@/chat/children/words"

/** Guidance this page sent that task `taskId` gave back unread while no
 * message box of its own could take it, which the person can move to the
 * session's message box. */
export function UnreadGuidance({ sessionId, taskId }: { sessionId: string; taskId: string }) {
  const returned = useApp((state) => returnedOf(state, sessionId, taskId))
  const takeReturnedGuidance = useApp((state) => state.takeReturnedGuidance)
  const setDraft = useApp((state) => state.setDraft)
  const store = useContext(StoreContext)!
  if (!returned?.length) return null
  const moveToComposer = () => {
    const text = takeReturnedGuidance(sessionId, taskId)
    if (text !== null) setDraft(sessionId, joinedDrafts(store.getState().drafts[sessionId] ?? EMPTY_DRAFT, { text, attachments: [] }))
  }
  return (
    <div className="child-bar" data-testid="unread-guidance">
      <div role="status">
        <p className="text-sm">{UNREAD_GUIDANCE}</p>
        <p className="line-clamp-4 whitespace-pre-wrap text-sm text-muted-foreground">{returned.map((entry) => entry.text).join(RETURNED_SEPARATOR)}</p>
      </div>
      <Button type="button" variant="outline" size="sm" className="min-h-11 self-start md:min-h-8" onClick={moveToComposer}>
        {MOVE_TO_COMPOSER}
      </Button>
    </div>
  )
}
