import type { AvailableCommand } from "@agentclientprotocol/sdk"
import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react"
import { toast } from "sonner"

import { BTW_TASKS_FEATURE } from "@/acp/controls"
import { btwCommands, btwLine, sideCommandRefusal } from "@/btw/commands"
import { aboutTask, ANSWERING, ASK, askedFrom, NEW_THREAD, SIDE_DESCRIPTION, SIDE_PLACEHOLDER, SIDE_QUESTION } from "@/btw/words"
import {
  BTW_STILL_ANSWERING,
  btwRunning,
  EMPTY_THREAD,
  UNSEEN_QUESTION,
  type BtwExchange
} from "@/btw/reducer"
import { EMPTY_DRAFT } from "@/composer/draft"
import { expandedText } from "@/composer/pastes"
import { commandSuggestions, complete, triggerAt, type Suggestion } from "@/composer/suggestions"
import { ServicesContext, TranscriptContext, useAsideTranscript, useRows, type ChatServices } from "@/chat/transcript"
import { TimelineItem } from "#web/chat/timeline-row"
import { SidePanel, SidePanelBody, SidePanelFooter } from "#web/components/side-panel"
import { Button } from "#web/components/ui/button"
import { Textarea } from "#web/components/ui/textarea"
import { Highlights, useChipField, useLocalDraft, withChips } from "#web/composer/chip-field"
import { SuggestionPopup, useSuggestionKeys } from "#web/composer/suggestion-popup"
import { useClickOutside } from "#web/hooks/use-click-outside"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"
import { chatOpenFor, sessionFeatures, useApp } from "@/store"
import { btwAboutOpen } from "@/store/btw"

const NEAR_END_PX = 80
const NO_COMMANDS: AvailableCommand[] = []
export const ASK_ABOUT_FORM = "Ask about the question waiting for you"

type ExchangeProps = Pick<BtwExchange, "question" | "from" | "taskId" | "clarifying" | "outcome"> & {
  sessionId: string; exchangeKey: string; newThread: boolean
}

const Exchange = memo(function Exchange({ sessionId, exchangeKey, question, from, taskId, clarifying, outcome, newThread }: ExchangeProps) {
  const source = useAsideTranscript(sessionId, exchangeKey)
  const rows = useRows(source)
  return (
    <article
      className="flex min-w-0 flex-col gap-2 text-sm leading-6"
      data-testid="btw-exchange"
      data-outcome={outcome}
    >
      {newThread && (
        <p
          className="flex items-center gap-2 text-xs text-muted-foreground before:h-px before:flex-1 before:bg-border after:h-px after:flex-1 after:bg-border"
          data-testid="btw-thread-break"
        >
          {NEW_THREAD}
        </p>
      )}
      <p className="ml-auto w-fit max-w-[90%] rounded-lg bg-muted px-3 py-2 whitespace-pre-wrap">
        {question ?? <span className="text-muted-foreground">{UNSEEN_QUESTION}</span>}
      </p>
      {from !== undefined && (
        <p className="ml-auto text-xs text-muted-foreground" data-testid="btw-from">
          {askedFrom(from)}
        </p>
      )}
      {clarifying && (
        <p className="ml-auto text-xs text-muted-foreground" data-testid="btw-clarifying">
          About the open question form
        </p>
      )}
      {taskId !== undefined && (
        <p className="ml-auto text-xs text-muted-foreground" data-testid="btw-task">
          {aboutTask(taskId)}
        </p>
      )}
      <TranscriptContext value={source}>
        {rows.map((row) => (
          <div key={row.key} className="min-w-0 max-w-full overflow-x-auto" role={row.kind === "notice" && outcome === "failed" ? "alert" : undefined}>
            <TimelineItem row={row} />
          </div>
        ))}
      </TranscriptContext>
      {outcome === "pending" && rows.length === 0 && (
        <p className="text-xs text-muted-foreground" role="status">
          {ANSWERING}
        </p>
      )}
    </article>
  )
})

/** A drawer beside the conversation, a sheet over the bottom on a phone. It
 * leaves the conversation readable, so a turn can be watched while it answers,
 * and a click outside closes it. The thread stays in the store. */
export default function BtwPanel({ sessionId }: { sessionId: string }) {
  const open = useApp((state) => state.btwOpen === sessionId)
  const about = useApp((state) => btwAboutOpen(state, sessionId))
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const thread = useApp((state) => state.btwThreads[sessionId] ?? EMPTY_THREAD)
  const askBtw = useApp((state) => state.askBtw)
  const stopBtw = useApp((state) => state.stopBtw)
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const native = features.includes(BTW_TASKS_FEATURE)
  const listed = useApp((state) => state.commands[sessionId] ?? NO_COMMANDS)
  const commands = useMemo(() => btwCommands(features, listed), [features, listed])
  const newThreads = commands.some((command) => command.name === "new")
  const outputPage = useApp((state) => state.outputPage)
  const showDecisions = useApp((state) => state.sessionControls[sessionId]?.showDecisions ?? true)
  const services = useMemo<ChatServices>(() => ({
    showDecisions,
    outputPage: (id, handle, offset) => outputPage(sessionId, id, handle, offset)
  }), [outputPage, sessionId, showDecisions])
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
  const log = useRef<HTMLDivElement>(null)
  const input = useRef<HTMLTextAreaElement>(null)
  const backdrop = useRef<HTMLDivElement>(null)
  const chips = useChipField({ scope: `${sessionId}:btw`, field: input, backdrop, draft, current, setDraft })
  const opener = useRef<HTMLElement | null>(null)
  const following = useRef(true)
  const running = btwRunning(thread)
  const followed = thread.exchanges.at(-1)

  useLayoutEffect(() => {
    if (!open) return
    if (document.activeElement instanceof HTMLElement) opener.current = document.activeElement
    moveKeyboardTo(input.current)
  }, [open])

  useEffect(() => {
    if (following.current && log.current) log.current.scrollTop = log.current.scrollHeight
  }, [thread, open])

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

  function ask() {
    const text = expandedText(current()).text.trim()
    if (!ready || running || !text) return
    const line = about ? { type: "ask", question: text } as const : btwLine(text, commands, listed)
    if (line.type === "refused") {
      toast.error(sideCommandRefusal(line.name))
      return
    }
    setDraft(EMPTY_DRAFT)
    following.current = true
    const taskId = native ? followed?.taskId : undefined
    if (line.type === "new-thread") {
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
      closeLabel="Close side question"
      onClose={close}
    >
      <SidePanelBody
        ref={log}
        className="flex flex-col gap-4 px-4"
        role="log"
        aria-label="Side questions"
        onScroll={(event) => {
          const { scrollTop, scrollHeight, clientHeight } = event.currentTarget
          following.current = scrollHeight - scrollTop - clientHeight < NEAR_END_PX
        }}
      >
        <ServicesContext value={services}>{thread.exchanges.map((exchange, index) => {
          const before = thread.exchanges[index - 1]?.threadId
          return (
            <Exchange
              key={exchange.key}
              sessionId={sessionId}
              exchangeKey={exchange.key}
              question={exchange.question}
              from={exchange.from}
              taskId={exchange.taskId}
              clarifying={exchange.clarifying}
              outcome={exchange.outcome}
              newThread={
                before !== undefined && exchange.threadId !== undefined && before !== exchange.threadId
              }
            />
          )
        })}</ServicesContext>
      </SidePanelBody>
      <SidePanelFooter className="relative @container">
        {trigger && <SuggestionPopup kind="command" {...palette.popup} />}
        <form
          className="flex flex-col gap-2 border-t p-4"
          onSubmit={(event) => {
            event.preventDefault()
            ask()
          }}
        >
          <div className="composer-field rounded-lg border border-input">
            <Highlights ref={backdrop} text={draft.text} tokens={withChips(draft, [])} caret={chips.caret} />
            <Textarea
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
              className="composer-input border-0 bg-transparent p-1 shadow-none"
              data-testid="btw-input"
            />
            {chips.nodes}
          </div>
          {chips.editor}
          {running && draft.text.trim() && (
            <p className="text-xs text-muted-foreground" role="status" data-testid="btw-busy">
              {BTW_STILL_ANSWERING}
            </p>
          )}
          <div className="flex flex-wrap justify-end gap-2">
            {newThreads && (
              <Button
                type="button"
                variant="ghost"
                className="min-h-11"
                disabled={running || thread.exchanges.length === 0}
                onClick={() => receiveBtw(sessionId, { type: "new-thread" })}
              >
                {NEW_THREAD}
              </Button>
            )}
            {running && (
              <Button
                type="button"
                variant="outline"
                className="min-h-11"
                data-keeps-keyboard
                onClick={() =>
                  void stopBtw(sessionId).catch((error: unknown) =>
                    toast.error(
                      error instanceof Error ? error.message : "Could not stop the side question."
                    )
                  )
                }
              >
                Stop
              </Button>
            )}
            <Button
              type="submit"
              className="min-h-11"
              data-keeps-keyboard
              disabled={!ready || running || !draft.text.trim()}
            >
              {ASK}
            </Button>
          </div>
        </form>
      </SidePanelFooter>
    </SidePanel>
  )
}
