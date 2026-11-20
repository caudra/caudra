import { createContext, useContext, useMemo, type ReactNode } from "react"

import type { EditRequest } from "@/acp/changes"
import { ServicesContext, type ChatServices } from "@/chat/transcript"
import { useApp } from "@/store"

/** Where the rows inside keep whether they are open, apart from rows of the
 * same calls drawn elsewhere: the session's own rows, a child's, or one side
 * answer's. */
export const FoldScope = createContext("")

/** Where the session whose calls the rows inside show runs, where it is known. */
export const SessionCwd = createContext<string | null>(null)

/** The key the row `id` keeps whether it is open under. */
export function useFoldKey(id: string): string {
  return `${useContext(FoldScope)}:${id}`
}

/** What the rows around it ask of the session `sessionId` whose calls they
 * are: the pages of an output too large to send, and, of the root
 * `rootSessionId`, the server's diff of an edit. Rows keep whether they are
 * open under `sessionId` too, unless a `FoldScope` inside says otherwise,
 * and read paths against where it runs. */
export function RowServices({ rootSessionId, sessionId, children }: { rootSessionId: string; sessionId: string; children: ReactNode }) {
  const outputPage = useApp((state) => state.outputPage)
  const editDiff = useApp((state) => state.editDiff)
  const cwd = useApp((state) => state.sessions[sessionId]?.cwd ?? null)
  const showDecisions = useApp((state) => state.sessionControls[rootSessionId]?.showDecisions ?? true)
  const services = useMemo<ChatServices>(
    () => ({
      sessionId,
      showDecisions,
      outputPage: (id, handle, offset) => outputPage(sessionId, id, handle, offset),
      editDiff: (request: EditRequest) => editDiff(rootSessionId, request),
    }),
    [rootSessionId, sessionId, outputPage, editDiff, showDecisions]
  )
  return (
    <ServicesContext value={services}>
      <SessionCwd value={cwd}>
        <FoldScope value={sessionId}>{children}</FoldScope>
      </SessionCwd>
    </ServicesContext>
  )
}
