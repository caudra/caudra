import { useEffect, useRef, useState } from "react"

import { CITE_THINKING } from "@/chat/cite-source"
import type { MessageItem } from "@/chat/types"
import { BoundedText } from "@/chat/show-more"
import { Button } from "@/components/ui/button"

const THINKING_LINES = 8
const THINKING_CHARS = 4096

export function Thinking({ item }: { item: MessageItem }) {
  const [expanded, setExpanded] = useState(false)
  const window = useRef<HTMLPreElement>(null)
  const lines = item.text.slice(-THINKING_CHARS).split("\n")
  const hidden = Math.max(0, lines.length - THINKING_LINES)
  useEffect(() => {
    if (window.current && !expanded) window.current.scrollTop = window.current.scrollHeight
  }, [item.text, expanded])
  return (
    <section
      className="rounded-md border-l-2 pl-3 text-xs text-muted-foreground"
      data-testid="thought"
      data-cite={CITE_THINKING}
    >
      <div className="flex items-center gap-2">
        <Button
          variant="ghost"
          size="sm"
          className="px-0"
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
        >
          Reasoning
        </Button>
        {item.durationMs !== undefined && <span>{(item.durationMs / 1000).toFixed(1)}s</span>}
        {!expanded && hidden > 0 && <span>{hidden} earlier lines</span>}
        {!expanded && item.text.length > THINKING_CHARS && <span>Earlier reasoning hidden</span>}
      </div>
      {expanded ? (
        <BoundedText
          text={item.text}
          className="max-h-80 overflow-auto font-sans whitespace-pre-wrap"
        />
      ) : (
        <pre ref={window} className="max-h-24 overflow-hidden font-sans whitespace-pre-wrap">
          {lines.slice(-THINKING_LINES).join("\n")}
        </pre>
      )}
    </section>
  )
}
