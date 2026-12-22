import type { AvailableCommand } from "@agentclientprotocol/sdk"
import { ClipboardPasteIcon, ListCollapseIcon, SquarePenIcon } from "lucide-react"
import { useLayoutEffect, useMemo, useRef, useState } from "react"
import { toast } from "sonner"

import { BTW_SUGGEST_FEATURE, BTW_SUMMARIZE_FEATURE, BTW_TASKS_FEATURE } from "@/acp/controls"
import { btwCommands, btwLine, sideCommandRefusal, SUMMARIZE_COMMAND } from "@/btw/commands"
import {
  ANSWERING,
  ASK,
  filledAnswers,
  NEW_THREAD,
  NO_SUGGESTION,
  NOTHING_FILLED,
  RESULT_ACTIONS,
  SIDE_DESCRIPTION,
  SIDE_PLACEHOLDER,
  SIDE_QUESTION,
  SIDE_THREAD,
  SUMMARY_ACTIONS,
} from "@/btw/words"
import { BTW_STILL_ANSWERING, btwResult, btwRunning, btwTask, EMPTY_THREAD, SIDE_FAILED, summaryRefusal } from "@/btw/reducer"
import { EMPTY_DRAFT } from "@/composer/draft"
import { expandedText } from "@/composer/pastes"
import { commandSuggestions, complete, triggerAt, type Suggestion } from "@/composer/suggestions"
import { ServicesContext, useBtwTranscript, type ChatServices } from "@/chat/transcript"
import { lastKey } from "@/chat/turns"
import { MessageList } from "#web/chat/message-list"
import { cn } from "#web/lib/utils"
import { SidePanel, SidePanelFooter } from "#web/components/side-panel"
import { Button } from "#web/components/ui/button"
import { ComposerFrame, ComposerInput, ComposerStop, ComposerSubmit } from "#web/composer/frame"
import { Highlights, useChipField, useLocalDraft, withChips } from "#web/composer/chip-field"
import { SuggestionPopup, useSuggestionKeys } from "#web/composer/suggestion-popup"
import { useClickOutside } from "#web/hooks/use-click-outside"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"
import { PrefillMeter } from "#web/status/prefill"
import { chatOpenFor, sessionFeatures, useApp } from "@/store"
import { btwAboutOpen, btwOrigin } from "@/store/btw"

const NO_COMMANDS: AvailableCommand[] = []
const CHAT = '[data-testid="chat"]'
const COMPOSER = '[data-testid="prompt"]'
const SUMMARIZE_LINE = `/${SUMMARIZE_COMMAND.name}`
/** Rows keep clear of the turn rail where the list shows it. */
const CLEAR_OF_TURNS = "lg:[&_.timeline-row]:pr-8!"
/** A sheet holding a thread takes its full height, since the list in it sizes to the sheet. */
const FILLED_SHEET = "[&.bottom-sheet]:h-[calc(0.85*var(--viewport-height,100dvh))]"
export const ASK_ABOUT_FORM = "Ask about the question waiting for you"

/** A drawer beside the conversation, a sheet over the bottom on a phone. It
 * leaves the conversation readable, so a turn can be watched while it answers,
 * and a click outside closes it. The thread stays in the store. */
export default function BtwPanel({ sessionId }: { sessionId: string }) {
  const open = useApp((state) => state.btwOpen === sessionId)
  const about = useApp((state) => btwAboutOpen(state, sessionId))
  const origin = useApp((state) => btwOrigin(state, sessionId))
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const thread = useApp((state) => state.btwThreads[sessionId] ?? EMPTY_THREAD)
  const askBtw = useApp((state) => state.askBtw)
  const stopBtw = useApp((state) => state.stopBtw)
  const takeBtwResult = useApp((state) => state.takeBtwResult)
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const native = features.includes(BTW_TASKS_FEATURE)
  const listed = useApp((state) => state.commands[sessionId] ?? NO_COMMANDS)
  const commands = useMemo(() => btwCommands(features, listed), [features, listed])
  const newThreads = commands.some((command) => command.name === "new")
  const outputPage = useApp((state) => state.outputPage)
  const showDecisions = useApp((state) => state.sessionControls[sessionId]?.showDecisions ?? true)
  const services = useMemo<ChatServices>(() => ({
    sessionId,
    rootSessionId: sessionId,
    sideThread: true,
    showDecisions,
    outputPage: (id, handle, offset) => outputPage(sessionId, id, handle, offset)
  }), [outputPage, sessionId, showDecisions])
  const transcript = useBtwTranscript(sessionId)
  const scope = `${sessionId}:btw`
  const receiveBtw = useApp((state) => state.receiveBtw)
  const ready = useApp(
    (state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready"
  )
  const [draft, current, setDraft] = useLocalDraft()
  const [cursor, setCursor] = useState(0)
  const [dismissed, setDismissed] = useState(false)
  const token = !about && !dismissed ? triggerAt(draft.text, cursor) : null
  const trigger = token?.kind === "command" ? token : null
  const suggestions = trigger ? commandSuggestions(commands, trigger.query) : []
  const palette = useSuggestionKeys(trigger, suggestions, choose, () => setDismissed(true))
  const panel = useRef<HTMLElement>(null)
  const input = useRef<HTMLTextAreaElement>(null)
  const backdrop = useRef<HTMLDivElement>(null)
  const chips = useChipField({ scope, field: input, backdrop, draft, current, setDraft })
  const opener = useRef<HTMLElement | null>(null)
  const running = btwRunning(thread)
  const followed = thread.exchanges.at(-1)
  const waiting = followed?.outcome === "pending" && lastKey(followed.answer.turns) === null
  const prefill = thread.exchanges.findLast((exchange) => exchange.outcome === "pending")?.answer.prefill
  const failure = followed?.outcome === "failed" ? followed.error ?? SIDE_FAILED : ""
  const taskId = native ? btwTask(thread) : undefined
  const suggested = features.includes(BTW_SUGGEST_FEATURE) && about?.questions !== undefined
  const summarizes = features.includes(BTW_SUMMARIZE_FEATURE) && (origin !== "question" || suggested)
  const refusal = summaryRefusal(thread, origin, suggested, taskId)
  const footer = useMemo(() => {
    const result = btwResult(thread, origin, about?.requestId)
    if (!result) return undefined
    const form = result.origin === "question"

    function useResult() {
      const composer = panel.current?.closest(CHAT)?.querySelector<HTMLElement>(COMPOSER)
      const filled = takeBtwResult(sessionId)
      if (!form) moveKeyboardTo(composer)
      else {
        if (filled !== null) toast(filled === 0 ? NOTHING_FILLED : filledAnswers(filled))
        if (opener.current?.isConnected) moveKeyboardTo(opener.current)
      }
    }

    return (
      <div className="px-4 pb-3 lg:pr-8" data-copy-skip>
        {form && result.suggestion === null ? (
          <p className="text-xs text-muted-foreground" role="status" data-testid="btw-unmatched">{NO_SUGGESTION}</p>
        ) : (
          <Button type="button" variant="secondary" size="sm" className="pointer-coarse:min-h-11" onClick={useResult} data-testid="btw-use">
            <ClipboardPasteIcon />{form ? RESULT_ACTIONS.question : RESULT_ACTIONS.chat}
          </Button>
        )}
      </div>
    )
  }, [thread, origin, about?.requestId, takeBtwResult, sessionId])

  useLayoutEffect(() => {
    if (!open) return
    if (document.activeElement instanceof HTMLElement) opener.current = document.activeElement
    moveKeyboardTo(input.current)
  }, [open])

  useClickOutside(panel, () => setBtwOpen(null), () => chips.editing)

  if (!open) return null

  function close() {
    setBtwOpen(null)
    if (opener.current?.isConnected) moveKeyboardTo(opener.current)
  }

  function choose(item: Suggestion) {
    if (!trigger) return
    const next = complete(draft.text, trigger, item.insert)
    setDraft({ ...current(), text: next.text })
    setCursor(next.cursor)
    setDismissed(true)
    requestAnimationFrame(() => {
      input.current?.focus()
      input.current?.setSelectionRange(next.cursor, next.cursor)
    })
  }

  function summarize() {
    if (origin !== "question") void askBtw(sessionId, "", taskId, undefined, { summarize: origin })
    else if (about?.questions) void askBtw(sessionId, "", about.taskId, about.context, { suggest: about.questions, requestId: about.requestId })
  }

  function stop() {
    void stopBtw(sessionId).catch((error: unknown) =>
      toast.error(error instanceof Error ? error.message : "Could not stop the side question.")
    )
  }

  function ask() {
    const text = expandedText(current()).text.trim()
    if (!ready || running || !text) return
    const line = about && text !== SUMMARIZE_LINE ? { type: "ask", question: text } as const : btwLine(text, commands, listed)
    if (line.type === "refused") {
      toast.error(sideCommandRefusal(line.name))
      return
    }
    if (line.type === "summarize" && refusal !== null) {
      toast.error(refusal)
      return
    }
    setDraft(EMPTY_DRAFT)
    if (line.type === "summarize") summarize()
    else if (line.type === "new-thread") {
      receiveBtw(sessionId, { type: "new-thread" })
      if (line.question) void askBtw(sessionId, line.question)
    } else if (line.type === "catch-up") void askBtw(sessionId, "", taskId, undefined, { catchUp: line.focus })
    else if (about) void askBtw(sessionId, line.question, about.taskId, about.context)
    else void askBtw(sessionId, line.question, taskId)
  }

  return (
    <SidePanel
      ref={panel}
      data-testid="btw-panel"
      title={SIDE_QUESTION}
      description={SIDE_DESCRIPTION}
      actions={newThreads && (
        <Button type="button" variant="ghost" title={NEW_THREAD} aria-label={NEW_THREAD}
          className="h-11 px-2 @max-[26rem]:size-11" disabled={running || thread.exchanges.length === 0}
          onClick={() => {
            receiveBtw(sessionId, { type: "new-thread" })
            moveKeyboardTo(input.current)
          }}>
          <SquarePenIcon /><span className="@max-[26rem]:sr-only">{NEW_THREAD}</span>
        </Button>
      )}
      closeLabel="Close side question"
      onClose={close}
      className={cn(CLEAR_OF_TURNS, thread.exchanges.length > 0 && FILLED_SHEET)}
    >
      <ServicesContext value={services}>
        <MessageList transcript={transcript} sessionId={sessionId} scope={scope} label={SIDE_THREAD} running={running} footer={footer} />
      </ServicesContext>
      {running && (
        <div className="status-strip" data-testid="btw-strip">
          <div className="status-lane">
            {prefill?.progress ? (
              <span className="status-activity" data-activity="working">
                <span className="status-dot" aria-hidden />
                <PrefillMeter progress={prefill.progress} perSecond={prefill.rate.perSecond} />
              </span>
            ) : waiting && <p role="status">{ANSWERING}</p>}
          </div>
        </div>
      )}
      <p className="sr-only" role="alert">{failure}</p>
      <SidePanelFooter className="relative @container" data-keyboard-surface>
        {trigger && <SuggestionPopup kind="command" {...palette.popup} />}
        <form
          className="composer-form flex flex-col gap-1 border-t"
          onSubmit={(event) => {
            event.preventDefault()
            ask()
          }}
        >
          <ComposerFrame actions={running
            ? <ComposerStop label="Stop" onClick={stop} />
            : <ComposerSubmit label={ASK} disabled={!ready || !draft.text.trim()} />
          }>
            <Highlights ref={backdrop} text={draft.text} tokens={withChips(draft, [])} caret={chips.caret} />
            <ComposerInput
              ref={chips.fieldRef}
              dir="auto"
              value={draft.text}
              onChange={(event) => {
                setDraft({ ...current(), text: event.target.value })
                setCursor(event.target.selectionStart)
                setDismissed(false)
                palette.reset()
              }}
              onKeyDown={(event) => {
                if (event.nativeEvent.isComposing || chips.onKeyDown(event) || palette.onKeyDown(event)) return
                if (event.key === "Enter" && !event.shiftKey) {
                  event.preventDefault()
                  ask()
                }
              }}
              onSelect={(event) => {
                chips.onSelect(event)
                setCursor(event.currentTarget.selectionStart)
              }}
              onPointerDown={chips.onPointerDown}
              onBlur={() => {
                chips.onBlur()
                setDismissed(true)
              }}
              onFocus={() => setDismissed(false)}
              onPaste={chips.onPaste}
              onCopy={chips.onCopy}
              onCut={chips.onCut}
              onScroll={chips.onScroll}
              onCompositionStart={(event) => {
                event.currentTarget.dataset.composing = ""
              }}
              onCompositionEnd={(event) => {
                delete event.currentTarget.dataset.composing
              }}
              placeholder={about === undefined ? SIDE_PLACEHOLDER : ASK_ABOUT_FORM}
              aria-label={SIDE_QUESTION}
              {...palette.field}
              enterKeyHint="send"
              data-testid="btw-input"
            />
            {chips.nodes}
          </ComposerFrame>
          {chips.editor}
          {running && draft.text.trim() && (
            <p className="text-xs text-muted-foreground" role="status" data-testid="btw-busy">
              {BTW_STILL_ANSWERING}
            </p>
          )}
          {summarizes && (
            <Button type="button" variant="ghost" size="sm" className="self-start text-muted-foreground pointer-coarse:min-h-11"
              disabled={!ready || running || refusal !== null} onClick={summarize} data-testid="btw-summarize">
              <ListCollapseIcon />{SUMMARY_ACTIONS[origin]}
            </Button>
          )}
        </form>
      </SidePanelFooter>
    </SidePanel>
  )
}
