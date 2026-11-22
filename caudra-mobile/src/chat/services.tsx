import { createContext, useContext, useMemo, type ReactNode } from "react"

import type { EditRequest } from "@/acp/changes"
import { ServicesContext, type ChatServices } from "@/chat/transcript"
import { chatOpenFor, useApp } from "@/store"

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
 * `rootSessionId`, the server's diff of an edit and, while it is ready, a
 * stop to a task or child. A `sideThread`'s rows are a side answer's, which
 * the session cites but never forks or reverts at. Rows keep whether they are
 * open under `sessionId` too, unless a `FoldScope` inside says otherwise,
 * and read paths against where it runs. */
export function RowServices({ rootSessionId, sessionId, sideThread = false, children }: { rootSessionId: string; sessionId: string; sideThread?: boolean; children: ReactNode }) {
  const outputPage = useApp((state) => state.outputPage)
  const editDiff = useApp((state) => state.editDiff)
  const stopChild = useApp((state) => state.stopChild)
  const ready = useApp((state) => chatOpenFor(state, rootSessionId) && state.sessions[rootSessionId]?.readiness === "ready")
  const cwd = useApp((state) => state.sessions[sessionId]?.cwd ?? null)
  const showDecisions = useApp((state) => state.sessionControls[rootSessionId]?.showDecisions ?? true)
  const services = useMemo<ChatServices>(
    () => ({
      sessionId,
      showDecisions,
      sideThread,
      outputPage: (id, handle, offset) => outputPage(sessionId, id, handle, offset),
      editDiff: (request: EditRequest) => editDiff(rootSessionId, request),
      stopChild: ready ? (id, kind) => stopChild(rootSessionId, id, kind) : undefined,
    }),
    [rootSessionId, sessionId, sideThread, outputPage, editDiff, stopChild, ready, showDecisions]
  )
  return (
    <ServicesContext value={services}>
      <SessionCwd value={cwd}>
        <FoldScope value={sessionId}>{children}</FoldScope>
      </SessionCwd>
    </ServicesContext>
  )
}
