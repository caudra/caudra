import { lazy, Suspense, useEffect, useRef, useState } from "react"

import { CHANGES_FEATURE } from "@/acp/changes"
import { promptMessageId } from "@/chat/timeline"
import type { ChatItem } from "@/chat/types"
import { changeTotals, MAY_MISS_EDITS } from "@/changes/tree"
import { useApp } from "@/store"

const TurnFiles = lazy(() => import("@/changes/turn-files"))
const NEAR_VIEWPORT = "600px"

export function changedFilesLabel(count: number, additions: number, deletions: number): string {
  return `${count} ${count === 1 ? "file" : "files"} changed (+${additions} −${deletions})`
}

/** Reads again what the session's last turn changed once it ends. */
export function useTurnEndRefresh(sessionId: string, items: readonly ChatItem[], running: boolean) {
  const supported = useApp((state) => state.serverFeatures.includes(CHANGES_FEATURE))
  const refreshTurnChanges = useApp((state) => state.refreshTurnChanges)
  const ran = useRef(running)
  const prompt = items.findLast((item) => item.type === "message" && item.role === "user")
  const messageId = prompt ? promptMessageId(prompt.key) : null
  useEffect(() => {
    if (supported && messageId && ran.current && !running)
      void refreshTurnChanges(sessionId, messageId)
    ran.current = running
  }, [supported, running, sessionId, messageId, refreshTurnChanges])
}

/** What the turn its prompt `messageId` started changed, under its last row. */
export function TurnChanges({ sessionId, messageId }: { sessionId: string; messageId: string }) {
  const supported = useApp((state) => state.serverFeatures.includes(CHANGES_FEATURE))
  const complete = useApp((state) => state.turnChanges[sessionId]?.complete ?? false)
  const turn = useApp((state) => state.turnChanges[sessionId]?.turns[messageId])
  const loadChanges = useApp((state) => state.loadChanges)
  const [expanded, setExpanded] = useState(false)
  const sentinel = useRef<HTMLDivElement>(null)

  useEffect(() => {
    const element = sentinel.current
    if (!supported || complete || !element) return
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) void loadChanges(sessionId)
      },
      { rootMargin: NEAR_VIEWPORT }
    )
    observer.observe(element)
    return () => observer.disconnect()
  }, [supported, complete, sessionId, loadChanges])

  if (!supported) return null
  if (!turn || (turn.files.length === 0 && !turn.mayMissEdits)) return <div ref={sentinel} />
  const { additions, deletions } = changeTotals(turn.files)
  const count = turn.files.length + turn.omittedFiles
  return (
    <div ref={sentinel} className="mt-2 text-xs text-muted-foreground" data-testid="turn-changes">
      {count > 0 ? (
        <button
          className="flex min-h-11 items-center gap-2 rounded-md px-2 hover:bg-accent hover:text-accent-foreground"
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
        >
          <span aria-hidden>{expanded ? "▾" : "▸"}</span>
          {changedFilesLabel(count, additions, deletions)}
        </button>
      ) : null}
      {turn.mayMissEdits && <p className="px-2">{MAY_MISS_EDITS}</p>}
      {expanded && (
        <Suspense fallback={<p className="px-2">Loading files…</p>}>
          <TurnFiles sessionId={sessionId} turn={turn} />
        </Suspense>
      )}
    </div>
  )
}
