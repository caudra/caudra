import type { AvailableCommand } from "@agentclientprotocol/sdk"
import { PlusIcon, FileTextIcon, PaperclipIcon, PencilIcon, SquareIcon } from "lucide-react"
import {
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type Ref
} from "react"
import { toast } from "sonner"

import type { ChatSession } from "@/chat/types"
import { PDF_FEATURE, NEWER_SERVER } from "@/acp/composer"
import { BTW_FEATURE } from "@/acp/btw"
import { QUEUE_LANES_FEATURE } from "@/acp/controls"
import { MCP_RESOURCES_FEATURE } from "@/acp/mcp"
import { Annotator } from "#web/annotate/annotator"
import { PendingReview } from "#web/chat/review-panel"
import { Attachments } from "#web/composer/attachments"
import {
  ATTACHMENTS_TOO_LARGE,
  EMPTY_DRAFT,
  IMAGE_TYPES,
  MAX_ATTACHMENTS,
  MAX_ATTACHMENT_BYTES,
  MAX_TEXT_BYTES,
  draftRefusal,
  hasPrompt,
  readAttachment,
  largePaste,
  textAttachment,
  unquoted,
  type Attachment,
  type ImageAttachment
} from "@/composer/draft"
import {
  EDIT_CANCEL,
  EDIT_GONE,
  EDIT_SAVE,
  EDIT_SEND,
  EDITING_QUEUED,
  NOTHING_QUEUED,
  editedEntry,
  promptDefers
} from "@/composer/lanes"
import { chipRanges, expandedText, shouldFold, type ChipRange } from "@/composer/pastes"
import { PasteChips } from "#web/composer/paste-chips"
import { PasteEditor } from "#web/composer/paste-editor"
import { chipKey, copyChips, foldInto, snapSelection } from "#web/composer/paste-field"
import { useAnnouncer } from "#web/composer/use-announcer"
import { PlanChoiceDialog } from "#web/composer/plan-choice"
import { QueueTray, type TrayHandle } from "#web/composer/queue-tray"
import { SendButton, SendHints } from "#web/composer/send-button"
import { SEND_DELIVERY, sendActionOf, type SendAction } from "@/composer/send-keys"
import { Pickers } from "#web/composer/pickers"
import { pendingMode, pendingModeText } from "#web/controls/model"
import { ForkWarning } from "#web/sessions/fork-button"
import {
  completeDraft,
  tokenRanges,
  type Suggestion,
  type TokenRange
} from "@/composer/suggestions"
import {
  findResource,
  MCP_CONNECTING,
  mcpTarget,
  resourceAttachments,
  resourceSuggestions,
  useMcpResources,
  type McpTarget
} from "#web/mcp/resources"
import McpPicker from "#web/mcp/picker"
import { Button } from "#web/components/ui/button"
import { Textarea } from "#web/components/ui/textarea"
import { lockedText, unsentText } from "@/headless/composer"
import { useSuggestions } from "@/headless/use-suggestions"
import { counted } from "#web/lib/clipboard"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"
import { controlsOf, recall, sendRefusal, sendsLater, sessionFeatures, StoreContext, useApp } from "@/store"
import type { ListedSession } from "@/sessions/api"

import "#web/composer/composer.css"

const PROMPT_PLACEHOLDER = "Ask Caudra. Enter sends, Shift+Enter adds a line."
const DEFER_PLACEHOLDER = "Add a follow-up. Enter sends it next, after this run."
const EDIT_PLACEHOLDER = "Edit the queued prompt."
const SAVE_FAILED = "Could not save the queued prompt."
const QUEUE_COMMAND = "/queue"
const NO_COMMANDS: AvailableCommand[] = []
const NO_SESSIONS: ListedSession[] = []
const NO_HISTORY: string[] = []
const BTW_PROMPT = /^\/btw(?:\s+([\s\S]*))?$/
const BTW_COMMAND: AvailableCommand = {
  name: "btw",
  description: "Ask a side question that never enters the conversation",
  input: { hint: "question" }
}

type Highlight = TokenRange | (ChipRange & { kind: "paste" })

/** What a screen reader hears when a paste folds into a chip. */
export function foldedText(lines: number): string {
  return `Pasted ${counted(lines, "line", "lines")}, folded. Enter on the chip edits it.`
}

/** The draft's text drawn under the transparent field, with its tokens marked.
 * The chip a collapsed `caret` starts is the focused one. */
function Highlights({ text, tokens, caret, ref }: { text: string; tokens: Highlight[]; caret: number | null; ref: Ref<HTMLDivElement> }) {
  return (
    <div ref={ref} className="composer-backdrop" aria-hidden dir="auto">
      {tokens.map((token, index) => [
        text.slice(tokens[index - 1]?.end ?? 0, token.start),
        <mark
          key={token.start}
          data-kind={token.kind}
          data-paste-id={token.kind === "paste" ? token.id : undefined}
          data-focused={token.kind === "paste" && token.start === caret ? "" : undefined}
        >
          {text.slice(token.start, token.end)}
        </mark>
      ])}
      {text.slice(tokens.at(-1)?.end ?? 0)}{" "}
    </div>
  )
}

export function Composer({ session, ready }: { session: ChatSession; ready: boolean }) {
  const store = useContext(StoreContext)!
  const draft = useApp((state) => state.drafts[session.id] ?? EMPTY_DRAFT)
  const setDraft = useApp((state) => state.setDraft)
  const submitDraft = useApp((state) => state.submitDraft)
  const listedCommands = useApp((state) => state.commands[session.id] ?? NO_COMMANDS)
  const btw = useApp((state) => sessionFeatures(state, session.id).includes(BTW_FEATURE))
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const askBtw = useApp((state) => state.askBtw)
  const commands = useMemo(
    () =>
      btw && !listedCommands.some((command) => command.name === BTW_COMMAND.name)
        ? [...listedCommands, BTW_COMMAND]
        : listedCommands,
    [btw, listedCommands]
  )
  const listed = useApp((state) => state.listed ?? NO_SESSIONS)
  const history = useApp((state) => state.promptHistory[session.id] ?? NO_HISTORY)
  const storageError = useApp((state) => state.draftStorageError)
  const pdf = useApp((state) => sessionFeatures(state, session.id).includes(PDF_FEATURE))
  const lanes = useApp((state) => sessionFeatures(state, session.id).includes(QUEUE_LANES_FEATURE))
  const defers = useApp((state) => promptDefers(session.turn !== null, controlsOf(state, session.id).queue))
  const queueEdit = useApp((state) => controlsOf(state, session.id).queueEdit !== null)
  const editGone = useApp((state) => {
    const { queue, queueEdit } = controlsOf(state, session.id)
    return queueEdit !== null && !(queue && editedEntry(queue.items, queueEdit))
  })
  const saveQueueEdit = useApp((state) => state.saveQueueEdit)
  const cancelQueueEdit = useApp((state) => state.cancelQueueEdit)
  const stop = useApp((state) => state.stop)
  const later = useApp((state) => sendsLater(state, session.id))
  const sendable = ready || later
  const mcp = useApp((state) => sessionFeatures(state, session.id).includes(MCP_RESOURCES_FEATURE))
  const mcpRead = useApp((state) => state.mcpRead)
  const updateAttachment = useApp((state) => state.updateAttachment)
  const [annotating, setAnnotating] = useState<ImageAttachment | null>(null)
  const [mcpOpen, setMcpOpen] = useState(false)
  const root = useRef<HTMLDivElement>(null)
  const input = useRef<HTMLTextAreaElement>(null)
  const backdrop = useRef<HTMLDivElement>(null)
  const upload = useRef<HTMLInputElement>(null)
  const tray = useRef<TrayHandle>(null)
  const uploadPdf = useRef<HTMLInputElement>(null)
  const listId = useId()
  const [cursor, setCursor] = useState(draft.text.length)
  const [dismissed, setDismissed] = useState(true)
  const [selected, setSelected] = useState(0)
  const [historyIndex, setHistoryIndex] = useState(-1)
  const [reading, setReading] = useState(0)
  const [knownFiles, setKnownFiles] = useState<ReadonlySet<string>>(() => new Set())
  const [caret, setCaret] = useState<number | null>(null)
  const [editing, setEditing] = useState<{ sessionId: string; id: number } | null>(null)
  const [spoken, announce] = useAnnouncer()
  const keyed = useRef(false)
  const lastCaret = useRef<number | null>(null)
  const takePaste = useRef<(field: HTMLTextAreaElement, text: string, cancel: () => void) => void>(() => undefined)
  const running = session.turn !== null
  const pending = pendingMode(session.configOptions, session.inForce)
  const locked = lockedText(session.readiness)
  const { trigger, suggestions: listSuggestions, paths, filesError } = useSuggestions(session, draft.text, dismissed || locked ? null : cursor, commands, listed)
  const fileQuery = trigger?.kind === "mention" ? trigger.query : null
  const resources = useMcpResources(session.id, fileQuery !== null || mcpOpen)
  const known = useMemo(
    () => ({
      commands: new Set(commands.map((command) => command.name)),
      sessions: new Set(listed.map((listedSession) => listedSession.id)),
      files: knownFiles
    }),
    [commands, listed, knownFiles]
  )
  const tokens = useMemo((): Highlight[] => {
    const chips = chipRanges(draft)
    const marked = tokenRanges(draft.text, known)
    if (chips.length === 0) return marked
    return [
      ...chips.map((chip) => ({ ...chip, kind: "paste" as const })),
      ...marked.filter((token) => !chips.some((chip) => chip.start < token.end && token.start < chip.end))
    ].sort((a, b) => a.start - b.start)
  }, [draft, known])
  const current = () => store.getState().drafts[session.id] ?? EMPTY_DRAFT

  useEffect(() => setEditing(null), [session.id])

  takePaste.current = (field, text, cancel) => {
    if (largePaste(text)) {
      cancel()
      attach([textAttachment(text)])
    } else if (shouldFold(text)) {
      cancel()
      announce(foldedText(foldInto(field, current(), (next) => setDraft(session.id, next), text)))
    }
  }

  useEffect(() => {
    const field = input.current
    if (!field) return
    const pasted = (event: InputEvent) => {
      if (event.inputType !== "insertFromPaste" || !event.cancelable) return
      takePaste.current(field, event.dataTransfer?.getData("text/plain") || event.data || "", () => event.preventDefault())
    }
    field.addEventListener("beforeinput", pasted)
    return () => field.removeEventListener("beforeinput", pasted)
  }, [])

  useLayoutEffect(() => {
    const textarea = input.current
    if (!textarea) return
    const resize = () => {
      textarea.style.height = "auto"
      textarea.style.height = `${textarea.scrollHeight}px`
      if (backdrop.current) backdrop.current.scrollTop = textarea.scrollTop
    }
    resize()
    if (typeof ResizeObserver === "undefined") return
    let width = textarea.clientWidth
    const observer = new ResizeObserver(() => {
      if (width === textarea.clientWidth) return
      width = textarea.clientWidth
      resize()
    })
    observer.observe(textarea)
    return () => observer.disconnect()
  }, [draft.text])

  useEffect(() => {
    if (paths.length) setKnownFiles((previous) => new Set([...previous, ...paths]))
  }, [paths])

  function attach(attachments: Attachment[]) {
    const current = store.getState().drafts[session.id] ?? EMPTY_DRAFT
    const next = { ...current, attachments: [...current.attachments, ...attachments] }
    const refusal = draftRefusal(next)
    if (refusal) toast.error(refusal)
    else setDraft(session.id, next)
  }

  async function readFiles(files: File[]) {
    const current = store.getState().drafts[session.id] ?? EMPTY_DRAFT
    if (
      current.attachments.filter((item) => item.kind !== "context").length + files.length > MAX_ATTACHMENTS ||
      [...current.attachments, ...files].reduce((size, item) => size + item.size, 0) > MAX_ATTACHMENT_BYTES
    ) {
      toast.error(ATTACHMENTS_TOO_LARGE)
      return
    }
    setReading((count) => count + 1)
    try {
      const attachments: Attachment[] = []
      for (const file of files) {
        try {
          attachments.push(await readAttachment(file, pdf))
        } catch (error) {
          toast.error(error instanceof Error ? error.message : "Could not read the file.")
        }
      }
      if (attachments.length) attach(attachments)
    } finally {
      setReading((count) => count - 1)
    }
  }

  useEffect(() => {
    const chat = root.current?.closest('[data-testid="chat"]')
    if (!chat || locked) return
    const over = (event: Event) => {
      if ((event as DragEvent).dataTransfer?.types.includes("Files")) event.preventDefault()
    }
    const drop = (event: Event) => {
      const files = [...((event as DragEvent).dataTransfer?.files ?? [])]
      if (!files.length) return
      event.preventDefault()
      void readFiles(files)
    }
    chat.addEventListener("dragover", over)
    chat.addEventListener("drop", drop)
    return () => {
      chat.removeEventListener("dragover", over)
      chat.removeEventListener("drop", drop)
    }
  }, [session.id, locked, pdf])

  async function attachResource(target: McpTarget) {
    try {
      const read = await mcpRead(session.id, target.server, target.uri)
      const { contexts, images } = resourceAttachments(
        target.server,
        findResource(resources, target) ?? { uri: target.uri, name: target.uri },
        read
      )
      if (!contexts.length && !images.length) toast.error("The resource is empty.")
      else attach([...unquoted(store.getState().drafts[session.id] ?? EMPTY_DRAFT, contexts), ...images])
    } catch (error) {
      toast.error(error instanceof Error ? error.message : "Could not read the resource.")
    }
  }

  const suggestions = listSuggestions(fileQuery === null ? [] : resourceSuggestions(resources, fileQuery))
  const activeIndex = Math.min(selected, Math.max(0, suggestions.length - 1))

  useEffect(() => {
    document.getElementById(`${listId}-${activeIndex}`)?.scrollIntoView?.({ block: "nearest" })
  }, [listId, activeIndex])

  function updateText(text: string, position: number) {
    setDraft(session.id, { ...current(), text })
    setCursor(position)
    setSelected(0)
    setHistoryIndex(-1)
    setDismissed(false)
  }

  function choose(suggestion: Suggestion) {
    if (!trigger) return
    const resource = mcpTarget(suggestion)
    if (resource) {
      updateText(draft.text.slice(0, trigger.start) + draft.text.slice(trigger.end), trigger.start)
      setDismissed(true)
      void attachResource(resource)
      return
    }
    const next = completeDraft(draft, trigger, suggestion, session.cwd)
    if (!next.draft) {
      toast.error(next.error)
      return
    }
    if (next.draft.attachments !== draft.attachments) {
      setDraft(session.id, next.draft)
      setCursor(next.cursor)
    } else updateText(next.draft.text, next.cursor)
    setDismissed(true)
    requestAnimationFrame(() => {
      input.current?.focus()
      input.current?.setSelectionRange(next.cursor, next.cursor)
    })
  }

  async function save() {
    try {
      if (await saveQueueEdit(session.id)) moveKeyboardTo(input.current)
    } catch (error) {
      toast.error(error instanceof Error ? error.message : SAVE_FAILED)
    }
  }

  function submit(action: SendAction = "next") {
    if (!sendable || reading > 0) return
    if (queueEdit && !editGone) {
      if (ready) void save()
      return
    }
    if (ready && draft.text.trim() === QUEUE_COMMAND) {
      if (tray.current?.focus()) setDraft(session.id, { ...draft, text: "" })
      else toast(NOTHING_QUEUED)
      return
    }
    if (action === "replace" && !lanes && defers) return
    const aside = ready && btw ? BTW_PROMPT.exec(expandedText(draft).text.trim()) : null
    if (aside) {
      setDraft(session.id, { ...draft, text: "" })
      setCursor(0)
      setBtwOpen(session.id)
      if (aside[1]?.trim()) void askBtw(session.id, aside[1].trim())
      return
    }
    const refusal = sendRefusal(store.getState(), session.id, draft)
    if (refusal) {
      toast.error(refusal)
      return
    }
    if (submitDraft(session.id, draft, SEND_DELIVERY[action])) {
      if (queueEdit) cancelQueueEdit(session.id)
      setDismissed(true)
      setHistoryIndex(-1)
      setCursor(0)
      moveKeyboardTo(input.current)
    } else if (hasPrompt(draft)) toast.error(unsentText(running, draft.text))
  }

  function onKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (event.nativeEvent.isComposing) return
    keyed.current = true
    if (chipKey(event, event.currentTarget, current(), (id) => setEditing({ sessionId: session.id, id }))) return
    if (trigger && event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
      setDismissed(true)
      return
    }
    if (trigger && suggestions.length && !event.metaKey && !event.ctrlKey) {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault()
        setSelected(
          (activeIndex + (event.key === "ArrowDown" ? 1 : -1) + suggestions.length) % suggestions.length
        )
        return
      }
      if (event.key === "Tab" || (event.key === "Enter" && !event.shiftKey)) {
        event.preventDefault()
        choose(suggestions[activeIndex])
        return
      }
    }
    const action = sendActionOf(event)
    if (action) {
      event.preventDefault()
      submit(action)
      return
    }
    if (event.key === "Escape" && queueEdit) {
      event.preventDefault()
      cancelQueueEdit(session.id)
      return
    }
    if (
      draft.attachments.length === 0 &&
      (draft.text === "" || historyIndex >= 0) &&
      (event.key === "ArrowUp" || event.key === "ArrowDown")
    ) {
      event.preventDefault()
      const next = recall(history, historyIndex, event.key === "ArrowUp" ? 1 : -1)
      setDraft(session.id, { ...draft, text: next.text })
      setHistoryIndex(next.index)
      setDismissed(true)
    }
  }

  return (
    <div ref={root} className="composer" data-testid="composer" data-keyboard-surface>
      <ForkWarning sessionId={session.id} />
      <QueueTray sessionId={session.id} ref={tray} returnFocus={() => moveKeyboardTo(input.current)} />
      <PlanChoiceDialog sessionId={session.id} input={input} />
      {trigger && (
        <div className="composer-popup">
          <div className="flex items-center justify-between px-3 py-2 text-xs text-muted-foreground">
            <span>{trigger.kind === "command" ? "Commands" : "Files and sessions"}</span>
            <span>Esc to close</span>
          </div>
          <ul id={listId} role="listbox" aria-label={trigger.kind === "command" ? "Commands" : "Mentions"}>
            {suggestions.map((item, index) => (
              <li key={item.id} role="presentation">
                {item.group && item.group !== suggestions[index - 1]?.group && (
                  <p className="px-3 pt-2 pb-1 text-xs font-medium text-muted-foreground">{item.group}</p>
                )}
                <button
                  id={`${listId}-${index}`}
                  type="button"
                  role="option"
                  aria-selected={index === activeIndex}
                  className={`flex min-h-11 w-full flex-col px-3 py-2 text-left ${index === activeIndex ? "bg-accent text-accent-foreground" : "hover:bg-accent/50"}`}
                  data-keeps-keyboard
                  onClick={() => choose(item)}
                >
                  <span className="w-full truncate text-sm">{item.label}</span>
                  <span className="w-full truncate text-xs text-muted-foreground">{item.detail}</span>
                </button>
              </li>
            ))}
          </ul>
          {trigger.kind === "mention" && resources?.connecting && (
            <p className="px-3 pb-2 text-xs text-muted-foreground" role="status">
              {MCP_CONNECTING}
            </p>
          )}
          {!suggestions.length && (
            <p className="px-3 pb-3 text-sm text-muted-foreground">
              {filesError ??
                (trigger.kind === "command"
                  ? "No matching commands."
                  : "No matches. You can still type a path or session ID.")}
            </p>
          )}
        </div>
      )}
      {queueEdit && (
        <p className="composer-editing" role="status" data-testid="queue-editing">
          <PencilIcon className="size-4 shrink-0" aria-hidden />
          {editGone ? EDIT_GONE : EDITING_QUEUED}
        </p>
      )}
      <Attachments
        attachments={draft.attachments}
        remove={(id) =>
          setDraft(session.id, { ...draft, attachments: draft.attachments.filter((item) => item.id !== id) })
        }
        annotate={setAnnotating}
      />
      <PendingReview key={session.id} sessionId={session.id} />
      {editing?.sessionId === session.id && (
        <PasteEditor
          key={`${editing.sessionId}:${editing.id}`}
          id={editing.id}
          draft={draft}
          field={input}
          setDraft={(next) => setDraft(session.id, next)}
          close={() => setEditing(null)}
        />
      )}
      {annotating && (
        <Annotator
          image={annotating}
          title={`Annotate ${annotating.name}`}
          confirmLabel="Save"
          save={(image) => updateAttachment(session.id, image)}
          close={() => setAnnotating(null)}
        />
      )}
      <form
        className="p-2"
        onSubmit={(event) => {
          event.preventDefault()
          submit()
        }}
      >
        <div className="composer-field">
          <Highlights ref={backdrop} text={draft.text} tokens={tokens} caret={caret} />
          <Textarea
            ref={input}
            dir="auto"
            maxLength={MAX_TEXT_BYTES}
            value={draft.text}
            onChange={(event) => updateText(event.target.value, event.target.selectionStart)}
            onSelect={(event) => {
              const field = event.currentTarget
              const previous = lastCaret.current
              snapSelection(field, current(), keyed.current && previous !== null ? (field.selectionStart > previous ? "forward" : "backward") : "nearest")
              const { selectionStart: start, selectionEnd: end } = field
              lastCaret.current = start === end ? start : null
              setCaret(lastCaret.current)
              setCursor(start)
            }}
            onPointerDown={() => {
              keyed.current = false
            }}
            onKeyDown={onKeyDown}
            onCopy={(event) => copyChips(event, event.currentTarget, current(), false)}
            onCut={(event) => copyChips(event, event.currentTarget, current(), true)}
            onScroll={(event) => {
              if (backdrop.current) backdrop.current.scrollTop = event.currentTarget.scrollTop
            }}
            onCompositionStart={(event) => {
              event.currentTarget.dataset.composing = ""
            }}
            onCompositionEnd={(event) => {
              delete event.currentTarget.dataset.composing
            }}
            onBlur={() => {
              setDismissed(true)
              setCaret(null)
            }}
            onFocus={() => setDismissed(false)}
            disabled={locked !== null}
            onPaste={(event) => {
              const files = [...event.clipboardData.files]
              if (files.length) {
                event.preventDefault()
                void readFiles(files)
                return
              }
              takePaste.current(event.currentTarget, event.clipboardData.getData("text/plain"), () => event.preventDefault())
            }}
            placeholder={
              locked ?? (queueEdit ? EDIT_PLACEHOLDER : defers ? DEFER_PLACEHOLDER : PROMPT_PLACEHOLDER)
            }
            className="composer-input border-0 bg-transparent p-1 shadow-none focus-visible:ring-2"
            data-testid="prompt"
            aria-label="Message"
            enterKeyHint="send"
            aria-autocomplete="list"
            aria-controls={trigger ? listId : undefined}
            aria-expanded={trigger !== null}
            aria-activedescendant={trigger && suggestions.length ? `${listId}-${activeIndex}` : undefined}
          />
          {locked === null && (
            <PasteChips backdrop={backdrop} field={input} draft={draft} open={(id) => setEditing({ sessionId: session.id, id })} />
          )}
        </div>
        <p className="sr-only" role="status" aria-atomic data-testid="paste-announcement">
          {spoken}
        </p>
        <div className="mt-1 flex min-w-0 items-center gap-1">
          <input
            ref={upload}
            type="file"
            accept={IMAGE_TYPES.join(",")}
            multiple
            className="hidden"
            aria-label="Attach images"
            onChange={(event) => {
              void readFiles([...(event.target.files ?? [])])
              event.target.value = ""
            }}
          />
          <Button
            type="button"
            variant="ghost"
            className="size-8 shrink-0 pointer-coarse:size-11"
            disabled={locked !== null}
            aria-label="Attach images"
            onClick={() => upload.current?.click()}
          >
            <PaperclipIcon />
          </Button>
          <input
            ref={uploadPdf}
            type="file"
            accept="application/pdf"
            multiple
            hidden
            disabled={!pdf}
            onChange={(event) => {
              void readFiles([...(event.target.files ?? [])])
              event.target.value = ""
            }}
          />
          <span title={pdf ? "Attach PDF" : NEWER_SERVER}>
            <Button
              type="button"
              variant="ghost"
              className="size-8 shrink-0 pointer-coarse:size-11"
              aria-label={pdf ? "Attach PDF" : `Attach PDF · ${NEWER_SERVER}`}
              disabled={locked !== null || !pdf}
              onClick={() => uploadPdf.current?.click()}
            >
              <FileTextIcon />
            </Button>
          </span>
          {mcp && (
            <Button
              type="button"
              variant="ghost"
              className="size-8 shrink-0 pointer-coarse:size-11"
              disabled={locked !== null}
              aria-label="Attach MCP resource"
              title="Attach MCP resource"
              onClick={() => setMcpOpen(true)}
            >
              <PlusIcon />
            </Button>
          )}
          <McpPicker open={mcpOpen} onOpenChange={setMcpOpen} listing={resources} pick={(target) => void attachResource(target)} />
          <Pickers sessionId={session.id} options={session.configOptions} omitted={session.configOmitted} ready={ready} />
          {defers && locked === null && !queueEdit && <SendHints replace={lanes} />}
          {running && locked === null && (
            <Button
              type="button"
              variant="outline"
              className="size-8 shrink-0 pointer-coarse:size-11"
              onClick={() => stop(session.id)}
              disabled={!ready}
              data-testid="stop"
              data-keeps-keyboard
              aria-label="Stop"
            >
              <SquareIcon className="size-3 fill-current" />
            </Button>
          )}
          {queueEdit ? (
            <>
              <Button type="button" variant="ghost" className="h-8 shrink-0 pointer-coarse:h-11" data-keeps-keyboard onClick={() => cancelQueueEdit(session.id)}>
                {EDIT_CANCEL}
              </Button>
              <Button
                type="submit"
                className="h-8 shrink-0 pointer-coarse:h-11"
                disabled={!ready || !hasPrompt(draft) || reading > 0}
                data-testid="queue-edit-save"
                data-keeps-keyboard
              >
                {editGone ? EDIT_SEND : EDIT_SAVE}
              </Button>
            </>
          ) : (
            <SendButton
              defers={defers && locked === null}
              replace={lanes}
              disabled={!sendable || !hasPrompt(draft) || reading > 0}
              send={submit}
            />
          )}
        </div>
        {pending && (
          <p className="pt-1 text-xs text-muted-foreground" role="status" data-testid="mode-pending">
            {pendingModeText(pending)}
          </p>
        )}
        {reading > 0 && (
          <p className="pt-1 text-xs text-muted-foreground" role="status">
            Reading files…
          </p>
        )}
        {storageError && (
          <p className="pt-1 text-xs text-destructive" role="status">
            {storageError}
          </p>
        )}
        {draft.attachments.some((item) => item.kind !== "context") && (
          <p className="pt-1 text-xs text-muted-foreground">Attachments stay in this tab until sent.</p>
        )}
      </form>
    </div>
  )
}
