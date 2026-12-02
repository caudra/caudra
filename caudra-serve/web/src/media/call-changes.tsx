import { useEffect, useState } from "react"

import { useNear } from "#web/chat/near"
import { cardSummary, mediaSummarySchema, summaryUrl, type SummaryKind } from "@/media/summary"
import { mediaRequest } from "./client"
import { useMediaSession, useMediaTarget } from "./context"

export const CALL_CHANGES = "What the call changed"

export function moreChanges(count: number): string {
  return `${count} more`
}

/** The first few changes from the stored version `before` to `after`, as the node tells them,
 * read once the card comes near the view. A summary that cannot be read shows nothing. */
export function CallChanges({ after, before, kind }: { after: string; before: string; kind: SummaryKind }) {
  const { ref, near } = useNear<HTMLDivElement>()
  const target = useMediaTarget()
  const session = useMediaSession()
  const url = summaryUrl(after, before, kind, { ...target, session })
  const [summary, setSummary] = useState<{ url: string; text: string } | null>(null)
  useEffect(() => {
    if (!near || summary?.url === url) return
    const controller = new AbortController()
    mediaRequest(url, { signal: controller.signal })
      .then(async (response) => mediaSummarySchema.parse(await response.json()))
      .then(({ text }) => setSummary({ url, text }), () => undefined)
    return () => controller.abort()
  }, [near, url, summary?.url])
  const shown = summary?.url === url ? cardSummary(summary.text) : null
  return (
    <div ref={ref} data-testid="call-changes">
      {shown && shown.lines.length > 0 && (
        <ul aria-label={CALL_CHANGES} className="tool-caption font-mono text-xs whitespace-pre-wrap break-words">
          {shown.lines.map((line, index) => <li key={index}>{line}</li>)}
          {shown.more > 0 && <li>{moreChanges(shown.more)}</li>}
        </ul>
      )}
    </div>
  )
}
