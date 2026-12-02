import { useEffect, useState } from "react"
import { CopyIcon, MessageSquareQuoteIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { useCopied } from "#web/hooks/use-copied"
import { usePanel } from "#web/router"
import { useAddToChat } from "./open"
import { textAttachment } from "@/composer/draft"
import { errorMessage } from "@/lib/error-message"
import type { workbenchClient } from "@/workbench/client"
import type { DiffQuery } from "@/workbench/schema"
import { summaryBlock, summaryName } from "@/workbench/summary"

export const SUMMARIZING = "Summarizing the changes…"
export const COPY_SUMMARY = "Copy summary"
export const ADD_SUMMARY = "Add to chat"
const SUMMARY_COPIED = "Summary"
const NOTE = "px-3 py-6 text-center text-xs text-muted-foreground"

type Summary = { kind: "loading" } | { kind: "error"; error: string } | { kind: "ready"; text: string }

/** What changed in the drawing or workbook of the diff `query` names, told by the server as the
 * agent reads it, read again when `refresh` changes, with ways to copy it or add it to the chat. */
export function DiffSummary({ client, query, refresh }: { client: ReturnType<typeof workbenchClient>; query: DiffQuery; refresh: unknown }) {
  const [summary, setSummary] = useState<Summary>({ kind: "loading" })
  const { sessionId } = usePanel()
  const addToChat = useAddToChat()
  const copied = useCopied()
  const key = JSON.stringify(query)
  useEffect(() => {
    let disposed = false
    setSummary({ kind: "loading" })
    client.summary(JSON.parse(key) as DiffQuery).then(
      ({ text }) => { if (!disposed) setSummary({ kind: "ready", text }) },
      error => { if (!disposed) setSummary({ kind: "error", error: errorMessage(error) }) },
    )
    return () => { disposed = true }
  }, [client, key, refresh])
  if (summary.kind === "loading") return <p role="status" className={NOTE}>{SUMMARIZING}</p>
  if (summary.kind === "error") return <p role="alert" className="wb-error">{summary.error}</p>
  const { text } = summary
  return <div className="flex min-h-0 flex-1 flex-col" data-testid="diff-summary">
    <div className="flex flex-wrap gap-2 px-3 pt-2">
      <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" aria-label={copied.said ?? COPY_SUMMARY} onClick={() => void copied.copy(text, SUMMARY_COPIED)}>
        <CopyIcon />{COPY_SUMMARY}
      </Button>
      <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={!sessionId} onClick={() => addToChat({ ...textAttachment(summaryBlock(query.path, text)), name: summaryName(query.path) })}>
        <MessageSquareQuoteIcon />{ADD_SUMMARY}
      </Button>
    </div>
    <pre className="min-h-0 flex-1 overflow-auto px-3 py-2 font-mono text-xs whitespace-pre-wrap break-words">{text}</pre>
  </div>
}
