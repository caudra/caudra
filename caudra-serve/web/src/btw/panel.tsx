import { useEffect, useLayoutEffect, useRef } from "react"
import { toast } from "sonner"

import { BTW_NEW_THREAD_FEATURE, BTW_TASKS_FEATURE } from "@/acp/controls"
import {
  BTW_STILL_ANSWERING,
  BTW_STOPPED,
  btwRunning,
  EMPTY_THREAD,
  UNSEEN_QUESTION,
  type BtwExchange,
  type BtwStep
} from "@/btw/reducer"
import { EMPTY_DRAFT } from "@/composer/draft"
import { expandedText } from "@/composer/pastes"
import { Markdown } from "#web/chat/markdown"
import { Thinking } from "#web/chat/thinking"
import { SidePanel, SidePanelBody, SidePanelFooter } from "#web/components/side-panel"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Textarea } from "#web/components/ui/textarea"
import { Highlights, useChipField, useLocalDraft, withChips } from "#web/composer/chip-field"
import { useClickOutside } from "#web/hooks/use-click-outside"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"
import { chatOpenFor, sessionFeatures, useApp } from "@/store"
import { btwAboutOpen } from "@/store/btw"

const NEAR_END_PX = 80
export const ASK_ABOUT_FORM = "Ask about the question waiting for you"

function Step({ step, stepKey }: { step: BtwStep; stepKey: string }) {
  if (step.type === "thinking")
    return <Thinking item={{ type: "message", key: stepKey, role: "thought", text: step.text }} />
  if (step.type === "text") return <Markdown text={step.text} />
  return (
    <p
      className="flex min-w-0 items-center gap-2 font-mono text-xs text-muted-foreground"
      data-testid="btw-tool"
    >
      <span className="shrink-0">{step.tool}</span>
      <span className="min-w-0 flex-1 truncate">{step.summary}</span>
      <Badge variant={step.status === "failed" ? "destructive" : "secondary"}>{step.status}</Badge>
    </p>
  )
}

function Exchange({ exchange, newThread }: { exchange: BtwExchange; newThread: boolean }) {
  return (
    <article
      className="flex flex-col gap-2 text-sm leading-6"
      data-testid="btw-exchange"
      data-outcome={exchange.outcome}
    >
      {newThread && (
        <p
          className="flex items-center gap-2 text-xs text-muted-foreground before:h-px before:flex-1 before:bg-border after:h-px after:flex-1 after:bg-border"
          data-testid="btw-thread-break"
        >
          New thread
        </p>
      )}
      <p className="ml-auto w-fit max-w-[90%] rounded-lg bg-muted px-3 py-2 whitespace-pre-wrap">
        {exchange.question ?? <span className="text-muted-foreground">{UNSEEN_QUESTION}</span>}
      </p>
      {exchange.from !== undefined && (
        <p className="ml-auto text-xs text-muted-foreground" data-testid="btw-from">
          Asked from {exchange.from}
        </p>
      )}
      {exchange.clarifying && (
        <p className="ml-auto text-xs text-muted-foreground" data-testid="btw-clarifying">
          About the open question form
        </p>
      )}
      {exchange.taskId !== undefined && (
        <p className="ml-auto text-xs text-muted-foreground" data-testid="btw-task">
          About task {exchange.taskId}
        </p>
      )}
      {exchange.steps.map((step, index) => (
        <Step key={index} step={step} stepKey={`${exchange.key}:${index}`} />
      ))}
      {exchange.outcome === "pending" && exchange.steps.length === 0 && (
        <p className="text-xs text-muted-foreground" role="status">
          Answering…
        </p>
      )}
      {exchange.outcome === "cancelled" && (
        <p className="text-xs text-muted-foreground">{BTW_STOPPED}</p>
      )}
      {exchange.outcome === "failed" && (
        <p className="text-xs text-destructive" role="alert">
          {exchange.error ?? "The side question failed."}
        </p>
      )}
    </article>
  )
}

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
  const native = useApp((state) => sessionFeatures(state, sessionId).includes(BTW_TASKS_FEATURE))
  const newThreads = useApp(
    (state) => !native || sessionFeatures(state, sessionId).includes(BTW_NEW_THREAD_FEATURE)
  )
  const receiveBtw = useApp((state) => state.receiveBtw)
  const ready = useApp(
    (state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready"
  )
  const [draft, current, setDraft] = useLocalDraft()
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

  function ask() {
    const text = expandedText(current()).text.trim()
    if (!ready || running || !text) return
    setDraft(EMPTY_DRAFT)
    following.current = true
    if (about !== undefined) void askBtw(sessionId, text, about.taskId, about.context)
    else void askBtw(sessionId, text, native ? followed?.taskId : undefined)
  }

  return (
    <SidePanel
      ref={panel}
      data-testid="btw-panel"
      title="Side question"
      description="Answered beside the conversation, with read-only tools. It never adds to the conversation."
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
        {thread.exchanges.map((exchange, index) => {
          const before = thread.exchanges[index - 1]?.threadId
          return (
            <Exchange
              key={exchange.key}
              exchange={exchange}
              newThread={
                before !== undefined && exchange.threadId !== undefined && before !== exchange.threadId
              }
            />
          )
        })}
      </SidePanelBody>
      <SidePanelFooter>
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
              onChange={(event) => setDraft({ ...current(), text: event.target.value })}
              onKeyDown={(event) => {
                if (event.nativeEvent.isComposing || chips.onKeyDown(event)) return
                if (event.key === "Enter" && !event.shiftKey) {
                  event.preventDefault()
                  ask()
                }
              }}
              onSelect={chips.onSelect}
              onPointerDown={chips.onPointerDown}
              onBlur={chips.onBlur}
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
              placeholder={about === undefined ? "Ask about this conversation" : ASK_ABOUT_FORM}
              aria-label="Side question"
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
                New thread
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
              Ask
            </Button>
          </div>
        </form>
      </SidePanelFooter>
    </SidePanel>
  )
}
