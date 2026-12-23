import { useEffect, useRef } from "react"
import { VenetianMaskIcon, XIcon } from "lucide-react"

import type { CenterTab, TabId } from "@/center/model"
import type { Prefill } from "@/chat/prefill"
import { ServicesContext, type ChatServices } from "@/chat/transcript"
import { UNCITED } from "#web/chat/cite-source"
import { safePreview } from "@/headless/asks"
import { useCloseTabs } from "#web/center/close-tabs"
import { MessageList } from "#web/chat/message-list"
import { Button } from "#web/components/ui/button"
import { ComposerFrame, ComposerInput, ComposerStop, ComposerSubmit } from "#web/composer/frame"
import { DEFAULT_EFFORT_NAME, OptionPicker } from "#web/composer/pickers"
import { EFFORT_OPTION, PERMISSIONS_OPTION } from "@/acp/wire"
import type { SelectOption } from "@/controls/model"
import { startModels } from "@/sessions/start"
import { DISCLOSURE, INCOGNITO, useIncognito, useIncognitoTranscript, type PrivateChat } from "@/incognito"
import { baseName } from "@/lib/paths"
import { MachineMark } from "#web/nodes/machine-mark"
import { PrefillMeter } from "#web/status/prefill"
import { machineLabel, useApp } from "@/store"
import "./incognito.css"

export const FOLLOW_UP = "Ask a follow-up"
export const SEND = "Send"
export const STOP = "Stop"
export const ALLOW_ONCE = "Allow once"
export const DENY = "Deny"
export const CLOSE_INCOGNITO = "Close incognito chat"
export const CHAT_OPTIONS = "Chat options"
const EFFORT_NAME = "Effort"
const DEFAULT_EFFORT = "default"
const ASK = "ask"
const YOLO = "yolo"
/** No session holds the chat, so its rows offer copying alone: citing or reviewing one would keep its text in a saved session's draft. */
const SERVICES: ChatServices = { sideThread: true }

function permissionsOption(yolo: boolean): SelectOption {
  return {
    type: "select",
    id: PERMISSIONS_OPTION,
    name: "Permissions",
    description: "When a tool call needs approval. Incognito chats only read.",
    currentValue: yolo ? YOLO : ASK,
    options: [
      { value: ASK, name: "Ask", description: "Ask before each call that needs approval" },
      { value: YOLO, name: "YOLO", description: "Run every call without asking" },
    ],
  }
}

function effortOption(efforts: string[], chosen: string | undefined, fallback: string | undefined): SelectOption {
  return {
    type: "select",
    id: EFFORT_OPTION,
    name: EFFORT_NAME,
    currentValue: chosen ?? fallback ?? DEFAULT_EFFORT,
    options: [...(fallback === undefined ? [{ value: DEFAULT_EFFORT, name: DEFAULT_EFFORT_NAME }] : []), ...efforts.map((effort) => ({ value: effort, name: effort }))],
  }
}

/** The effort and permission pickers a session's composer bar shows, for the chat's next turn. */
function ChatOptions({ chat }: { chat: PrivateChat }) {
  const chats = useApp((state) => state.incognito)
  const model = useApp((state) => {
    const catalog = startModels(state, chat.node)
    return catalog?.models.find((item) => item.id === (chat.model ?? catalog.defaultModel))
  })
  const efforts = chats.takesOptions(chat.node) && model ? model.efforts : []
  if (efforts.length === 0 && !chat.offersYolo) return null
  return (
    <div className="composer-bar">
      <div className="composer-pickers" role="group" aria-label={CHAT_OPTIONS}>
        {efforts.length > 0 && (
          <OptionPicker option={effortOption(efforts, chat.effort, model?.defaultEffort)} ready={!chat.running}
            choose={(value) => chats.effort(chat.id, value === DEFAULT_EFFORT ? undefined : value)} />
        )}
        {chat.offersYolo && <OptionPicker option={permissionsOption(chat.yolo)} ready choose={(value) => chats.yolo(chat.id, value === YOLO)} />}
      </div>
    </div>
  )
}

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

/** What the provider has read of the prompt, on a row that keeps its height while empty, so
 * nothing moves as the bar comes and goes. */
function PrefillStrip({ prefill: { progress, rate } }: { prefill: Prefill }) {
  return (
    <div className="status-strip" data-testid="incognito-prefill">
      <div className="status-lane chat-lane">
        {progress !== null && (
          <span className="status-activity" data-activity="working">
            <span className="status-dot" aria-hidden />
            <PrefillMeter progress={progress} perSecond={rate.perSecond} />
          </span>
        )}
      </div>
    </div>
  )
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
      <PrefillStrip prefill={chat.session.prefill} />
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
          <ChatOptions chat={chat} />
        </form>
      </div>
    </div>
  )
}
