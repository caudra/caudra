import type { AvailableCommand } from "@agentclientprotocol/sdk"
import { FileTextIcon, ImageIcon, PaperclipIcon, PencilIcon, PlugIcon, SquareIcon } from "lucide-react"
import {
  memo,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent
} from "react"
import { toast } from "sonner"
import { useShallow } from "zustand/react/shallow"

import type { SessionFields } from "@/chat/types"
import { PDF_FEATURE, NEWER_SERVER } from "@/acp/composer"
import { QUEUE_LANES_FEATURE } from "@/acp/controls"
import { composerCommands, openSidePrompt, sidePrompt } from "@/btw/commands"
import { SuggestionPopup, useSuggestionKeys } from "#web/composer/suggestion-popup"
import { MCP_RESOURCES_FEATURE } from "@/acp/mcp"
import { Annotator } from "#web/annotate/annotator"
import { PendingReview } from "#web/chat/review-panel"
import { AttachmentInspector } from "#web/composer/attachment-inspector"
import { Attachments } from "#web/composer/attachments"
import {
  ATTACH_IMAGES,
  ATTACH_ITEMS,
  ATTACH_LABEL,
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
  EDITING_QUEUED_WITH_KEY,
  NOTHING_QUEUED,
  editedEntry,
  promptDefers
} from "@/composer/lanes"
import { expandedText } from "@/composer/pastes"
import { Highlights, useChipField, withChips } from "#web/composer/chip-field"
import { composing } from "#web/composer/paste-field"
import { PlanChoiceDialog } from "#web/composer/plan-choice"
import { QueueTray, type TrayHandle } from "#web/composer/queue-tray"
import { SendButton, SendHints } from "#web/composer/send-button"
import { SEND_DELIVERY, sendActionOf, type SendAction } from "@/composer/send-keys"
import { Pickers } from "#web/composer/pickers"
import { pendingMode, pendingModeText } from "@/controls/model"
import { ForkWarning } from "#web/sessions/fork-button"
import {
  completeDraft,
  tokenRanges,
  type Suggestion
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
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { Textarea } from "#web/components/ui/textarea"
import { lockedText, unsentText } from "@/headless/composer"
import { useSuggestions } from "@/headless/use-suggestions"
import { triggerAt } from "@/composer/suggestions"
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
const UNREADABLE_FILE = "Could not read the file."

/** The files that read as attachments, each failure told in a toast. */
async function readAttachments(files: File[], pdf: boolean): Promise<Attachment[]> {
  const attachments: Attachment[] = []
  for (const file of files) {
    try {
      attachments.push(await readAttachment(file, pdf))
    } catch (error) {
      toast.error(error instanceof Error ? error.message : UNREADABLE_FILE)
    }
  }
  return attachments
}

export const Composer = memo(function Composer({ session, ready }: { session: SessionFields; ready: boolean }) {
  const store = useContext(StoreContext)!
  const draft = useApp((state) => state.drafts[session.id] ?? EMPTY_DRAFT)
  const setDraft = useApp((state) => state.setDraft)
  const submitDraft = useApp((state) => state.submitDraft)
  const listedCommands = useApp((state) => state.commands[session.id] ?? NO_COMMANDS)
  const sideFeatures = useApp((state) => sessionFeatures(state, session.id))
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const askBtw = useApp((state) => state.askBtw)
  const commands = useMemo(() => composerCommands(sideFeatures, listedCommands), [sideFeatures, listedCommands])
  const history = useApp((state) => state.promptHistory[session.id] ?? NO_HISTORY)
  const storageError = useApp((state) => state.draftStorageError)
  const pdf = useApp((state) => sessionFeatures(state, session.id).includes(PDF_FEATURE))
  const lanes = useApp((state) => sessionFeatures(state, session.id).includes(QUEUE_LANES_FEATURE))
  const defers = useApp((state) => promptDefers(session.turn !== null, controlsOf(state, session.id).queue))
  const queueEditId = useApp((state) => controlsOf(state, session.id).queueEdit?.id ?? null)
  const queueEdit = queueEditId !== null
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
  const [inspecting, setInspecting] = useState<string | null>(null)
  const inspected = draft.attachments.find((item) => item.id === inspecting)
  const [mcpOpen, setMcpOpen] = useState(false)
  const root = useRef<HTMLDivElement>(null)
  const input = useRef<HTMLTextAreaElement>(null)
  const backdrop = useRef<HTMLDivElement>(null)
  const upload = useRef<HTMLInputElement>(null)
  const tray = useRef<TrayHandle>(null)
  const uploadPdf = useRef<HTMLInputElement>(null)
  const attachTrigger = useRef<HTMLButtonElement>(null)
  /** What the Attach menu last picked, so its close knows where focus goes next. */
  const attachPick = useRef<"files" | "mcp" | null>(null)
  const [cursor, setCursor] = useState(draft.text.length)
  const [dismissed, setDismissed] = useState(true)
  const [historyIndex, setHistoryIndex] = useState(-1)
  const [reading, setReading] = useState(0)
  const [knownFiles, setKnownFiles] = useState<ReadonlySet<string>>(() => new Set())
  const running = session.turn !== null
  const pending = pendingMode(session.configOptions, session.inForce)
  const locked = lockedText(session.readiness)
  const suggesting = dismissed || locked ? null : cursor
  const mentioning = suggesting !== null && triggerAt(draft.text, suggesting)?.kind === "mention"
  const listed = useApp((state) => (mentioning ? (state.listed ?? NO_SESSIONS) : NO_SESSIONS))
  const listedIds = useApp(useShallow((state) => (state.listed ?? NO_SESSIONS).map((listedSession) => listedSession.id)))
  const { trigger, suggestions: listSuggestions, paths, filesError } = useSuggestions(session, draft.text, suggesting, commands, listed)
  const fileQuery = trigger?.kind === "mention" ? trigger.query : null
  const resources = useMcpResources(session.id, fileQuery !== null || mcpOpen)
  const known = useMemo(
    () => ({
      commands: new Set(commands.map((command) => command.name)),
      sessions: new Set(listedIds),
      files: knownFiles
    }),
    [commands, listedIds, knownFiles]
  )
  const tokens = useMemo(() => withChips(draft, tokenRanges(draft.text, known)), [draft, known])
  const current = () => store.getState().drafts[session.id] ?? EMPTY_DRAFT
  const { fieldRef: chipField, ...chips } = useChipField({
    scope: `${session.id}:${queueEdit ? `queue:${queueEditId}` : "main"}`,
    field: input,
    backdrop,
    draft,
    current,
    setDraft: (next) => setDraft(session.id, next),
    takeLarge: (text) => {
      if (!largePaste(text)) return false
      attach([textAttachment(text)])
      return true
    },
    disabled: locked !== null
  })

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
    const attachments = await readAttachments(files, pdf).finally(() => setReading((count) => count - 1))
    if (attachments.length) attach(attachments)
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

  function attachResource(target: McpTarget) {
    return mcpRead(session.id, target.server, target.uri)
      .then((read) => {
        const { contexts, images } = resourceAttachments(
          target.server,
          findResource(resources, target) ?? { uri: target.uri, name: target.uri },
          read
        )
        if (!contexts.length && !images.length) toast.error("The resource is empty.")
        else attach([...unquoted(store.getState().drafts[session.id] ?? EMPTY_DRAFT, contexts), ...images])
      })
      .catch((error: unknown) => toast.error(error instanceof Error ? error.message : "Could not read the resource."))
  }

  const suggestions = listSuggestions(fileQuery === null ? [] : resourceSuggestions(resources, fileQuery))
  const palette = useSuggestionKeys(trigger, suggestions, choose, () => setDismissed(true))

  function updateText(text: string, position: number) {
    setDraft(session.id, { ...current(), text })
    setCursor(position)
    palette.reset()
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

  /** Back to the prompt after an attachment pick, or to Attach where focusing the prompt would raise the keyboard. */
  function returnFocus(event: Event) {
    event.preventDefault()
    if (!moveKeyboardTo(input.current)) attachTrigger.current?.focus()
  }

  function save() {
    return saveQueueEdit(session.id)
      .then((saved) => {
        if (saved) moveKeyboardTo(input.current)
      })
      .catch((error: unknown) => toast.error(error instanceof Error ? error.message : SAVE_FAILED))
  }

  /** The rendered draft a press already sent or acted on. A second press before the page redraws
   * finds it here and does nothing, rather than sending the prompt again, or the draft a send
   * brought back or left behind. */
  const actedOn = useRef<typeof draft | null>(null)

  function submit(action: SendAction = "next") {
    if (!sendable || reading > 0 || actedOn.current === draft) return
    if (queueEdit && !editGone) {
      if (ready) void save()
      return
    }
    if (ready && draft.text.trim() === QUEUE_COMMAND) {
      if (tray.current?.focus()) {
        actedOn.current = draft
        setDraft(session.id, { ...draft, text: "" })
      } else toast(NOTHING_QUEUED)
      return
    }
    if (action === "replace" && !lanes && defers) return
    const aside = ready ? sidePrompt(sideFeatures, expandedText(draft).text) : null
    if (aside) {
      actedOn.current = draft
      setDraft(session.id, { ...draft, text: "" })
      setCursor(0)
      openSidePrompt({ setBtwOpen, askBtw }, session.id, aside)
      return
    }
    const refusal = sendRefusal(store.getState(), session.id, draft)
    if (refusal) {
      toast.error(refusal)
      return
    }
    if (submitDraft(session.id, draft, SEND_DELIVERY[action])) {
      actedOn.current = draft
      if (queueEdit) cancelQueueEdit(session.id)
      setDismissed(true)
      setHistoryIndex(-1)
      setCursor(0)
      moveKeyboardTo(input.current)
    } else if (hasPrompt(draft)) toast.error(unsentText(running, draft.text))
  }

  function onKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (event.nativeEvent.isComposing || composing(event.nativeEvent, event.currentTarget)) return
    if (chips.onKeyDown(event)) return
    if (palette.onKeyDown(event)) return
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
        <SuggestionPopup {...palette.popup} kind={trigger.kind} error={filesError}
          status={trigger.kind === "mention" && resources?.connecting ? MCP_CONNECTING : undefined} />
      )}
      {queueEdit && (
        <p className="composer-editing" role="status" data-testid="queue-editing">
          <PencilIcon className="size-4 shrink-0" aria-hidden />
          {editGone ? EDIT_GONE : EDITING_QUEUED_WITH_KEY}
        </p>
      )}
      <Attachments
        sessionId={session.id}
        attachments={draft.attachments}
        remove={(id) =>
          setDraft(session.id, { ...draft, attachments: draft.attachments.filter((item) => item.id !== id) })
        }
        annotate={setAnnotating}
        inspect={(attachment) => setInspecting(attachment.id)}
      />
      <PendingReview key={session.id} sessionId={session.id} />
      {chips.editor}
      {inspected && (
        <AttachmentInspector
          key={inspected.id}
          sessionId={session.id}
          attachment={inspected}
          save={(attachment) => updateAttachment(session.id, attachment)}
          remove={() => {
            setDraft(session.id, { ...current(), attachments: current().attachments.filter((item) => item.id !== inspected.id) })
            moveKeyboardTo(input.current)
          }}
          close={() => setInspecting(null)}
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
          <Highlights ref={backdrop} text={draft.text} tokens={tokens} caret={chips.caret} />
          <Textarea
            ref={chipField}
            dir="auto"
            maxLength={MAX_TEXT_BYTES}
            value={draft.text}
            onChange={(event) => updateText(event.target.value, event.target.selectionStart)}
            onSelect={(event) => {
              chips.onSelect(event)
              setCursor(event.currentTarget.selectionStart)
            }}
            onPointerDown={chips.onPointerDown}
            onKeyDown={onKeyDown}
            onCopy={chips.onCopy}
            onCut={chips.onCut}
            onScroll={chips.onScroll}
            onCompositionStart={(event) => {
              event.currentTarget.dataset.composing = ""
            }}
            onCompositionEnd={(event) => {
              delete event.currentTarget.dataset.composing
            }}
            onBlur={() => {
              setDismissed(true)
              chips.onBlur()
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
              chips.onPaste(event)
            }}
            placeholder={
              locked ?? (queueEdit ? EDIT_PLACEHOLDER : defers ? DEFER_PLACEHOLDER : PROMPT_PLACEHOLDER)
            }
            className="composer-input border-0 bg-transparent p-1 shadow-none focus-visible:ring-2"
            data-testid="prompt"
            aria-label="Message"
            enterKeyHint="send"
            {...palette.field}
          />
          {chips.nodes}
        </div>
        <div className="mt-1 flex min-w-0 items-center gap-1">
          <input
            ref={upload}
            type="file"
            accept={IMAGE_TYPES.join(",")}
            multiple
            className="hidden"
            aria-label={ATTACH_IMAGES}
            onChange={(event) => {
              void readFiles([...(event.target.files ?? [])])
              event.target.value = ""
            }}
          />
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
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                ref={attachTrigger}
                type="button"
                variant="ghost"
                className="size-8 shrink-0 pointer-coarse:size-11"
                disabled={locked !== null}
                aria-label={ATTACH_LABEL}
                title={ATTACH_LABEL}
              >
                <PaperclipIcon />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent
              side="top"
              className="max-w-72"
              onCloseAutoFocus={(event) => {
                const picked = attachPick.current
                attachPick.current = null
                if (picked === "files") returnFocus(event)
                else if (picked === "mcp") event.preventDefault()
              }}
            >
              <DropdownMenuItem
                onSelect={() => {
                  attachPick.current = "files"
                  upload.current?.click()
                }}
              >
                <ImageIcon />
                {ATTACH_ITEMS.images}
              </DropdownMenuItem>
              <DropdownMenuItem
                disabled={!pdf}
                onSelect={() => {
                  attachPick.current = "files"
                  uploadPdf.current?.click()
                }}
              >
                <FileTextIcon />
                {pdf ? ATTACH_ITEMS.pdf : (
                  <span className="flex flex-col">
                    {ATTACH_ITEMS.pdf}
                    <span className="text-xs text-muted-foreground">{NEWER_SERVER}</span>
                  </span>
                )}
              </DropdownMenuItem>
              {mcp && (
                <DropdownMenuItem
                  onSelect={() => {
                    attachPick.current = "mcp"
                    setMcpOpen(true)
                  }}
                >
                  <PlugIcon />
                  {ATTACH_ITEMS.mcp}
                </DropdownMenuItem>
              )}
            </DropdownMenuContent>
          </DropdownMenu>
          <McpPicker
            open={mcpOpen}
            onOpenChange={setMcpOpen}
            listing={resources}
            pick={(target) => void attachResource(target)}
            onCloseAutoFocus={returnFocus}
          />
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
})
