import { memo, useEffect, useLayoutEffect, useRef } from "react"
import ReactMarkdown from "react-markdown"
import remarkGfm from "remark-gfm"
import { CopyIcon, SquareIcon, VenetianMaskIcon, WrenchIcon, XIcon } from "lucide-react"

import type { CenterTab, TabId } from "@/center/model"
import { streamingText } from "@/chat/markdown-blocks"
import { AT_END_PX } from "@/chat/follow"
import { safePreview } from "@/headless/asks"
import { useCloseTabs } from "#web/center/close-tabs"
import { Button } from "#web/components/ui/button"
import { Textarea } from "#web/components/ui/textarea"
import { DISCLOSURE, INCOGNITO, useIncognito, type PrivateChat, type PrivateTurn } from "@/incognito"
import { copy } from "#web/lib/clipboard"
import { baseName } from "@/lib/paths"
import { MachineMark } from "#web/nodes/machine-mark"
import { machineLabel, useApp } from "@/store"

export const FOLLOW_UP = "Ask a follow-up"
export const SEND = "Send"
export const STOP = "Stop"
export const ALLOW_ONCE = "Allow once"
export const DENY = "Deny"
export const COPY_ANSWER = "Copy answer"
export const CLOSE_INCOGNITO = "Close incognito chat"
export const ANSWERING = "Answering…"
const ANSWER = "Answer"
const COPY_SOURCE = "incognito-answer"

const Turn = memo(function Turn({ turn, live }: { turn: PrivateTurn; live: boolean }) {
  return (
    <li className="grid min-w-0 gap-2" data-testid="incognito-turn">
      <p className="justify-self-end rounded-lg bg-muted px-3 py-2 text-sm whitespace-pre-wrap break-words" data-testid="incognito-question">
        {turn.question}
      </p>
      {turn.tools.length > 0 && (
        <ul aria-label="Tools" className="flex flex-wrap gap-1">
          {turn.tools.map((tool, index) => (
            <li key={index} className="flex items-center gap-1 rounded border px-1.5 text-xs text-muted-foreground" data-testid="incognito-tool">
              <WrenchIcon aria-hidden className="size-3" />
              {tool}
            </li>
          ))}
        </ul>
      )}
      {turn.answer !== "" && (
        <div className="grid min-w-0 gap-1">
          <div className="markdown min-w-0 break-words" data-density="compact" data-testid="incognito-answer">
            <ReactMarkdown remarkPlugins={[remarkGfm]} components={{ img: ({ alt }) => <span>{alt}</span>, a: ({ children }) => <span>{children}</span> }}>
              {live ? streamingText(turn.answer) : turn.answer}
            </ReactMarkdown>
          </div>
          {!live && (
            <Button type="button" variant="ghost" size="icon-sm" className="pointer-coarse:size-11" title={COPY_ANSWER} aria-label={COPY_ANSWER} onClick={() => copy(turn.answer, ANSWER, true, COPY_SOURCE)}>
              <CopyIcon aria-hidden />
            </Button>
          )}
        </div>
      )}
      {live && turn.answer === "" && <p className="text-sm text-muted-foreground">{ANSWERING}</p>}
      {turn.error !== undefined && (
        <p className="text-sm text-destructive" data-testid="incognito-error">
          {turn.error}
        </p>
      )}
    </li>
  )
})

function Permissions({ chat }: { chat: PrivateChat }) {
  const decide = useApp((state) => state.incognito.decide)
  return chat.permissions.map((asked) => (
    <section key={asked.id} aria-label={`Permission for ${asked.tool}`} className="grid gap-2 rounded-md border p-3" data-testid="incognito-permission">
      <p className="text-sm font-medium">{asked.tool}</p>
      {asked.detail !== "" && <pre className="max-h-40 overflow-auto rounded bg-muted p-2 text-xs whitespace-pre-wrap break-words">{asked.detail}</pre>}
      <div className="flex gap-2">
        <Button type="button" size="sm" className="pointer-coarse:min-h-11" disabled={!asked.detail.trim() || !safePreview(asked.tool) || !safePreview(asked.detail.replace(/[\n\t]/g, ""))} onClick={() => decide(chat.id, asked.id, true)}>
          {ALLOW_ONCE}
        </Button>
        <Button type="button" size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => decide(chat.id, asked.id, false)}>
          {DENY}
        </Button>
      </div>
    </section>
  ))
}

export default function IncognitoTab({ id, tab, focused }: { id: TabId; tab: Extract<CenterTab, { kind: "incognito" }>; focused: boolean }) {
  const chat = useIncognito((chats) => chats[tab.id])
  const chats = useApp((state) => state.incognito)
  const machine = useApp((state) => (chat === undefined ? null : machineLabel(state, chat.node)))
  const close = useCloseTabs()
  const prompt = useRef<HTMLTextAreaElement>(null)
  const transcript = useRef<HTMLDivElement>(null)
  const following = useRef(true)
  useLayoutEffect(() => {
    const pane = transcript.current
    if (pane && focused && following.current) pane.scrollTop = pane.scrollHeight
  }, [focused, chat?.turns])
  const startedFocused = useRef(focused)
  useEffect(() => {
    if (startedFocused.current) requestAnimationFrame(() => prompt.current?.focus())
  }, [])
  if (chat === undefined) return null
  const live = chat.running
  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="incognito-chat">
      <header className="flex min-w-0 items-center gap-2 border-b px-4 py-2">
        <VenetianMaskIcon aria-hidden className="size-4 shrink-0" />
        <h1 className="text-sm font-semibold">{INCOGNITO}</h1>
        <span className="flex min-w-0 items-center gap-1 truncate text-xs text-muted-foreground" title={chat.cwd}>
          {baseName(chat.cwd)}
          {machine !== null && (
            <>
              <MachineMark node={chat.node} />
              {machine}
            </>
          )}
        </span>
        <Button type="button" variant="ghost" size="icon-sm" className="ml-auto pointer-coarse:size-11" title={CLOSE_INCOGNITO} aria-label={CLOSE_INCOGNITO} onClick={() => close([id])}>
          <XIcon aria-hidden />
        </Button>
      </header>
      <p className="border-b px-4 py-2 text-xs text-muted-foreground" data-testid="incognito-disclosure">
        {DISCLOSURE}
      </p>
      <div ref={transcript} className="min-h-0 flex-1 overflow-auto px-4 py-3" onScroll={({ currentTarget: pane }) => {
        following.current = pane.scrollTop + pane.clientHeight >= pane.scrollHeight - AT_END_PX
      }}>
        <ol aria-label={INCOGNITO} aria-live="polite" aria-busy={live} className="mx-auto grid w-full max-w-3xl gap-4">
          {chat.turns.map((turn, index) => (
            <Turn key={index} turn={turn} live={live && index === chat.turns.length - 1} />
          ))}
        </ol>
      </div>
      <form
        className="mx-auto grid w-full max-w-3xl gap-2 px-4 pb-4"
        onSubmit={(event) => {
          event.preventDefault()
          following.current = true
          chats.send(chat.id)
        }}
      >
        <Permissions chat={chat} />
        {chat.error !== undefined && (
          <p role="alert" className="text-sm text-destructive">
            {chat.error}
          </p>
        )}
        <Textarea
          ref={prompt}
          aria-label={FOLLOW_UP}
          placeholder={FOLLOW_UP}
          autoComplete="off"
          spellCheck={false}
          className="max-h-60"
          value={chat.draft}
          onChange={(event) => chats.draft(chat.id, event.target.value)}
          onKeyDown={(event) => {
            if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return
            event.preventDefault()
            following.current = true
            chats.send(chat.id)
          }}
          data-testid="incognito-prompt"
        />
        <div className="flex gap-2">
          {live ? (
            <Button type="button" variant="outline" className="pointer-coarse:min-h-11" onClick={() => chats.stop(chat.id)}>
              <SquareIcon aria-hidden />
              {STOP}
            </Button>
          ) : (
            <Button type="submit" className="pointer-coarse:min-h-11" disabled={chat.draft.trim() === ""}>
              {SEND}
            </Button>
          )}
        </div>
      </form>
    </div>
  )
}
