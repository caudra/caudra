import { memo, useCallback, useEffect, useRef } from "react"

import { FollowOutput } from "@/chat/follow"
import { Markdown } from "@/chat/markdown"
import { BoundedText, ToolCard } from "@/chat/tool-card"
import type { ChatItem } from "@/chat/types"

const NEAR_BOTTOM_PX = 80

const Item = memo(function Item({ item }: { item: ChatItem }) {
  switch (item.type) {
    case "tool":
      return <ToolCard item={item} />
    case "notice":
      return (
        <p className="text-center text-xs text-muted-foreground" data-testid="notice">
          {item.text}
        </p>
      )
    case "message":
      if (item.role === "thought") {
        return (
          <details className="text-sm text-muted-foreground" data-testid="thought">
            <summary className="cursor-pointer select-none">Reasoning</summary>
            <BoundedText text={item.text} className="mt-1 font-sans whitespace-pre-wrap" />
          </details>
        )
      }
      return item.role === "user" ? (
        <div
          className="ml-auto max-w-[85%] rounded-lg bg-primary px-3 py-2 text-sm whitespace-pre-wrap text-primary-foreground"
          data-testid="user-message"
        >
          {item.text}
        </div>
      ) : (
        <div className="text-sm leading-6" data-testid="agent-message">
          <Markdown text={item.text} />
        </div>
      )
  }
})

/** The transcript, following new output while the reader is at the end. */
export function MessageList({ items }: { items: ChatItem[] }) {
  const scroller = useRef<HTMLDivElement>(null)
  const following = useRef(true)
  const follow = useCallback(() => {
    const element = scroller.current
    if (element && following.current) {
      element.scrollTop = element.scrollHeight
    }
  }, [])
  useEffect(follow, [follow, items])
  return (
    <FollowOutput value={follow}>
      <div
        ref={scroller}
        className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto px-4 py-4"
        data-testid="message-list"
        onScroll={(event) => {
          const element = event.currentTarget
          following.current =
            element.scrollHeight - element.scrollTop - element.clientHeight < NEAR_BOTTOM_PX
        }}
      >
        {items.map((item) => (
          <Item key={item.key} item={item} />
        ))}
      </div>
    </FollowOutput>
  )
}
