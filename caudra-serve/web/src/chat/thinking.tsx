import { BrainIcon, ChevronRightIcon } from "lucide-react"
import { useEffect, useRef, useState } from "react"

import { CITE_THINKING } from "#web/chat/cite-source"
import type { MessageItem } from "@/chat/types"
import { Clock } from "#web/chat/clock-leaf"
import { brief } from "@/chat/budget"
import { formatElapsed } from "@/chat/clock"
import { FollowOutput } from "#web/chat/follow-output"
import { useFollowingWindow } from "#web/chat/following-window"
import { Markdown } from "#web/chat/markdown"
import { markdownTail } from "@/chat/markdown-blocks"
import { messageDetails } from "#web/chat/message-details"
import { useRowDetailsKey } from "#web/chat/row-details"
import { ChatRowMenu } from "#web/chat/row-menu"
import { THOUGHT_TITLE } from "#web/chat/selection-markdown"
import { keepFoldInSight, STICKY_HEADER, STICKY_SCOPE } from "#web/chat/sticky"
import { useStreaming } from "@/chat/streaming"
import { liveReasoningSummary, reasoningSummary, thoughtHeader } from "@/chat/reasoning-summary"
import { WindowControl } from "#web/chat/tools/window"
import "#web/chat/streaming.css"
import "#web/chat/thinking.css"
import "#web/chat/tools/tools.css"

const THINKING_CHARS = 4096
export const LIVE_REASONING = "Live reasoning"

/** A quiet line in the tool rows' columns: chevron, the live dot where a
 * call's state sits, an icon, then the title and its time where a call's
 * verb starts. It opens to the reasoning, drawn as Markdown as a reply is,
 * and while live to its newest blocks; a settled thought that is only
 * its title opens to nothing, so it draws no toggle. Its ⋮ names the model,
 * the thinking level and, once it has ended, how long it took. Outside the
 * timeline the ⋮ ends the line. */
export function Thinking({ item }: { item: MessageItem }) {
  const live = useStreaming(item.key)
  const [expanded, setExpanded] = useState(false)
  const since = useRef(Date.now())
  const { title, body } = live ? liveReasoningSummary(item.text) : reasoningSummary(item.text)
  const window = useFollowingWindow(live && expanded ? markdownTail(body, THINKING_CHARS) : "", live)
  const header = thoughtHeader(title, live)
  const details = messageDetails(item, live ? undefined : item.durationMs)
  const detailsKey = useRowDetailsKey(details, true)
  useEffect(() => {
    if (!live) setExpanded(false)
  }, [live])
  const foldable = live || body !== ""
  const time = live ? <Clock since={since.current} /> : item.durationMs !== undefined && formatElapsed(item.durationMs)
  const line = (
    <>
      {foldable ? <ChevronRightIcon className="tool-chevron" aria-hidden /> : <span className="tool-chevron" />}
      <span className="thought-state" data-streaming={live || undefined}>
        {live && <span className="thought-activity" aria-hidden />}
      </span>
      <BrainIcon className="tool-icon" aria-hidden />
      <span className="thought-title">{header}</span>
      {time && <span className="thought-time">· {time}</span>}
    </>
  )
  return (
    <section className={`thought ${STICKY_SCOPE}`} data-testid="thought" data-cite={CITE_THINKING} {...{ [THOUGHT_TITLE]: title === null ? undefined : brief(title) }} {...detailsKey.row}>
      <div className={`thought-header ${STICKY_HEADER}`}>
        {foldable ? (
          <button
            type="button"
            className="thought-line"
            aria-expanded={expanded}
            onClick={(event) => {
              if (expanded) keepFoldInSight(event.currentTarget)
              setExpanded(!expanded)
            }}
          >
            {line}
          </button>
        ) : (
          <div className="thought-line">{line}</div>
        )}
        <ChatRowMenu rowKey={item.key} {...details} label={header} placement="gutter" {...detailsKey.control} />
      </div>
      {expanded && body !== "" && (
        <div className="thought-body">
          {live ? (
            <>
              <div
                {...window.props}
                role="group"
                aria-label={LIVE_REASONING}
                className="max-h-[10lh] overflow-hidden data-[captured]:overflow-auto data-[captured]:overscroll-contain"
              >
                <FollowOutput value={window.follow}>
                  <Markdown text={window.shown} streaming={!window.paused} />
                </FollowOutput>
              </div>
              <WindowControl paused={window.paused} resume={window.resume} />
            </>
          ) : (
            <Markdown text={body} className="max-h-80 overflow-auto" />
          )}
        </div>
      )}
    </section>
  )
}
