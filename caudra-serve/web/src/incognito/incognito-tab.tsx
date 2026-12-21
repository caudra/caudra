import { useEffect, useRef } from "react"
import { VenetianMaskIcon, XIcon } from "lucide-react"

import type { CenterTab, TabId } from "@/center/model"
import { ServicesContext, type ChatServices } from "@/chat/transcript"
import { UNCITED } from "#web/chat/cite-source"
import { safePreview } from "@/headless/asks"
import { useCloseTabs } from "#web/center/close-tabs"
import { MessageList } from "#web/chat/message-list"
import { Button } from "#web/components/ui/button"
import { ComposerFrame, ComposerInput, ComposerStop, ComposerSubmit } from "#web/composer/frame"
import { DISCLOSURE, INCOGNITO, useIncognito, useIncognitoTranscript, type PrivateChat } from "@/incognito"
import { baseName } from "@/lib/paths"
import { MachineMark } from "#web/nodes/machine-mark"
import { machineLabel, useApp } from "@/store"
import "./incognito.css"

export const FOLLOW_UP = "Ask a follow-up"
export const SEND = "Send"
export const STOP = "Stop"
export const ALLOW_ONCE = "Allow once"
export const DENY = "Deny"
export const CLOSE_INCOGNITO = "Close incognito chat"
/** No session holds the chat, so its rows offer copying alone: citing or reviewing one would keep its text in a saved session's draft. */
const SERVICES: ChatServices = { sideThread: true }

function Permissions({ chat }: { chat: PrivateChat }) {
  const decide = useApp((state) => state.incognito.decide)
  return chat.permissions.map((asked) => (
    <section key={asked.id} aria-label={`Permission for ${asked.tool}`} className="mx-2 mt-2 grid gap-2 rounded-md border p-3" data-testid="incognito-permission">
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
  const transcript = useIncognitoTranscript(tab.id)
  const close = useCloseTabs()
  const prompt = useRef<HTMLTextAreaElement>(null)
  const startedFocused = useRef(focused)
  useEffect(() => {
    if (startedFocused.current) requestAnimationFrame(() => prompt.current?.focus())
  }, [])
  if (chat === undefined) return null
  const live = chat.running
  const canSend = !live && chat.draft.trim() !== ""
  return (
    <div className="incognito relative flex min-h-0 flex-1 flex-col" data-testid="incognito-chat" {...{ [UNCITED]: "" }}>
      <VenetianMaskIcon aria-hidden className="incognito-watermark" />
      <header className="incognito-header flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 px-4 py-2">
        <VenetianMaskIcon aria-hidden className="size-4 shrink-0 text-incognito" />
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
        <p className="order-last min-w-0 basis-full text-xs text-muted-foreground sm:order-none sm:flex-1 sm:basis-auto sm:truncate" title={DISCLOSURE} data-testid="incognito-disclosure">
          {DISCLOSURE}
        </p>
        <Button type="button" variant="ghost" size="icon-sm" className="ml-auto pointer-coarse:size-11" title={CLOSE_INCOGNITO} aria-label={CLOSE_INCOGNITO} onClick={() => close([id])}>
          <XIcon aria-hidden />
        </Button>
      </header>
      <ServicesContext value={SERVICES}>
        <MessageList transcript={transcript} scope={`incognito:${tab.id}`} label={INCOGNITO} running={live} />
      </ServicesContext>
      <div className="composer" data-keyboard-surface>
        <Permissions chat={chat} />
        {chat.error !== undefined && (
          <p role="alert" className="mx-2 mt-2 text-sm text-destructive">
            {chat.error}
          </p>
        )}
        <form
          className="composer-form"
          onSubmit={(event) => {
            event.preventDefault()
            if (canSend) chats.send(chat.id)
          }}
        >
          <ComposerFrame
            actions={live ? (
              <ComposerStop label={STOP} onClick={() => chats.stop(chat.id)} />
            ) : (
              <ComposerSubmit label={SEND} disabled={!canSend} />
            )}
          >
            <ComposerInput
              ref={prompt}
              aria-label={FOLLOW_UP}
              enterKeyHint="send"
              placeholder={FOLLOW_UP}
              autoComplete="off"
              spellCheck={false}
              value={chat.draft}
              onChange={(event) => chats.draft(chat.id, event.target.value)}
              onKeyDown={(event) => {
                if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return
                event.preventDefault()
                event.currentTarget.form?.requestSubmit()
              }}
              data-testid="incognito-prompt"
            />
          </ComposerFrame>
        </form>
      </div>
    </div>
  )
}
