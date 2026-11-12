import { useEffect, useRef, useState } from "react"

import { CITE_THINKING } from "@/chat/cite-source"
import type { MessageItem } from "@/chat/types"
import { BoundedText } from "@/chat/show-more"
import { Button } from "@/components/ui/button"
import { Clock } from "@/chat/clock-leaf"
import { formatElapsed } from "@/chat/clock"
import { useFollowingWindow } from "@/chat/following-window"
import { useStreaming } from "@/chat/streaming"
import { brief } from "@/chat/budget"
import { WindowControl } from "@/chat/tools/window"
import "@/chat/streaming.css"

const THINKING_CHARS = 4096
export const LIVE_REASONING = "Live reasoning"

export function thinkingTitle(text: string, live: boolean): string {
  const complete = live ? text.slice(0, text.lastIndexOf("\n") + 1) : text
  const headings = [...complete.matchAll(/^ {0,3}#{1,6}[ \t]+(.+?)[ \t]*#*[ \t]*$|^[ \t]*(?:\*\*(.+?)\*\*|__(.+?)__)/gm)]
  const last = headings.at(-1)
  const title = last ? last[1] ?? last[2] ?? last[3] : /^(.*?[.!?])(?:\s|$)/s.exec(text.trim())?.[1] ?? (live ? "" : text.split("\n")[0] ?? "")
  return brief((title ?? "").replace(/\[([^\]]+)\]\([^)]*\)/g, "$1").replace(/[*_`#]/g, "").replace(/\s+/g, " ").trim())
}

export function Thinking({ item }: { item: MessageItem }) {
  const live = useStreaming(item.key)
  const [expanded, setExpanded] = useState(false)
  const since = useRef(Date.now())
  const title = thinkingTitle(item.text, live)
  const window = useFollowingWindow(item.text.slice(-THINKING_CHARS), live)
  useEffect(() => {
    if (!live) setExpanded(false)
  }, [live])
  return (
    <section
      className="rounded-md border-l-2 pl-3 text-xs text-muted-foreground"
      data-testid="thought"
      data-cite={CITE_THINKING}
    >
      <div className="flex items-center gap-2" data-streaming={live || undefined}>
        {live && <span className="thought-activity size-1.5 shrink-0 rounded-full bg-current" aria-hidden />}
        <Button
          variant="ghost"
          size="sm"
          className="min-w-0 px-0 text-left"
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
        >
          <span aria-hidden>{expanded ? "▾" : "▸"}</span>
          <span className="truncate">{live ? title ? `Thinking about ${title}` : "Thinking" : title ? `Thought about ${title}` : "Thought"}</span>
        </Button>
        {live ? <Clock since={since.current} /> : item.durationMs !== undefined && <span className="shrink-0">· {formatElapsed(item.durationMs)}</span>}
      </div>
      {expanded && (live ? <>
        <pre
          {...window.props}
          role="group"
          aria-label={LIVE_REASONING}
          className="max-h-[10lh] overflow-hidden whitespace-pre-wrap font-sans data-[captured]:overflow-auto data-[captured]:overscroll-contain"
        >{window.shown}</pre>
        <WindowControl paused={window.paused} resume={window.resume} />
      </> : (
        <BoundedText
          text={item.text}
          className="max-h-80 overflow-auto font-sans whitespace-pre-wrap"
        />
      ))}
    </section>
  )
}
