import { useEffect, useRef, useState } from "react"

import { CITE_THINKING } from "@/chat/cite-source"
import type { MessageItem } from "@/chat/types"
import { BoundedText } from "@/chat/show-more"
import { Button } from "@/components/ui/button"
import { Clock } from "@/chat/clock-leaf"
import { formatElapsed } from "@/chat/clock"
import { useFollowingWindow } from "@/chat/following-window"
import { useStreaming } from "@/chat/streaming"
import { liveReasoningSummary, reasoningSummary, thoughtHeader } from "@/chat/reasoning-summary"
import { WindowControl } from "@/chat/tools/window"
import "@/chat/streaming.css"

const THINKING_CHARS = 4096
export const LIVE_REASONING = "Live reasoning"

export function Thinking({ item }: { item: MessageItem }) {
  const live = useStreaming(item.key)
  const [expanded, setExpanded] = useState(false)
  const since = useRef(Date.now())
  const { title, body } = live ? liveReasoningSummary(item.text) : reasoningSummary(item.text)
  const window = useFollowingWindow(body.slice(-THINKING_CHARS), live)
  useEffect(() => {
    if (!live) setExpanded(false)
  }, [live])
  const header = <span className="min-w-0 truncate">{thoughtHeader(title, live)}</span>
  return (
    <section
      className="rounded-md border-l-2 pl-3 text-xs text-muted-foreground"
      data-testid="thought"
      data-cite={CITE_THINKING}
    >
      <div className="flex items-center gap-2" data-streaming={live || undefined}>
        {live && <span className="thought-activity size-1.5 shrink-0 rounded-full bg-current" aria-hidden />}
        {live || body !== "" ? (
          <Button
            variant="ghost"
            size="sm"
            className="min-w-0 px-0 text-left"
            aria-expanded={expanded}
            onClick={() => setExpanded(!expanded)}
          >
            <span aria-hidden>{expanded ? "▾" : "▸"}</span>
            {header}
          </Button>
        ) : header}
        {live ? <Clock since={since.current} /> : item.durationMs !== undefined && <span className="shrink-0">· {formatElapsed(item.durationMs)}</span>}
      </div>
      {expanded && body !== "" && (live ? <>
        <pre
          {...window.props}
          role="group"
          aria-label={LIVE_REASONING}
          className="max-h-[10lh] overflow-hidden whitespace-pre-wrap font-sans data-[captured]:overflow-auto data-[captured]:overscroll-contain"
        >{window.shown}</pre>
        <WindowControl paused={window.paused} resume={window.resume} />
      </> : (
        <BoundedText
          text={body}
          className="max-h-80 overflow-auto font-sans whitespace-pre-wrap"
        />
      ))}
    </section>
  )
}
