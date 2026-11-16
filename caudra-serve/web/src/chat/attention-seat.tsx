import { ChevronLeftIcon, ChevronRightIcon, HandIcon, MessageCircleQuestionIcon } from "lucide-react"
import { useEffect, useRef, useState } from "react"

import { caudraMeta } from "@/acp/meta"
import { AskCard, type Answer } from "@/chat/ask-card"
import { ASKED_BY, askedBy, chosen, firstControl, onAttend } from "@/chat/attention"
import { splitChildSession } from "@/chat/children/session"
import { askerName } from "@/chat/children/standing"
import { OPEN_CONVERSATION } from "@/chat/children/words"
import { toolKey } from "@/chat/draft"
import type { Ask, RequestId, Subagent, Transcript } from "@/chat/types"
import { Button } from "@/components/ui/button"
import "@/chat/attention-seat.css"
import { moveKeyboardTo } from "@/lib/soft-keyboard"

export const SEAT_LABEL = "Waiting for you"
export const APPROVAL_NEEDED = "Approval needed"
export const QUESTION = "Question"
export const PREVIOUS_ASK = "Previous request"
export const NEXT_ASK = "Next request"

export function askPosition(index: number, total: number): string {
  return `${index + 1} of ${total}`
}

/** The subagent whose conversation shows an ask: the child whose session
 * asked it, the one a question names, or the one the call a permission is
 * about names, on the page or in the ask's own copy of the call. A nested
 * child's ask at the call that started it shows in its delegator's. */
function askingChild(ask: Ask, items: Transcript["entities"]): string | null {
  if (ask.childSessionId !== undefined) return splitChildSession(ask.childSessionId)?.subagentId ?? null
  if (ask.kind === "question") return ask.subagentId
  if (ask.kind !== "permission") return null
  const asked = items[toolKey(ask.toolCall.toolCallId)]
  return asked?.type === "tool" ? asked.call.subagentId : caudraMeta(ask.toolCall._meta).subagentId
}

/** Where the ask `requestId` names, or the one about the call `callId`, waits among `asks`, or -1. */
function askAt(asks: readonly Ask[], requestId: RequestId | undefined, callId: string | undefined): number {
  return asks.findIndex((ask) => (callId === undefined ? ask.requestId === requestId : ask.kind === "permission" && ask.toolCall.toolCallId === callId))
}

/** Where every open ask waits above the composer, one at a time with a way
 * to step through the rest. Each ask stays mounted while it is open, so what
 * was typed into one survives stepping away; the composer is never touched.
 * A digit picks a choice only while focus is inside the seat. */
export function AttentionSeat({
  asks,
  subagents,
  items,
  answer,
  openChild,
  shownChild = null,
}: {
  asks: readonly Ask[]
  subagents: readonly Subagent[]
  items: Transcript["entities"]
  answer: Answer
  /** Shows the conversation of the child that asked, where the page can. */
  openChild?: (subagentId: string) => void
  /** The child whose conversation the page shows now, which needs no way to open it. */
  shownChild?: string | null
}) {
  const seat = useRef<HTMLElement>(null)
  const [picked, setPicked] = useState<RequestId | null>(null)
  const index = Math.max(0, asks.findIndex((ask) => ask.requestId === picked))
  useEffect(
    () =>
      onAttend((requestId, callId) => {
        const at = askAt(asks, requestId, callId)
        if (at >= 0) setPicked(asks[at].requestId)
        requestAnimationFrame(() => {
          const shown = seat.current?.querySelector<HTMLElement>("[data-shown=true]")
          if (!shown) return
          shown.scrollIntoView({ block: "nearest" })
          moveKeyboardTo(firstControl(shown))
        })
      }),
    [asks]
  )
  if (asks.length === 0) return null
  const ask = asks[index]
  const child = askingChild(ask, items)
  const asker = askerName(subagents, ask) ?? (child === null ? null : (subagents.find((subagent) => subagent.id === child)?.label ?? null))
  const conversation = child !== null && child !== shownChild && subagents.some((subagent) => subagent.id === child && subagent.childSessionId !== undefined)
  const Icon = ask.kind === "permission" ? HandIcon : MessageCircleQuestionIcon
  const step = (by: number) => setPicked(asks[(index + by + asks.length) % asks.length].requestId)
  return (
    <section
      ref={seat}
      className="attention-seat"
      aria-label={SEAT_LABEL}
      data-testid="attention-seat"
      onKeyDown={(event) => {
        const shown = seat.current?.querySelector<HTMLElement>("[data-shown=true]")
        const choice = shown ? chosen(shown, event) : null
        if (choice === null) return
        event.preventDefault()
        choice.click()
      }}
    >
      <header className="attention-head">
        <Icon aria-hidden />
        <span className="attention-state font-medium">{ask.kind === "permission" ? APPROVAL_NEEDED : QUESTION}</span>
        {asker !== null && (
          <span className="attention-asker" title={askedBy(asker)}>
            <span className="attention-asker-by">{ASKED_BY} </span>
            <span className="attention-asker-name">{asker}</span>
          </span>
        )}
        {conversation && openChild && (
          <Button type="button" variant="link" size="xs" className="attention-open pointer-coarse:min-h-11" onClick={() => openChild(child!)}>
            {OPEN_CONVERSATION}
          </Button>
        )}
        {asks.length > 1 && (
          <span className="attention-steps">
            <Button type="button" variant="ghost" size="icon-xs" className="pointer-coarse:size-11" aria-label={PREVIOUS_ASK} onClick={() => step(-1)}>
              <ChevronLeftIcon />
            </Button>
            <span data-testid="ask-position">{askPosition(index, asks.length)}</span>
            <Button type="button" variant="ghost" size="icon-xs" className="pointer-coarse:size-11" aria-label={NEXT_ASK} onClick={() => step(1)}>
              <ChevronRightIcon />
            </Button>
          </span>
        )}
      </header>
      {asks.map((each, at) => (
        <div key={String(each.requestId)} hidden={at !== index} data-shown={at === index}>
          <AskCard ask={each} answer={answer} />
        </div>
      ))}
    </section>
  )
}
