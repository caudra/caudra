import { BrainIcon } from "lucide-react"
import { useContext, useId, useLayoutEffect, useMemo, useRef, useState } from "react"

import { CITE_THINKING } from "#web/chat/cite-source"
import type { MessageItem } from "@/chat/types"
import { Clock } from "#web/chat/clock-leaf"
import { brief } from "@/chat/budget"
import { rowElapsed } from "@/chat/clock"
import { FollowOutput, ReleaseOutput } from "#web/chat/follow-output"
import { useFollowingWindow } from "#web/chat/following-window"
import { Markdown } from "#web/chat/markdown"
import { markdownTail } from "@/chat/markdown-blocks"
import { messageDetails } from "@/chat/message-details"
import { useRowDetailsKey } from "#web/chat/row-details"
import { ChatRowMenu } from "#web/chat/row-menu"
import { COPY_SKIP, THOUGHT_TITLE } from "#web/chat/selection-markdown"
import { keepFoldInSight, STICKY_HEADER, STICKY_SCOPE } from "#web/chat/sticky"
import { useStreaming } from "@/chat/streaming"
import { liveReasoningSummary, MAX_HEADING_CHARS, reasoningSummary, thoughtHeader } from "@/chat/reasoning-summary"
import { WindowControl } from "#web/chat/tools/window"
import "#web/chat/streaming.css"
import "#web/chat/thinking.css"
import "#web/chat/tools/tools.css"

const THINKING_CHARS = 4096
export const LIVE_REASONING = "Live reasoning"
export const SHOW_REASONING = "Show full reasoning"
export const SHOW_LESS = "Show less"

function FinishedThought({ body, tail }: { body: string; tail: string }) {
  const [full, setFull] = useState(false)
  const release = useContext(ReleaseOutput)
  const [clipped, setClipped] = useState(false)
  const id = useId()
  const preview = useRef<HTMLDivElement>(null)
  useLayoutEffect(() => {
    const box = preview.current!
    const content = box.firstElementChild!
    const measure = () => {
      const top = box.getBoundingClientRect().top
      setClipped(content.getBoundingClientRect().top < top)
      for (const control of content.querySelectorAll<HTMLElement>("a, button, [tabindex], summary")) {
        control.inert = control.getBoundingClientRect().top < top
      }
    }
    measure()
    if (full) return
    const observer = new ResizeObserver(measure)
    observer.observe(box)
    observer.observe(content)
    return () => observer.disconnect()
  }, [full, tail])
  return (
    <>
      <div id={id} ref={preview} className={full ? undefined : "thought-preview"} data-clipped={clipped || undefined}>
        <Markdown text={full ? body : tail} paginate={false} />
      </div>
      {(full || clipped || tail !== body) && (
        <button
          type="button"
          className="thought-more"
          aria-expanded={full}
          aria-controls={id}
          {...{ [COPY_SKIP]: true }}
          onClick={(event) => {
            if (full) keepFoldInSight(event.currentTarget)
            else {
              release()
              const scope = event.currentTarget.closest(`.${STICKY_SCOPE}`)
              requestAnimationFrame(() => scope?.scrollIntoView({ block: "start" }))
            }
            setFull(!full)
          }}
        >
          {full ? SHOW_LESS : SHOW_REASONING}
        </button>
      )}
    </>
  )
}

function ThoughtBody({ body, live }: { body: string; live: boolean }) {
  const tail = useMemo(() => markdownTail(body, THINKING_CHARS), [body])
  const window = useFollowingWindow(tail, true)
  if (!live && !window.paused) return <FinishedThought body={body} tail={tail} />
  return (
    <>
      <div
        {...window.props}
        role="group"
        aria-label={live ? LIVE_REASONING : "Paused reasoning"}
        className="max-h-[10lh] overflow-hidden data-[captured]:overflow-auto data-[captured]:overscroll-contain"
      >
        <FollowOutput value={window.follow}>
          <Markdown text={window.shown} streaming={!window.paused} paginate={false} />
        </FollowOutput>
      </div>
      {window.paused && <WindowControl paused resume={window.resume} />}
    </>
  )
}

export function Thinking({ item }: { item: MessageItem }) {
  const live = useStreaming(item.key)
  const [expanded, setExpanded] = useState(true)
  const [mountedAt] = useState(Date.now)
  const progress = live && item.thinkingProgress !== "done" ? item.thinkingProgress : undefined
  const tokens = progress?.estimatedTokens
  const { title, body } = live ? liveReasoningSummary(item.text) : reasoningSummary(item.text)
  const header = thoughtHeader(title, live)
  const details = messageDetails(item, live ? undefined : item.durationMs)
  const detailsKey = useRowDetailsKey(details, true)
  const foldable = body !== ""
  const took = item.durationMs === undefined ? null : rowElapsed(item.durationMs)
  if (!live && item.text === "") return null
  const line = (
    <>
      <span className="thought-state" data-streaming={live || undefined}>
        {live && <span className="thought-activity" aria-hidden />}
      </span>
      <BrainIcon className="tool-icon" aria-hidden />
      <span className="thought-title">{header}</span>
      {live ? <Clock since={progress?.startedAt ?? mountedAt} prefix="· " className="thought-time" /> : took !== null && <span className="thought-time">· {took}</span>}
      {tokens != null && <span className="thought-estimate">· ~{tokens.toLocaleString("en-US")} {tokens === 1 ? "token" : "tokens"}</span>}
    </>
  )
  return (
    <section className={`thought ${STICKY_SCOPE}`} data-testid="thought" data-cite={CITE_THINKING} {...{ [THOUGHT_TITLE]: title === null ? undefined : brief(title, MAX_HEADING_CHARS) }} {...detailsKey.row}>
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
          <ThoughtBody body={body} live={live} />
        </div>
      )}
    </section>
  )
}
