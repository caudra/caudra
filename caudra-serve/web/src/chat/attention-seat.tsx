import { ChevronLeftIcon, ChevronRightIcon, HandIcon, MessageCircleQuestionIcon } from "lucide-react"
import { useEffect, useRef, useState } from "react"

import { AskCard, type Answer } from "@/chat/ask-card"
import { chosen, firstControl, onAttend } from "@/chat/attention"
import { toolKey } from "@/chat/draft"
import type { Ask, RequestId, Subagent, Transcript } from "@/chat/types"
import { Button } from "@/components/ui/button"
import "@/chat/attention-seat.css"

export const SEAT_LABEL = "Waiting for you"
export const APPROVAL_NEEDED = "Approval needed"
export const QUESTION = "Question"
export const PREVIOUS_ASK = "Previous request"
export const NEXT_ASK = "Next request"

export function askPosition(index: number, total: number): string {
  return `${index + 1} of ${total}`
}

export function askedBy(name: string): string {
  return `Asked by ${name}`
}

/** The subagent behind an ask: named by a question, or by the call a permission is about. */
function askerOf(ask: Ask, subagents: readonly Subagent[], items: Transcript["entities"]): string | null {
  const asked = ask.kind === "permission" ? items[toolKey(ask.toolCall.toolCallId)] : undefined
  const subagentId = ask.kind === "question" ? ask.subagentId : asked?.type === "tool" ? asked.call.subagentId : null
  if (subagentId === null) return null
  return subagents.find((subagent) => subagent.id === subagentId)?.label ?? null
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
}: {
  asks: readonly Ask[]
  subagents: readonly Subagent[]
  items: Transcript["entities"]
  answer: Answer
}) {
  const seat = useRef<HTMLElement>(null)
  const [picked, setPicked] = useState<RequestId | null>(null)
  const index = Math.max(0, asks.findIndex((ask) => ask.requestId === picked))
  useEffect(
    () =>
      onAttend((requestId) => {
        const at = asks.findIndex((ask) => ask.requestId === requestId)
        if (at >= 0) setPicked(asks[at].requestId)
        requestAnimationFrame(() => {
          const shown = seat.current?.querySelector<HTMLElement>("[data-shown=true]")
          if (!shown) return
          shown.scrollIntoView({ block: "nearest" })
          firstControl(shown)?.focus()
        })
      }),
    [asks]
  )
  if (asks.length === 0) return null
  const ask = asks[index]
  const asker = askerOf(ask, subagents, items)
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
        <span className="font-medium">{ask.kind === "permission" ? APPROVAL_NEEDED : QUESTION}</span>
        {asker !== null && <span className="attention-asker">{askedBy(asker)}</span>}
        {asks.length > 1 && (
          <span className="attention-steps">
            <Button type="button" variant="ghost" size="icon-xs" aria-label={PREVIOUS_ASK} onClick={() => step(-1)}>
              <ChevronLeftIcon />
            </Button>
            <span data-testid="ask-position">{askPosition(index, asks.length)}</span>
            <Button type="button" variant="ghost" size="icon-xs" aria-label={NEXT_ASK} onClick={() => step(1)}>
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
