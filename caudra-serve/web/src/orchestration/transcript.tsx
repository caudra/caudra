import { useCallback, useLayoutEffect, useMemo, useRef, useState } from "react"

import { pageTranscript } from "@/chat/children/reconcile"
import { deriveRows } from "@/chat/timeline"
import { TimelineItem } from "#web/chat/timeline-row"
import { fixedTranscript, ServicesContext, TranscriptContext, type ChatServices } from "@/chat/transcript"
import { Button } from "#web/components/ui/button"
import { MediaProvider } from "#web/media/context"
import { sessionFeatures, useApp } from "@/store"
import {
  TRANSCRIPT_PAGE_MESSAGES,
  TRANSCRIPT_TAIL_FEATURE,
  type TranscriptPage,
  type TranscriptPosition
} from "@/orchestration/model"
import { transcriptStart } from "./refresh"
import { useRemote, useTailTranscript } from "./use-remote"

const TRANSCRIPT_ROWS = 50
const FOLLOW_END_PX = 24
/** A saved transcript is read, never acted on. */
const READ_ONLY: ChatServices = {}

/** One saved page as the transcript its rows read, and those rows. */
function pageRows(page: TranscriptPage, cursor: number) {
  const transcript = pageTranscript(page, cursor)
  return { cursor, source: fixedTranscript(transcript), rows: deriveRows(null, transcript).rows }
}

interface TranscriptProps {
  sessionId: string
  taskId: string
  invocationId: string
  revision: number | string
  terminal?: boolean
}

interface ScrollSnapshot {
  element: HTMLElement
  anchor: HTMLElement | undefined
  offset: number
  height: number
  follow: boolean
}

export function Transcript(props: TranscriptProps) {
  const tail = useApp((state) => sessionFeatures(state, props.sessionId).includes(TRANSCRIPT_TAIL_FEATURE))
  return tail ? (
    <TailTranscript key={`${props.sessionId}:${props.taskId}:${props.invocationId}`} {...props} />
  ) : (
    <ForwardTranscript {...props} />
  )
}

function TailTranscript({ sessionId, taskId, invocationId, terminal = false }: TranscriptProps) {
  const read = useApp((state) => state.taskTranscript)
  const saved = useApp((state) => state.taskTranscriptSaves[sessionId]?.[taskId])
  const section = useRef<HTMLElement>(null)
  const scroll = useRef<ScrollSnapshot | null>(null)
  const prepending = useRef(false)
  const captureScroll = useCallback(() => {
    const transcript = section.current
    const element = transcript?.closest<HTMLElement>("[data-task-scroll]")
    if (!transcript || !element) return
    const bounds = element.getBoundingClientRect()
    const rendered = [...transcript.querySelectorAll<HTMLElement>("[data-transcript-row]")]
    const anchor = rendered.find((row) => {
      const { top, bottom } = row.getBoundingClientRect()
      return bottom > bounds.top && top < bounds.bottom
    })
    scroll.current = {
      element,
      anchor,
      offset: anchor?.getBoundingClientRect().top ?? 0,
      height: element.scrollHeight,
      follow:
        !prepending.current &&
        (rendered.length === 0 ||
          element.scrollHeight - element.scrollTop - element.clientHeight <= FOLLOW_END_PX)
    }
  }, [])
  const load = useCallback(
    (position: TranscriptPosition) => read(sessionId, taskId, position),
    [read, sessionId, taskId]
  )
  const { data, error, refresh, earlier, loadingEarlier } = useTailTranscript(
    taskId,
    invocationId,
    load,
    saved,
    terminal,
    captureScroll
  )
  const pages = useMemo(() => data?.pages.map((page) => pageRows(page, transcriptStart(page))) ?? [], [data])
  const empty = pages.every((page) => page.rows.length === 0)
  useLayoutEffect(() => {
    const before = scroll.current
    if (!before) return
    scroll.current = null
    if (before.follow) before.element.scrollTop = before.element.scrollHeight
    else if (before.anchor?.isConnected)
      before.element.scrollTop += before.anchor.getBoundingClientRect().top - before.offset
    else if (prepending.current)
      before.element.scrollTop += before.element.scrollHeight - before.height
    prepending.current = false
  }, [data, error])
  return (
    <section
      ref={section}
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
        {data?.total
          ? `Saved messages ${transcriptStart(data.pages[0]) + 1}–${data.total} of ${data.total}. `
          : ""}
        New messages appear when the task saves them.
      </p>
      <Button
        variant="outline"
        size="sm"
        className="min-h-11 self-start"
        disabled={!data || data.pages[0].prevCursor === null || loadingEarlier}
        onClick={() => {
          prepending.current = true
          earlier()
        }}
      >
        {loadingEarlier ? "Loading earlier…" : "Load earlier"}
      </Button>
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
      {!data && !error && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading transcript…
        </p>
      )}
      {data && empty && <p className="text-sm text-muted-foreground">No saved messages yet.</p>}
      <ServicesContext value={READ_ONLY}>
        <MediaProvider transcripts={pages.map(({ source }) => source)} sessionId={sessionId}>
          <div className="flex min-w-0 flex-col gap-4" data-testid="task-transcript-rows">
            {pages.map(({ cursor, source, rows }) => (
              <TranscriptContext key={cursor} value={source}>
                {rows.map((row) => (
                  <div key={row.key} data-transcript-row={`${cursor}/${row.key}`}>
                    <TimelineItem row={row} />
                  </div>
                ))}
              </TranscriptContext>
            ))}
          </div>
        </MediaProvider>
      </ServicesContext>
    </section>
  )
}

function ForwardTranscript({ sessionId, taskId, revision }: TranscriptProps) {
  const read = useApp((state) => state.taskTranscript)
  const [cursor, setCursor] = useState(0)
  const [shown, setShown] = useState(TRANSCRIPT_ROWS)
  const fetchTranscriptPage = useCallback(
    () => read(sessionId, taskId, cursor),
    [read, sessionId, taskId, cursor]
  )
  const { data: page, error, refresh } = useRemote(fetchTranscriptPage, revision)
  const shownPage = useMemo(() => (page ? pageRows(page, cursor) : null), [page, cursor])
  const rows = shownPage?.rows ?? []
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
      {shownPage && (
        <ServicesContext value={READ_ONLY}>
          <MediaProvider transcripts={[shownPage.source]} sessionId={sessionId}>
            <TranscriptContext value={shownPage.source}>
              <div className="flex min-w-0 flex-col gap-4" data-testid="task-transcript-rows">
                {rows.slice(0, shown).map((row) => (
                  <TimelineItem key={row.key} row={row} />
                ))}
              </div>
            </TranscriptContext>
          </MediaProvider>
        </ServicesContext>
      )}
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
