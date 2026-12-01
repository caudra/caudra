import { lazy, Suspense, useEffect, useState } from "react"
import { InfoIcon } from "lucide-react"

import { CHANGES_FEATURE } from "@/acp/changes"
import { useNear } from "#web/chat/near"
import { measureHeader, STICKY_HEADER, STICKY_SCOPE } from "#web/chat/sticky"
import { ABOUT_CHANGES, changedFilesLabel, changeTotals, unreportedEditsExplanation } from "#web/changes/tree"
import { Popover, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"
import { sessionFeatures, useApp } from "@/store"

const TurnFiles = lazy(() => import("#web/changes/turn-files"))

/** What the turn its prompt `messageId` started changed, under its last row. */
export function TurnChanges({ sessionId, messageId }: { sessionId: string; messageId: string }) {
  const supported = useApp((state) => sessionFeatures(state, sessionId).includes(CHANGES_FEATURE))
  const complete = useApp((state) => state.turnChanges[sessionId]?.complete ?? false)
  const turn = useApp((state) => state.turnChanges[sessionId]?.turns[messageId])
  const loadChanges = useApp((state) => state.loadChanges)
  const [expanded, setExpanded] = useState(false)
  const { ref: sentinel, near } = useNear()

  useEffect(() => {
    if (supported && near && !complete) void loadChanges(sessionId)
  }, [supported, near, complete, sessionId, loadChanges])

  if (!supported) return null
  if (!turn || turn.files.length === 0) return <div ref={sentinel} />
  const { additions, deletions } = changeTotals(turn.files)
  const count = turn.files.length + turn.omittedFiles
  return (
    <div ref={sentinel} className={`turn-changes ${STICKY_SCOPE}`} data-testid="turn-changes">
      <div ref={measureHeader} className={`flex items-center ${STICKY_HEADER}`}>
        <button
          type="button"
          className="-mx-1 flex min-h-6 items-center gap-2 rounded-md px-1 hover:bg-accent hover:text-accent-foreground pointer-coarse:min-h-11"
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
        >
          <span aria-hidden>{expanded ? "▾" : "▸"}</span>
          {changedFilesLabel(count, additions, deletions)}
        </button>
        {turn.mayMissEdits && turn.unreportedBy?.length !== 0 && (
          <Popover>
            <PopoverTrigger asChild>
              <button
                type="button"
                aria-label={ABOUT_CHANGES}
                className="flex size-6 shrink-0 items-center justify-center rounded-md hover:bg-accent hover:text-accent-foreground focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:size-11"
              >
                <InfoIcon aria-hidden className="size-3.5" />
              </button>
            </PopoverTrigger>
            <PopoverContent side="top" align="end" className="text-xs" aria-label={ABOUT_CHANGES}>
              <p>{unreportedEditsExplanation(turn.unreportedBy)}</p>
            </PopoverContent>
          </Popover>
        )}
      </div>
      {expanded && (
        <Suspense fallback={<p className="px-2">Loading files…</p>}>
          <TurnFiles sessionId={sessionId} turn={turn} />
        </Suspense>
      )}
    </div>
  )
}
