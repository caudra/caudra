import { ChevronDownIcon, ChevronLeftIcon, ChevronRightIcon, ChevronUpIcon, HandIcon, MessageCircleQuestionIcon } from "lucide-react"
import { useEffect, useEffectEvent, useId, useMemo, useRef, useState } from "react"

import { caudraMeta } from "@/acp/meta"
import type { AskSeat } from "#web/chat/ask-actions"
import { AskCard } from "#web/chat/ask-card"
import {
  APPROVAL_NEEDED,
  askPosition,
  asideText,
  DEFERRED_QUESTION,
  FOLD_ASK,
  NEXT_ASK,
  PREVIOUS_ASK,
  QUESTION,
  SEAT_LABEL,
  SHOW_ASIDE,
  UNFOLD_ASK,
} from "@/chat/ask-words"
import { actionButton, askAction, ASKED_BY, askedBy, chosen, firstControl, onAttend, type AskAction } from "#web/chat/attention"
import { askingChild } from "@/chat/children/session"
import { askerName } from "@/chat/children/standing"
import { OPEN_CONVERSATION } from "@/chat/children/words"
import { toolKey } from "@/chat/draft"
import { askDraftKey, askSummary, isDeferred } from "@/chat/question"
import type { Ask, RequestId, Subagent, Transcript } from "@/chat/types"
import { Button } from "#web/components/ui/button"
import type { Answer } from "@/headless/asks"
import "#web/chat/attention-seat.css"
import { keyContext } from "#web/lib/keybindings"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"
import { useApp } from "@/store"
import { onMac } from "#web/terminal/clipboard"

const MAC = onMac()

/** The subagent whose conversation shows an ask: the child whose session
 * asked it, the one a question names, or the one the call a permission is
 * about names, on the page or in the ask's own copy of the call. A nested
 * child's ask at the call that started it shows in its delegator's. */
function conversationOf(ask: Ask, items: Transcript["entities"]): string | null {
  if (ask.kind !== "permission" || ask.childSessionId !== undefined) return askingChild(ask)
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
  sessionId,
  asks: open,
  subagents,
  items,
  answer,
  openChild,
  shownChild = null,
}: {
  sessionId: string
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
  const drafts = useApp((state) => state.askDrafts[sessionId])
  const editAsk = useApp((state) => state.editAsk)
  const active = useApp((state) => state.activeSessionId === sessionId)
  const aside = (ask: Ask) => drafts?.[askDraftKey(ask)]?.aside === true
  const asks = useMemo(() => open.filter((ask) => drafts?.[askDraftKey(ask)]?.aside !== true), [open, drafts])
  const waiting = open.length - asks.length
  const setAside = (ask: Ask, on: boolean) => editAsk(sessionId, askDraftKey(ask), { aside: on })
  const folded = (ask: Ask) => drafts?.[askDraftKey(ask)]?.folded === true
  const setFolded = (ask: Ask, on: boolean) => editAsk(sessionId, askDraftKey(ask), { folded: on })
  const cards = useId()
  const showAside = () => open.filter(aside).forEach((each) => setAside(each, false))
  const deferred = open.filter(isDeferred)
  const index = Math.max(0, asks.findIndex((ask) => ask.requestId === picked))
  const ask = asks[index] as Ask | undefined
  const following = ask === undefined ? -1 : deferred.indexOf(ask)
  const next = following < 0 || deferred.length < 2 ? null : () => {
    const target = deferred[(following + 1) % deferred.length]
    if (aside(target)) setAside(target, false)
    setPicked(target.requestId)
  }
  const askSeat: AskSeat = { sessionId, next, putAside: () => deferred.forEach((each) => setAside(each, true)) }
  const press = (action: AskAction | null): boolean => {
    const shown = seat.current?.querySelector<HTMLElement>("[data-shown=true]")
    const button = shown && action !== null ? actionButton(shown, action) : null
    button?.click()
    return button != null
  }
  const pressed = useEffectEvent(press)
  useEffect(
    () =>
      onAttend((requestId, callId) => {
        const at = askAt(open, requestId, callId)
        if (at >= 0) {
          if (aside(open[at])) setAside(open[at], false)
          if (folded(open[at])) setFolded(open[at], false)
          setPicked(open[at].requestId)
        }
        requestAnimationFrame(() => {
          const shown = seat.current?.querySelector<HTMLElement>("[data-shown=true]")
          if (!shown) return
          shown.scrollIntoView({ block: "nearest" })
          moveKeyboardTo(firstControl(shown))
        })
      }),
    [open, drafts]
  )
  useEffect(() => {
    if (!active || ask === undefined) return
    const handle = (event: KeyboardEvent) => {
      if (event.defaultPrevented || seat.current?.contains(event.target as Node)) return
      const context = keyContext(event.target, true)
      if (context.terminal || context.dialog) return
      if (pressed(askAction(event, false, MAC))) event.preventDefault()
    }
    window.addEventListener("keydown", handle)
    return () => window.removeEventListener("keydown", handle)
  }, [active, ask?.requestId])
  if (ask === undefined) return waiting === 0 ? null : <Waiting count={waiting} show={showAside} />
  const child = conversationOf(ask, items)
  const asker = askerName(subagents, ask) ?? (child === null ? null : (subagents.find((subagent) => subagent.id === child)?.label ?? null))
  const conversation = child !== null && child !== shownChild && subagents.some((subagent) => subagent.id === child && subagent.childSessionId !== undefined)
  const Icon = ask.kind === "permission" ? HandIcon : MessageCircleQuestionIcon
  const step = (by: number) => setPicked(asks[(index + by + asks.length) % asks.length].requestId)
  const shut = folded(ask)
  const summary = shut ? askSummary(ask) : null
  return (
    <section
      ref={seat}
      className="attention-seat"
      aria-label={SEAT_LABEL}
      data-testid="attention-seat"
      onKeyDown={(event) => {
        const shown = seat.current?.querySelector<HTMLElement>("[data-shown=true]")
        if (press(askAction(event.nativeEvent, shown?.contains(event.target as Node) ?? false, MAC))) {
          event.preventDefault()
          return
        }
        const choice = shown && !shut ? chosen(shown, event) : null
        if (choice === null) return
        event.preventDefault()
        choice.click()
      }}
    >
      <header className="attention-head">
        <button
          type="button"
          className="attention-fold rounded-md text-left hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11"
          aria-label={shut ? UNFOLD_ASK : FOLD_ASK}
          aria-expanded={!shut}
          aria-controls={`${cards}-${index}`}
          onClick={() => setFolded(ask, !shut)}
          data-testid="ask-fold"
        >
          <Icon aria-hidden />
          <span className="attention-state font-medium">{ask.kind === "permission" ? APPROVAL_NEEDED : isDeferred(ask) ? DEFERRED_QUESTION : QUESTION}</span>
          {asker !== null && (
            <span className="attention-asker" title={askedBy(asker)}>
              <span className="attention-asker-by">{ASKED_BY} </span>
              <span className="attention-asker-name">{asker}</span>
            </span>
          )}
          {summary !== null && <span className="attention-summary" title={summary}>{summary}</span>}
          {shut ? <ChevronUpIcon /> : <ChevronDownIcon />}
        </button>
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
        <div key={String(each.requestId)} id={`${cards}-${at}`} className="rounded-xl" hidden={at !== index || folded(each)} data-shown={at === index}>
          <AskCard ask={each} answer={answer} seat={askSeat} />
        </div>
      ))}
      {waiting > 0 && <Waiting count={waiting} show={showAside} />}
    </section>
  )
}

/** The questions put aside, which wait off the seat until shown. */
function Waiting({ count, show }: { count: number; show: () => void }) {
  return (
    <p className="flex items-center gap-2 text-xs text-muted-foreground" role="status" data-testid="asks-aside">
      {asideText(count)}
      <Button type="button" variant="link" size="xs" className="pointer-coarse:min-h-11" onClick={show}>
        {SHOW_ASIDE}
      </Button>
    </p>
  )
}
