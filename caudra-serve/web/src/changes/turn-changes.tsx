import { lazy, Suspense, useEffect } from "react"

import { CHANGES_FEATURE, type TurnChanges as Changes } from "@/acp/changes"
import { useNear } from "#web/chat/near"
import { changedFilesLabel, changeTotals, unreportedEditsExplanation } from "#web/changes/tree"
import { sessionFeatures, useApp } from "@/store"

const TurnFiles = lazy(() => import("#web/changes/turn-files"))

export function useTurnChanges(sessionId: string | undefined, messageId: string) {
  const supported = useApp((state) => sessionId !== undefined && sessionFeatures(state, sessionId).includes(CHANGES_FEATURE))
  const complete = useApp((state) => sessionId !== undefined && state.turnChanges[sessionId]?.complete)
  const turn = useApp((state) => sessionId === undefined ? undefined : state.turnChanges[sessionId]?.turns[messageId])
  const loadChanges = useApp((state) => state.loadChanges)
  const { ref, near } = useNear<HTMLElement>()

  useEffect(() => {
    if (sessionId !== undefined && supported && near && !complete) void loadChanges(sessionId)
  }, [supported, near, complete, sessionId, loadChanges])

  const changes = supported && turn && (turn.files.length || turn.omittedFiles) ? turn : undefined
  return { ref: supported && !complete ? ref : undefined, changes }
}

export function TurnChanges({ sessionId, turn }: { sessionId: string; turn: Changes }) {
  const { additions, deletions } = changeTotals(turn.files)
  const count = turn.files.length + turn.omittedFiles
  return (
    <section className="turn-files space-y-2">
      <p className="font-medium">{changedFilesLabel(count, additions, deletions)}</p>
      {turn.mayMissEdits && turn.unreportedBy?.length !== 0 && (
        <p className="text-muted-foreground">{unreportedEditsExplanation(turn.unreportedBy)}</p>
      )}
      <Suspense fallback={<p className="px-2">Loading files…</p>}>
        <TurnFiles sessionId={sessionId} turn={turn} />
      </Suspense>
    </section>
  )
}
