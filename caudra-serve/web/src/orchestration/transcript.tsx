import { useCallback, useMemo, useState } from "react"

import { CardContext } from "@/chat/cards"
import { TimelineItem } from "@/chat/timeline-row"
import { timelineProjection } from "@/chat/timeline"
import { Button } from "@/components/ui/button"
import { useApp } from "@/store"
import { TRANSCRIPT_PAGE_MESSAGES, transcriptSession } from "./model"
import { useRemote } from "./use-remote"

const TRANSCRIPT_ROWS = 50

export function Transcript({
  sessionId,
  taskId,
  revision
}: {
  sessionId: string
  taskId: string
  revision: number | string
}) {
  const read = useApp((state) => state.taskTranscript)
  const [cursor, setCursor] = useState(0)
  const [shown, setShown] = useState(TRANSCRIPT_ROWS)
  const fetchTranscriptPage = useCallback(
    () => read(sessionId, taskId, cursor),
    [read, sessionId, taskId, cursor]
  )
  const { data: page, error, refresh } = useRemote(fetchTranscriptPage, revision)
  const rows = useMemo(
    () => (page ? timelineProjection()(transcriptSession(page, cursor).items) : []),
    [page, cursor]
  )
  function navigate(position: number) {
    setCursor(position)
    setShown(TRANSCRIPT_ROWS)
  }
  return (
    <section
      className="flex min-w-0 flex-col gap-3"
      aria-label="Subagent transcript"
      data-testid="task-transcript"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="text-sm font-medium">
          Transcript <span className="font-normal text-muted-foreground">· read-only</span>
        </h3>
        <Button variant="ghost" size="sm" className="min-h-11" onClick={refresh}>
          Refresh transcript
        </Button>
      </div>
      <p className="text-xs text-muted-foreground">
        Saved messages, starting at {cursor + 1}. Progress appears here when the task saves a
        checkpoint.
      </p>
      <div className="flex flex-wrap gap-2">
        <Button
          variant="outline"
          size="sm"
          className="min-h-11"
          disabled={cursor === 0}
          onClick={() => navigate(Math.max(0, cursor - TRANSCRIPT_PAGE_MESSAGES))}
        >
          Load earlier
        </Button>
        <Button
          variant="outline"
          size="sm"
          className="min-h-11"
          disabled={page?.nextCursor == null}
          onClick={() => {
            if (page?.nextCursor != null) navigate(page.nextCursor)
          }}
        >
          Load later
        </Button>
      </div>
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
      {!page && !error && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading transcript…
        </p>
      )}
      {page && rows.length === 0 && (
        <p className="text-sm text-muted-foreground">No saved messages yet.</p>
      )}
      <CardContext.Provider value={{}}>
        <div className="flex min-w-0 flex-col gap-4" data-testid="task-transcript-rows">
          {rows.slice(0, shown).map((row) => (
            <TimelineItem key={row.key} row={row} />
          ))}
        </div>
      </CardContext.Provider>
      {rows.length > shown && (
        <Button
          variant="outline"
          className="min-h-11"
          onClick={() => setShown(shown + TRANSCRIPT_ROWS)}
        >
          Show more of this page
        </Button>
      )}
    </section>
  )
}
