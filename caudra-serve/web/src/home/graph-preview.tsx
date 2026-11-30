import { useEffect, useState } from "react"

import type { WorktreeRef } from "@/center/model"
import { errorMessage } from "@/lib/error-message"
import { useNow } from "#web/hooks/use-now"
import { useApp } from "@/store"
import type { workbenchClient } from "@/workbench/client"
import { NO_REF_STATES, refLabels, relativeTime } from "#web/workbench/source-control/graph/format"
import { paint, ROW_HEIGHT } from "#web/workbench/source-control/graph/lanes"
import { GRAPH_ROW, Lanes, RefBadges, Summary } from "#web/workbench/source-control/graph/row"
import { graphItems, itemGraph, type GraphItem } from "#web/workbench/source-control/graph/use-graph"

const INCOMING_CHANGES = "Incoming changes"
const OUTGOING_CHANGES = "Outgoing changes"
const LOADING = "Loading commits…"
const NO_COMMITS = "No commits yet."

type Preview = { items: GraphItem[]; error: string | null; loading: boolean }

/** The newest `limit` rows of the worktree's commit graph, read once each time `client` changes. */
export function useGraphPreview(client: ReturnType<typeof workbenchClient>, limit: number): Preview {
  const [preview, setPreview] = useState<Preview>({ items: [], error: null, loading: true })
  useEffect(() => {
    let current = true
    setPreview((previous) => ({ ...previous, loading: true }))
    client.graph({ offset: 0, limit }).then(
      (page) => { if (current) setPreview({ items: graphItems(page, client), error: null, loading: false }) },
      (error: unknown) => { if (current) setPreview({ items: [], error: errorMessage(error), loading: false }) },
    )
    return () => { current = false }
  }, [client, limit])
  return preview
}

/** The commits `preview` read, on their lanes; a click opens a commit in a tab of pane `group`. */
export function GraphPreview({ preview, worktree, group }: { preview: Preview; worktree: WorktreeRef; group: string | undefined }) {
  const now = useNow()
  const openCenterTab = useApp((state) => state.openCenterTab)
  if (preview.error !== null) return <p role="alert" className="text-sm text-destructive">{preview.error}</p>
  if (preview.items.length === 0) return <p role="status" className="text-sm text-muted-foreground">{preview.loading ? LOADING : NO_COMMITS}</p>
  return (
    <ul className="grid overflow-hidden rounded-md border py-1" data-testid="home-graph">
      {preview.items.map((item) => {
        const { commit, row } = item
        const graph = itemGraph(item)
        if (commit === null) {
          return (
            <li key={row.kind} className={`${GRAPH_ROW} text-muted-foreground italic`} style={{ height: ROW_HEIGHT }}>
              <Lanes {...graph} />
              <span className="truncate">{row.kind === "incoming" ? INCOMING_CHANGES : OUTGOING_CHANGES}</span>
            </li>
          )
        }
        const labels = refLabels(commit.refs, NO_REF_STATES)
        return (
          <li key={commit.id} style={{ height: ROW_HEIGHT }}>
            <button type="button" className={`${GRAPH_ROW} h-full w-full text-left focus-visible:outline-1 focus-visible:-outline-offset-1 focus-visible:outline-ring`} data-testid="home-commit" data-commit={commit.id} title={commit.summary}
              onClick={() => openCenterTab({ kind: "commit", id: commit.id, ...worktree }, { group, focus: true })}>
              <Lanes {...graph} />
              <span className="flex min-w-0 flex-1 items-center gap-1.5">
                <Summary labels={labels}>{commit.summary}</Summary>
                <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground">{commit.author}</span>
                <RefBadges labels={labels} color={paint(row.color)} defaultBranch={null} />
                <span className="shrink-0 text-xs text-muted-foreground tabular-nums">{relativeTime(commit.committed, now)}</span>
              </span>
            </button>
          </li>
        )
      })}
    </ul>
  )
}
