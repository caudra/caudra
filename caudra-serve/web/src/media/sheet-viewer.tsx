import "@ironcalc/workbook/style.css"
import { darkThemeVariables, IronCalc, type Model } from "@ironcalc/workbook"
import type { SelectedView } from "@ironcalc/wasm"
import { MessageSquareQuoteIcon } from "lucide-react"
import { Component, memo, useCallback, useEffect, useId, useRef, useState, useSyncExternalStore, type ReactNode } from "react"
import { toast } from "sonner"

import { sessionTitle } from "#web/chat/chat-pane"
import { useResolvedTheme } from "#web/components/theme"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { useSnippetParser } from "#web/hooks/use-snippet-parser"
import { copyText } from "#web/lib/clipboard"
import { usePanel } from "#web/router"
import { WorkbenchDialog, type ActionDialog } from "#web/workbench/dialogs"
import { useAddToChat } from "#web/workbench/open"
import { worktreeRef } from "@/center/model"
import { textAttachment } from "@/composer/draft"
import { Refused } from "@/lib/api"
import { nodeOf } from "@/lib/node"
import { useKept } from "@/lib/use-kept"
import { mediaKey, type SheetMedia } from "@/media/model"
import { copyPath, freeCopyPath, loadWorkbook, rangeAt, rectAddress, saveWorkbook, sheetAddress, writeFileBytes, type CellRect, type LiveSheet, type SheetTarget } from "@/media/sheet"
import { sessionTarget } from "@/nodes/routing"
import { selectionBlock } from "@/sheet/ask"
import { writingTurn } from "@/sheet/changes"
import { agentEditing, type SheetFile } from "@/sheet/editing"
import { revertCheck, revertTurn, type Revert } from "@/sheet/revert"
import { useApp } from "@/store"
import { EVERY_SESSION } from "@/store/send-gate"
import { mediaError, mediaRequest } from "./client"
import { useMediaSession, useMediaTarget, useMediaWorktree, useMediaWorktreeKey } from "./context"
import { SheetChanges } from "./sheet-changes"
import { remeasure, reveal, selection, sheetCells } from "./sheet-engine"
import { sharedEngine, stopping } from "./sheet-faults"
import { gated, settingRefused, type Refusal } from "./sheet-gate"
import { SheetGrid } from "./sheet-grid"
import { SheetNotes, type NotesHost } from "./sheet-notes"
import { ViewEngine } from "./sheet-instance"
import { forgetStop, hold, release, rememberStop, settle, stoppedBefore } from "./sheet-stops"
import { keptEdits, SheetSaver, type SaveState, type Unsaved, type WriteSheet } from "./sheet-saver"
import {
  AGENT_EDITING,
  ASK_ABOUT_SELECTION,
  CHANGED_ON_DISK,
  COPY_DESCRIPTION,
  COPY_FORMULA,
  DISCARD,
  DISCARD_DESCRIPTION,
  DISCARD_TITLE,
  DISMISS,
  FORMULA_REFUSED,
  KEPT_CHANGED,
  KEPT_COPY_DESCRIPTION,
  KEPT_HINT,
  KEPT_NOT_SAVED,
  LOADING_WORKBOOK,
  NOT_ATTACHED,
  NOT_OPENED,
  NOT_SAVED,
  ON_A_PHONE,
  OPEN,
  OPEN_ANYWAY,
  READ_ONLY,
  READ_ONLY_COPY,
  RELOAD,
  RELOAD_DESCRIPTION,
  RELOAD_TITLE,
  RETRY,
  REVERT,
  REVERT_DESCRIPTION,
  REVERT_REFUSED,
  REVERT_TITLE,
  SAVE_AS_COPY,
  SAVE_COPY,
  SAVE_REFUSED,
  SAVED,
  SAVING,
  SHOWN_WITHOUT,
  STOP,
  STOPPED,
  STOPPED_BEFORE,
  STOPPED_DESCRIPTION,
  STOPPED_LOST,
  STOPPED_PAGE,
  STOPPED_RELOAD,
  STORED_VERSION,
  UNNOTED,
  UNSAVED,
  WOULD_LOSE,
  cellsName,
  editsKept,
} from "./sheet-words"

/** How long a view waits after its file changes before it reloads, so a burst of writes reloads it
 * once. */
export const RELOAD_DELAY_MS = 300
const LANGUAGE = "en"
const PRECONDITION_FAILED = 412
const NO_PATHS: ReadonlySet<string> = new Set()
/** Resolves in a later task, by which Chromium has taken the page storage writes made before. */
function nextTask(): Promise<void> {
  const { port1, port2 } = new MessageChannel()
  return new Promise((resolve) => {
    port1.onmessage = () => {
      port1.close()
      resolve()
    }
    port2.postMessage(null)
  })
}
/** IronCalc, drawn again only when its props change: each draw starts it on an empty editing
 * state, which closes the cell a person is typing in and drops what they typed. */
const Engine = memo(IronCalc)

type Shown = { key: string; serial: number; model: Model; hash: string; dropped: string; saveRefused: string; readOnly: string }
/** A version of the workbook the view did not open, as it stopped an engine before. */
type Held = { key: string; held: string }
type Loaded = Shown | Held | { key: string; error: string }

let loads = 0
/** Numbers the holds that going views put on prompts, so a view's second hold never replaces its
 * first. */
let holds = 0
/** Every live view in the page, which hears of each save any of them makes: the file, by node and
 * absolute path, and the hash it has since. */
const pageSaves = new Set<(file: string, hash: string) => void>()

/** A workbook in IronCalc, with the cells the call left shown while it loads. A `live` workbook is
 * the file as it is on disk: the view saves the person's edits to it, tells `onEdit` once it holds
 * edits the file lacks, and reloads the file when it changes. Any other workbook is read-only. The
 * view says why the server would refuse to save the workbook it loaded, for a live one until a save
 * goes through. While not `shown`, the view keeps the workbook and its edits but draws no grid.
 *
 * Beside the grid, the view lists the changes of the latest turn that wrote the workbook, or, for a
 * stored version, of the turn that left it, and a live view offers to revert them. Ask about
 * selection attaches the selected cells to the chat. With `notes`, the worktree that holds a live
 * workbook, the view also keeps notes on ranges of its cells.
 *
 * The view runs IronCalc on an engine of its own. Once that engine stops, as when a formula runs it
 * out of stack, the view says so in place of the grid and offers to load the file again on a new
 * one, while every other view goes on. Once the engine every view shares stops, all of them say so.
 * The page remembers the version of the workbook that stopped the view's engine, and a view that
 * loads it again, as when the page restores the tab after a reload, opens it only once asked. */
export default function SheetViewer({
  item,
  live = null,
  shown = true,
  onEdit,
  notes,
}: {
  item: SheetMedia
  live?: LiveSheet | null
  shown?: boolean
  onEdit?: () => void
  notes?: NotesHost
}) {
  const worktree = useMediaWorktree()
  const treeKey = useMediaWorktreeKey()
  const { node, instance } = useMediaTarget()
  const session = useMediaSession()
  const { sessionId } = usePanel()
  const addToChat = useAddToChat()
  const theme = useResolvedTheme()
  const phone = usePhoneLayout()
  const parser = useSnippetParser()
  const stop = useApp((state) => state.stop)
  const openFile = useApp((state) => state.openFile)
  const flushBeforeSend = useApp((state) => state.flushBeforeSend)
  const editor = useApp((state) => (live ? agentEditing(state.sessions, { path: live.path, node: live.file.node }, parser) : null))
  const shownFile: SheetFile | null = live ? { path: live.path, node: live.file.node } : item.path !== undefined && item.source.type === "media" ? { path: item.path, node: item.source.node } : null
  const version = live === null && item.source.type === "media" ? item.source.sha256 : null
  const writes = useApp(
    useKept((state) => {
      const found = shownFile && writingTurn(state.sessions, shownFile, session ?? sessionId, version)
      return found && { ...found, ...sessionTarget(state, found.session), title: sessionTitle(state.sessions[found.session]) }
    })
  )
  const opened: SheetMedia = live ? { ...item, source: live.file } : item
  const key = mediaKey(opened)
  const [saver] = useState(() => new SheetSaver())
  const save = useSyncExternalStore(saver.subscribe, saver.state)
  const file = live === null ? null : pageKey(live)
  const kept = useSyncExternalStore(keptEdits.subscribe, keptEdits.all).find((entry) => entry.file === file)
  const [attempt, setAttempt] = useState(0)
  const [reloads, setReloads] = useState(0)
  const [loaded, setLoaded] = useState<Loaded | null>(null)
  const [root, setRoot] = useState<HTMLDivElement | null>(null)
  const [action, setAction] = useState<ActionDialog | null>(null)
  const [refusal, setRefusal] = useState<Refusal | null>(null)
  const [stopped, setStopped] = useState(false)
  const [unnoted, setUnnoted] = useState(false)
  const sharedStopped = useSyncExternalStore(sharedEngine.subscribe, sharedEngine.stopped)
  const engine = useRef<Promise<ViewEngine> | null>(null)
  /** The workbook the view last handed its engine, by file and version, and whether its saver took
   * it from the engine. */
  const opening = useRef<{ file: string; hash: string; saving: boolean } | null>(null)
  const last = useRef<Shown | null>(null)
  const forced = useRef(false)
  const delay = useRef<ReturnType<typeof setTimeout>>(undefined)
  const gateKey = useId()
  const noteKey = useId()
  /** What the view's note names: the workbook its engine holds, by file and version. */
  const noteNames = useRef<{ file: string; hash: string } | null>(null)
  const current = loaded?.key === key ? loaded : null
  const workbook = current !== null && "model" in current ? current : null
  const halted = stopped || sharedStopped
  const model = halted ? null : (workbook?.model ?? null)
  const editing = !halted && workbook !== null && live !== null && !phone && !workbook.dropped && !workbook.readOnly
  const locked = editor !== null
  const editable = editing && !locked
  const disk = model === null ? null : (live?.hash ?? null)
  const target = (): SheetTarget => ({ tree: worktree(), node, instance, session })
  /** The workbook the view shows, as the page remembers the ones that stopped an engine. */
  const bookFile = () => (live ? pageKey(live) : (item.path ?? item.title))

  /** The version of the workbook the view's engine holds: the one it last saved, or else opened,
   * as it is while the engine opens it. */
  const heldVersion = useCallback(() => (opening.current?.saving && saver.version) || opening.current?.hash, [saver])

  /** Stops the view on its engine's fault. The fault can come while IronCalc draws, when React takes
   * no update to another component, and no save or poll runs before the next microtask. */
  const halt = useCallback(() => {
    queueMicrotask(() => {
      const hash = heldVersion()
      if (opening.current && hash) rememberStop(opening.current.file, hash)
      saver.halt()
      setStopped(true)
    })
  }, [saver, heldVersion])

  /** Notes that the view's engine holds the version `hash` of the workbook `file`, and says so while
   * page storage refuses the note, as when the page writes it back. */
  const note = (file: string, hash: string) => hold(noteKey, file, hash, (taken) => setUnnoted(!taken))

  /** Writes the view's note as `noteNames` names it, or takes it away. */
  const renote = () => (noteNames.current ? note(noteNames.current.file, noteNames.current.hash) : release(noteKey))

  /** Starts the view's engine, unless it has one. A start that failed is tried again by the next load. */
  const startEngine = () => {
    engine.current ??= ViewEngine.start(halt).catch((error: unknown) => {
      engine.current = null
      throw error
    })
    return engine.current
  }

  useEffect(() => {
    if (halted) return
    const controller = new AbortController()
    const previous = last.current?.key === key ? last.current : null
    const where = target()
    const book = bookFile()
    loadWorkbook(opened, where, mediaRequest, controller.signal)
      .then(async (loaded) => {
        await settle()
        return { loaded, started: stoppedBefore(book, loaded.hash) ? null : await startEngine() }
      })
      .then(async ({ loaded: { bytes, hash, dropped, saveRefused, readOnly }, started }) => {
        if (controller.signal.aborted) return
        if (previous !== null && !forced.current && (!saver.clean() || hash === saver.version)) return
        forced.current = false
        if (started === null) {
          setLoaded({ key, held: hash })
          return
        }
        const taken = saver.taken()
        note(book, hash)
        await nextTask()
        if (controller.signal.aborted) return renote()
        if (previous !== null && saver.taken() !== taken) return renote()
        opening.current = { file: book, hash, saving: false }
        const next = gated(started.open(bytes, LANGUAGE), setRefusal)
        if (previous !== null) keepView(next, previous.model.getSelectedView())
        if (live) {
          saver.adopt(next, hash, liveWrite(live, where, saver))
          opening.current.saving = true
        }
        setLoaded({ key, serial: ++loads, model: next, hash, dropped, saveRefused, readOnly })
      })
      .catch((error: unknown) => {
        if (!stopping(error)) renote()
        if (!controller.signal.aborted) setLoaded({ key, error: mediaError(error) })
      })
    return () => controller.abort()
  }, [key, attempt, reloads, halted, treeKey, worktree, node, instance, session])

  useEffect(() => {
    last.current = workbook
  }, [workbook])

  /** Opens the file at `path` in the worktree that holds the view's file, while the page knows it. */
  const openerOf = (path: string) => {
    const worktreeId = live?.file.worktreeId
    if (live === null || worktreeId === undefined) return undefined
    return () => openFile(worktreeRef({ node: nodeOf(live.file), instance: live.file.instance, worktree: worktreeId }), path)
  }

  /** Keeps the edits the file did not take as the view went, for the file's next view to offer, and
   * says so. */
  const keep = (unsaved: Unsaved) => {
    if (live === null) return
    keptEdits.keep({ ...unsaved, file: pageKey(live) })
    const open = openerOf(live.file.path)
    toast.error(editsKept(item.title), { description: KEPT_HINT, action: open && { label: OPEN, onClick: open } })
  }

  /** Holds every prompt, and asks before the page is left, until the save `released` waits for
   * ends, then keeps the edits the file did not take. */
  const holdUntilSaved = (released: Promise<Unsaved | null>) => {
    const unregister = flushBeforeSend(EVERY_SESSION, `${gateKey}:${++holds}`, () =>
      released.then((unsaved) => {
        if (unsaved) throw new Error(unsavedReason(item.title, unsaved.error))
      })
    )
    const stay = (event: BeforeUnloadEvent) => event.preventDefault()
    window.addEventListener("beforeunload", stay)
    void released.then((unsaved) => {
      unregister()
      window.removeEventListener("beforeunload", stay)
      if (unsaved) keep(unsaved)
    })
  }

  useEffect(() => {
    if (model === null) return
    return () => {
      const released = saver.release(model)
      model.free()
      if (released) holdUntilSaved(released)
    }
  }, [model, saver])

  useEffect(() => {
    saver.setEditable(editable)
  }, [saver, editable])

  const reloadSoon = useCallback(() => {
    clearTimeout(delay.current)
    delay.current = setTimeout(() => {
      if (saver.clean()) setReloads((count) => count + 1)
    }, RELOAD_DELAY_MS)
  }, [saver])
  const reloadNow = () => {
    clearTimeout(delay.current)
    forced.current = true
    setReloads((count) => count + 1)
  }
  /** Loads the version `hash` of the workbook though it stopped an engine before. */
  const openAnyway = (hash: string) => {
    forgetStop(bookFile(), hash)
    reloadNow()
  }
  /** Loads the file again on a new engine, in place of the one that stopped. */
  const restart = () => {
    const hash = heldVersion()
    if (opening.current && hash) forgetStop(opening.current.file, hash)
    engine.current = null
    last.current = null
    setLoaded(null)
    setStopped(false)
    reloadNow()
  }
  useEffect(() => () => clearTimeout(delay.current), [])

  const heldHash = model === null ? undefined : heldVersion()
  useEffect(() => {
    noteNames.current = heldHash !== undefined && opening.current !== null ? { file: opening.current.file, hash: heldHash } : null
    renote()
  }, [heldHash])
  useEffect(() => () => release(noteKey), [noteKey])

  const showing = workbook !== null
  useEffect(() => {
    if (sharedStopped && showing && !stopped) halt()
  }, [sharedStopped, showing, stopped, halt])

  /** The version the view kept from its engine, which it checks again once the file moves on. */
  const heldBack = current !== null && "held" in current ? current.held : null
  const onDisk = live?.hash
  useEffect(() => {
    if (heldBack !== null && onDisk !== undefined && onDisk !== heldBack) reloadSoon()
  }, [heldBack, onDisk, reloadSoon])

  const heard = useCallback(
    (hash: string) => {
      if (!saver.knows(hash)) reloadSoon()
    },
    [saver, reloadSoon]
  )

  useEffect(() => {
    if (disk !== null) heard(disk)
  }, [disk, heard])

  useEffect(() => {
    if (file === null) return
    const hear = (saved: string, hash: string) => {
      if (saved === file) heard(hash)
    }
    pageSaves.add(hear)
    return () => {
      pageSaves.delete(hear)
    }
  }, [file, heard])

  const wasLocked = useRef(locked)
  useEffect(() => {
    if (wasLocked.current && !locked) reloadSoon()
    wasLocked.current = locked
  }, [locked, reloadSoon])

  const holding = save.status !== "saved"
  /** Whether the view may hold edits the file lacks, counting those made since the saver last
   * asked the engine for them. */
  const guarded = editing || holding
  useEffect(() => {
    if (!guarded) return
    return flushBeforeSend(EVERY_SESSION, gateKey, () =>
      saver.save().catch((error: unknown) => {
        throw new Error(unsavedReason(item.title, error))
      })
    )
  }, [guarded, flushBeforeSend, gateKey, saver, item.title])

  useEffect(() => {
    if (holding) onEdit?.()
  }, [holding, onEdit])

  useEffect(() => {
    if (!guarded) return
    const warn = (event: BeforeUnloadEvent) => {
      if (saver.clean()) return
      void saver.save().catch(() => {})
      event.preventDefault()
    }
    window.addEventListener("beforeunload", warn)
    return () => window.removeEventListener("beforeunload", warn)
  }, [guarded, saver])

  useEffect(() => {
    if (root === null) return
    const resized = new ResizeObserver(remeasure)
    resized.observe(root)
    return () => resized.disconnect()
  }, [root])

  const select = (sheet: string | null, rect: CellRect) => {
    if (model !== null) reveal(model, root, sheet, rect)
  }

  const go = (range: string) => {
    const at = rangeAt(range)
    if (at !== null) select(at.sheet, at.rect)
  }

  const selected = () => {
    if (model === null) return null
    const { sheet, rect } = selection(model)
    return sheetAddress(sheet, rectAddress(rect))
  }

  const ask = async () => {
    if (model === null) return
    const { index, sheet, rect } = selection(model)
    const block = selectionBlock(live?.path ?? item.path ?? item.title, sheet, rect, sheetCells(model, index))
    const name = cellsName(item.title, sheetAddress(sheet, rectAddress(rect)))
    if (!saver.clean()) {
      try {
        await saver.save()
      } catch (error) {
        toast.error(`${NOT_ATTACHED}: ${unsavedReason(item.title, error)}`)
        return
      }
    }
    addToChat({ ...textAttachment(block), name })
  }

  const confirmRevert = (chosen: Revert) => {
    if (live === null || writes === null) return
    const where = target()
    setAction({
      title: REVERT_TITLE,
      description: REVERT_DESCRIPTION,
      action: REVERT,
      destructive: true,
      run: async () => {
        const hash = await revertTurn(chosen, writes, mediaRequest, (bytes, expected) => writeFileBytes(live.file, where, bytes, expected, mediaRequest)).catch((error: unknown) => {
          throw changedOnDisk(error) ? new Error(REVERT_REFUSED) : error
        })
        for (const hear of pageSaves) hear(pageKey(live), hash)
      },
    })
  }

  /** Asks where beside the file a copy of the workbook `bytes` gives goes, under `description`,
   * writes it there as a new file, then runs `done`. */
  const saveCopy = (bytes: () => Uint8Array<ArrayBuffer>, description: string, done: () => void) => {
    if (live === null) return
    const where = target()
    void freeCopyPath(live.file, where, mediaRequest)
      .catch(() => copyPath(live.file.path, NO_PATHS))
      .then((suggested) =>
        setAction({
          title: SAVE_AS_COPY,
          description,
          action: SAVE_COPY,
          initial: suggested,
          run: async (value) => {
            const path = value.trim()
            await saveWorkbook({ ...live.file, path }, where, bytes(), null, mediaRequest)
            const open = openerOf(path)
            toast.success(`Saved ${path}`, open && { action: { label: OPEN, onClick: open } })
            done()
          },
        })
      )
  }

  const status = halted
    ? STOPPED
    : current === null
      ? LOADING_WORKBOOK
      : "held" in current
        ? NOT_OPENED
      : "error" in current
        ? current.error
        : current.readOnly
          ? READ_ONLY_COPY
          : current.dropped
          ? `${SHOWN_WITHOUT} ${current.dropped}${live !== null && !phone ? `. ${WOULD_LOSE}` : ""}`
          : live === null
            ? item.source.type === "media"
              ? STORED_VERSION
              : READ_ONLY
            : phone
              ? ON_A_PHONE
              : locked
                ? AGENT_EDITING
                : savedText(save)
  const revert = writes === null || live === null || model === null ? null : revertCheck(writes.outputs, { phone, agent: locked, unsaved: holding, disk: saver.version || null })
  const saveRefused = workbook !== null && !workbook.readOnly && (live === null || saver.version === workbook.hash) ? workbook.saveRefused : ""
  const noted = notes !== undefined && live !== null
  return (
    <section className="@container flex min-h-0 flex-1 flex-col" aria-label={item.title} data-testid="sheet-viewer">
      <div className="media-toolbar">
        <span className="min-w-0 flex-1 truncate px-1 text-xs" role="status">
          {status}
        </span>
        {current !== null && "error" in current && (
          <button className="media-action" onClick={() => setAttempt((count) => count + 1)}>
            {RETRY}
          </button>
        )}
        {editing && save.status === "failed" && (
          <button className="media-action" onClick={() => void saver.save().catch(() => {})}>
            {RETRY}
          </button>
        )}
        {editing && editor !== null && (
          <button className="media-action" onClick={() => stop(editor)}>
            {STOP}
          </button>
        )}
        {model !== null && (
          <button className="media-action" disabled={!sessionId} onClick={() => void ask().catch((error: unknown) => toast.error(mediaError(error)))}>
            <MessageSquareQuoteIcon className="size-4" />
            {ASK_ABOUT_SELECTION}
          </button>
        )}
      </div>
      {unnoted && model !== null && (
        <p role="note" className="shrink-0 border-b px-3 py-2 text-xs text-muted-foreground" data-testid="sheet-unnoted">
          {UNNOTED}
        </p>
      )}
      {workbook?.readOnly && (
        <p role="alert" className="shrink-0 border-b bg-muted px-3 py-2 text-xs" data-testid="sheet-read-only">
          {workbook.readOnly}
        </p>
      )}
      {refusal && (
        <div role="alert" className="shrink-0 border-b bg-muted px-3 py-2 text-xs" data-testid="sheet-formula-refused">
          <p>{"setting" in refusal ? `${settingRefused(refusal.setting)}.` : `${FORMULA_REFUSED} ${refusal.reason}.`}</p>
          <div className="flex flex-wrap">
            {"text" in refusal && (
              <button className="media-action" onClick={() => void copyText(refusal.text).catch((error: unknown) => toast.error(mediaError(error)))}>
                {COPY_FORMULA}
              </button>
            )}
            <button className="media-action" onClick={() => setRefusal(null)}>
              {DISMISS}
            </button>
          </div>
        </div>
      )}
      {saveRefused && (
        <p role="alert" className="shrink-0 border-b bg-muted px-3 py-2 text-xs" data-testid="sheet-save-refused">
          {`${SAVE_REFUSED} ${saveRefused}.`}
        </p>
      )}
      {save.status === "conflict" && (
        <HeldEdits
          testId="sheet-conflict"
          reason={conflictText(save.error)}
          copy={() => {
            if (model !== null) saveCopy(() => new Uint8Array(model.toBytes()), COPY_DESCRIPTION, reloadNow)
          }}
          drop={{ title: RELOAD_TITLE, description: RELOAD_DESCRIPTION, action: RELOAD, destructive: true, run: async () => reloadNow() }}
          confirm={setAction}
        />
      )}
      {kept && (
        <HeldEdits
          testId="sheet-kept"
          reason={keptText(kept.error)}
          copy={() => saveCopy(() => kept.bytes, KEPT_COPY_DESCRIPTION, () => keptEdits.drop(kept))}
          drop={{ title: DISCARD_TITLE, description: DISCARD_DESCRIPTION, action: DISCARD, destructive: true, run: async () => keptEdits.drop(kept) }}
          confirm={setAction}
        />
      )}
      <div className="flex min-h-0 flex-1 flex-col @2xl:flex-row">
        {halted ? (
          <div role="alert" className="media-placeholder flex flex-1 flex-col items-center justify-center gap-2 text-center" data-testid="sheet-stopped">
            <p>{[STOPPED_DESCRIPTION, live !== null && save.status === "stopped" && STOPPED_LOST, sharedStopped ? STOPPED_PAGE : STOPPED_RELOAD].filter(Boolean).join(" ")}</p>
            {!sharedStopped && (
              <button className="media-action" onClick={restart}>
                {RELOAD}
              </button>
            )}
          </div>
        ) : current !== null && "held" in current ? (
          <div role="alert" className="media-placeholder flex flex-1 flex-col items-center justify-center gap-2 text-center" data-testid="sheet-held">
            <p>{STOPPED_BEFORE}</p>
            <button className="media-action" onClick={() => openAnyway(current.held)}>
              {OPEN_ANYWAY}
            </button>
          </div>
        ) : workbook ? (
          <div ref={setRoot} className="relative min-h-0 min-w-0 flex-1 overflow-hidden">
            {root && shown && (
              <EngineBoundary key={`${workbook.serial}:${theme}:${editable}`} onFault={halt}>
                <Engine model={workbook.model} rootContainer={root} canEdit={editable} themeVariables={theme === "dark" ? darkThemeVariables : undefined} />
              </EngineBoundary>
            )}
          </div>
        ) : item.preview ? (
          <div className="min-h-0 min-w-0 flex-1 overflow-auto p-2">
            <SheetGrid preview={item.preview} />
          </div>
        ) : (
          <p className="media-placeholder flex-1">{item.title}</p>
        )}
        {(writes !== null || noted) && (
          <div className="flex max-h-[45%] shrink-0 flex-col overflow-y-auto border-t @2xl:max-h-none @2xl:w-72 @2xl:border-t-0 @2xl:border-l" data-testid="sheet-side">
            {writes !== null && <SheetChanges writes={writes} title={writes.title} revert={revert} onRevert={confirmRevert} select={select} />}
            {noted && <SheetNotes host={notes} path={live.file.path} hash={live.hash} selected={selected} go={go} />}
          </div>
        )}
      </div>
      {action && <WorkbenchDialog action={action} close={() => setAction(null)} />}
    </section>
  )
}

/** Keeps an engine that stopped while IronCalc drew from it from taking the page down with it:
 * draws nothing and tells `onFault`. Any other error goes on up. */
class EngineBoundary extends Component<{ onFault: () => void; children: ReactNode }, { failed: unknown }> {
  state = { failed: null }

  static getDerivedStateFromError(failed: unknown) {
    return { failed }
  }

  componentDidCatch(error: unknown) {
    if (stopping(error)) this.props.onFault()
  }

  render() {
    const { failed } = this.state
    if (failed === null) return this.props.children
    if (stopping(failed)) return null
    throw failed
  }
}

/** Edits the file lacks and why, with Save as copy, and `drop`, which lets them go once the person
 * confirms it. */
function HeldEdits({ testId, reason, copy, drop, confirm }: { testId: string; reason: string; copy: () => void; drop: ActionDialog; confirm: (dialog: ActionDialog) => void }) {
  return (
    <div role="alert" className="shrink-0 border-b bg-muted px-3 py-2 text-xs" data-testid={testId}>
      <p>{reason}</p>
      <div className="flex flex-wrap">
        <button className="media-action" onClick={copy}>
          {SAVE_AS_COPY}
        </button>
        <button className="media-action" onClick={() => confirm(drop)}>
          {drop.action}
        </button>
      </div>
    </div>
  )
}

/** Selects on `model` what `view` selected, scrolled as it was, while `model` still has that sheet. */
function keepView(model: Model, { sheet, row, column, range, top_row, left_column }: SelectedView) {
  if (sheet >= model.getWorksheetsProperties().length) return
  model.setSelectedSheet(sheet)
  model.setSelectedCell(row, column)
  model.setSelectedRange(...range)
  model.setTopLeftVisibleCell(top_row, left_column)
}

function pageKey({ file, path }: LiveSheet): string {
  return `${nodeOf(file)}\n${path}`
}

/** Saves the workbook over `live` through `where`, and tells the page's other views of the file
 * what it wrote once `saver` knows it. */
function liveWrite(live: LiveSheet, where: SheetTarget, saver: SheetSaver): WriteSheet {
  return async (bytes, base) => {
    const hash = await saveWorkbook(live.file, where, bytes, base, mediaRequest)
    saver.know(hash)
    for (const hear of pageSaves) hear(pageKey(live), hash)
    return hash
  }
}

function savedText(save: SaveState): string {
  switch (save.status) {
    case "saved":
      return SAVED
    case "unsaved":
      return UNSAVED
    case "saving":
      return SAVING
    case "stopped":
      return STOPPED
    case "conflict":
      return NOT_SAVED
    case "failed":
      return `${NOT_SAVED}: ${mediaError(save.error)}`
  }
}

function changedOnDisk(error: unknown): boolean {
  return error instanceof Refused && error.status === PRECONDITION_FAILED
}

function conflictText(error: unknown): string {
  return changedOnDisk(error) ? CHANGED_ON_DISK : mediaError(error)
}

/** Why the file lacks the edits a closed view of it kept. */
function keptText(error: unknown): string {
  return changedOnDisk(error) ? KEPT_CHANGED : `${KEPT_NOT_SAVED}: ${mediaError(error)}`
}

/** Why a prompt waits in vain for the edits to the workbook `title`, as the chat says it. */
function unsavedReason(title: string, error: unknown): string {
  return changedOnDisk(error) ? `${title} changed on disk since it was opened` : `${title}: ${mediaError(error)}`
}
