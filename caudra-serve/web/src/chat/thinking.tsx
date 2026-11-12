import { useContext, useEffect, useLayoutEffect, useRef, useState } from "react"

import { CITE_THINKING } from "@/chat/cite-source"
import type { MessageItem } from "@/chat/types"
import { BoundedText } from "@/chat/show-more"
import { Button } from "@/components/ui/button"
import { Clock } from "@/chat/clock-leaf"
import { formatElapsed } from "@/chat/clock"
import { FollowOutput } from "@/chat/follow-output"
import { useStreaming } from "@/chat/streaming"
import { brief } from "@/chat/budget"
import "@/chat/streaming.css"

const THINKING_CHARS = 4096
const AT_END_PX = 2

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
  const [active, setActive] = useState(false)
  const [paused, setPaused] = useState<string | null>(null)
  const since = useRef(Date.now())
  const window = useRef<HTMLPreElement>(null)
  const follow = useContext(FollowOutput)
  const title = thinkingTitle(item.text, live)
  const tail = item.text.slice(-THINKING_CHARS)
  useLayoutEffect(() => {
    if (window.current && live && paused === null) window.current.scrollTop = window.current.scrollHeight
    follow()
  }, [tail, expanded, live, paused, follow])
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
          ref={window}
          tabIndex={0}
          aria-label="Live reasoning"
          className={`max-h-48 whitespace-pre-wrap font-sans ${active ? "overflow-auto overscroll-contain" : "overflow-hidden"}`}
          onPointerDown={() => setActive(true)}
          onFocus={() => setActive(true)}
          onBlur={() => setActive(false)}
          onWheel={(event) => {
            if (!active) return
            event.stopPropagation()
            if (event.deltaY < 0) setPaused(paused ?? tail)
          }}
          onScroll={(event) => {
            const node = event.currentTarget
            if (active && node.scrollHeight - node.scrollTop - node.clientHeight > AT_END_PX) setPaused(paused ?? tail)
          }}
        >{paused ?? tail}</pre>
        {paused !== null && <Button variant="ghost" size="sm" onClick={() => setPaused(null)}>Resume reasoning</Button>}
      </> : (
        <BoundedText
          text={item.text}
          className="max-h-80 overflow-auto font-sans whitespace-pre-wrap"
        />
      ))}
    </section>
  )
}
