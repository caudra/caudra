import "@ironcalc/workbook/style.css"
import { darkThemeVariables, init, IronCalc, Model } from "@ironcalc/workbook"
import type { SelectedView } from "@ironcalc/wasm"
import { useCallback, useEffect, useId, useRef, useState, useSyncExternalStore } from "react"
import { toast } from "sonner"

import { useResolvedTheme } from "#web/components/theme"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { useSnippetParser } from "#web/hooks/use-snippet-parser"
import { WorkbenchDialog, type ActionDialog } from "#web/workbench/dialogs"
import { worktreeRef } from "@/center/model"
import { Refused } from "@/lib/api"
import { nodeOf } from "@/lib/node"
import { mediaKey, type SheetMedia } from "@/media/model"
import { copyPath, freeCopyPath, loadWorkbook, saveWorkbook, type LiveSheet, type SheetTarget } from "@/media/sheet"
import { agentEditing } from "@/sheet/editing"
import { useApp } from "@/store"
import { EVERY_SESSION } from "@/store/send-gate"
import { mediaError, mediaRequest } from "./client"
import { useMediaSession, useMediaTarget, useMediaWorktree, useMediaWorktreeKey } from "./context"
import { SheetGrid } from "./sheet-grid"
import { SheetSaver, type SaveState, type WriteSheet } from "./sheet-saver"

export const LOADING_WORKBOOK = "Loading workbook…"
export const READ_ONLY = "Read-only"
export const STORED_VERSION = "Read-only: a stored version"
export const ON_A_PHONE = "Read-only on a phone"
export const SHOWN_WITHOUT = "Shown without"
export const WOULD_LOSE = "Read-only, since a save would lose them"
export const AGENT_EDITING = "Agent is editing"
export const STOP = "Stop"
export const SAVED = "Saved"
export const UNSAVED = "Unsaved edits"
export const SAVING = "Saving…"
export const NOT_SAVED = "Not saved"
export const CHANGED_ON_DISK = "The file changed on disk, so your edits here are not saved."
export const SAVE_AS_COPY = "Save as copy"
export const SAVE_COPY = "Save copy"
export const COPY_DESCRIPTION = "Your edits go to a new file beside this one. This view then shows the file on disk."
export const RELOAD = "Reload"
export const RELOAD_TITLE = "Reload from disk?"
export const RELOAD_DESCRIPTION = "Your unsaved edits will be replaced by the file on disk."
export const RETRY = "Retry"
export const OPEN = "Open"
/** How long a view waits after its file changes before it reloads, so a burst of writes reloads it
 * once. */
export const RELOAD_DELAY_MS = 300
const LANGUAGE = "en"
const PRECONDITION_FAILED = 412
const NO_PATHS: ReadonlySet<string> = new Set()

type Shown = { key: string; serial: number; model: Model; dropped: string }
type Loaded = Shown | { key: string; error: string }

let engine: Promise<unknown> | null = null
let loads = 0
/** Every live view in the page, which hears of each save any of them makes: the file, by node and
 * absolute path, and the hash it has since. */
const pageSaves = new Set<(file: string, hash: string) => void>()

/** Loads the engine once per page. A load that failed is tried again by the next viewer. */
function startEngine(): Promise<unknown> {
  engine ??= init().catch((error: unknown) => {
    engine = null
    throw error
  })
  return engine
}

/** A workbook in IronCalc, with the cells the call left shown while it loads. A `live` workbook is
 * the file as it is on disk: the view saves the person's edits to it, tells `onEdit` once it holds
 * edits the file lacks, and reloads the file when it changes. Any other workbook is read-only.
 * While not `shown`, the view keeps the workbook and its edits but draws no grid. */
export default function SheetViewer({ item, live = null, shown = true, onEdit }: { item: SheetMedia; live?: LiveSheet | null; shown?: boolean; onEdit?: () => void }) {
  const worktree = useMediaWorktree()
  const treeKey = useMediaWorktreeKey()
  const { node, instance } = useMediaTarget()
  const session = useMediaSession()
  const theme = useResolvedTheme()
  const phone = usePhoneLayout()
  const parser = useSnippetParser()
  const stop = useApp((state) => state.stop)
  const openFile = useApp((state) => state.openFile)
  const flushBeforeSend = useApp((state) => state.flushBeforeSend)
  const editor = useApp((state) => (live ? agentEditing(state.sessions, { path: live.path, node: live.file.node }, parser) : null))
  const opened: SheetMedia = live ? { ...item, source: live.file } : item
  const key = mediaKey(opened)
  const [saver] = useState(() => new SheetSaver())
  const save = useSyncExternalStore(saver.subscribe, saver.state)
  const file = live === null ? null : pageKey(live)
  const [attempt, setAttempt] = useState(0)
  const [reloads, setReloads] = useState(0)
  const [loaded, setLoaded] = useState<Loaded | null>(null)
  const [root, setRoot] = useState<HTMLDivElement | null>(null)
  const [action, setAction] = useState<ActionDialog | null>(null)
  const last = useRef<Shown | null>(null)
  const forced = useRef(false)
  const delay = useRef<ReturnType<typeof setTimeout>>(undefined)
  const gateKey = useId()
  const current = loaded?.key === key ? loaded : null
  const workbook = current !== null && "model" in current ? current : null
  const model = workbook?.model ?? null
  const editing = workbook !== null && live !== null && !phone && !workbook.dropped
  const locked = editor !== null
  const editable = editing && !locked
  const disk = model === null ? null : (live?.hash ?? null)
  const target = (): SheetTarget => ({ tree: worktree(), node, instance, session })

  useEffect(() => {
    const controller = new AbortController()
    const previous = last.current?.key === key ? last.current : null
    const where = target()
    Promise.all([startEngine(), loadWorkbook(opened, where, mediaRequest, controller.signal)])
      .then(([, { bytes, hash, dropped }]) => {
        if (controller.signal.aborted) return
        if (previous !== null && !forced.current && (!saver.clean() || hash === saver.version)) return
        forced.current = false
        const next = Model.fromBytes(bytes, LANGUAGE)
        if (previous !== null) keepView(next, previous.model.getSelectedView())
        if (live) saver.adopt(next, hash, liveWrite(live, where, saver))
        setLoaded({ key, serial: ++loads, model: next, dropped })
      })
      .catch((error: unknown) => {
        if (!controller.signal.aborted) setLoaded({ key, error: mediaError(error) })
      })
    return () => controller.abort()
  }, [key, attempt, reloads, treeKey, worktree, node, instance, session])

  useEffect(() => {
    last.current = workbook
  }, [workbook])

  useEffect(() => {
    if (model === null) return
    return () => {
      saver.release(model)
      model.free()
    }
  }, [model, saver])

  useEffect(() => {
    saver.editable = editable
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
  useEffect(() => () => clearTimeout(delay.current), [])

  const heard = useCallback(
    (hash: string) => {
      if (saver.knows(hash)) return
      saver.know(hash)
      reloadSoon()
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
  useEffect(() => {
    if (!holding) return
    return flushBeforeSend(EVERY_SESSION, gateKey, () =>
      saver.save().catch((error: unknown) => {
        throw new Error(unsavedReason(item.title, error))
      })
    )
  }, [holding, flushBeforeSend, gateKey, saver, item.title])

  useEffect(() => {
    if (holding) onEdit?.()
  }, [holding, onEdit])

  useEffect(() => {
    if (!holding) return
    const warn = (event: BeforeUnloadEvent) => {
      void saver.save().catch(() => {})
      event.preventDefault()
    }
    window.addEventListener("beforeunload", warn)
    return () => window.removeEventListener("beforeunload", warn)
  }, [holding, saver])

  const saveCopy = () => {
    if (live === null || model === null) return
    const where = target()
    void freeCopyPath(live.file, where, mediaRequest)
      .catch(() => copyPath(live.file.path, NO_PATHS))
      .then((suggested) =>
        setAction({
          title: SAVE_AS_COPY,
          description: COPY_DESCRIPTION,
          action: SAVE_COPY,
          initial: suggested,
          run: async (value) => {
            const path = value.trim()
            await saveWorkbook({ ...live.file, path }, where, new Uint8Array(model.toBytes()), null, mediaRequest)
            const { worktreeId } = live.file
            const open = worktreeId === undefined ? undefined : () => openFile(worktreeRef({ node: nodeOf(live.file), instance: live.file.instance, worktree: worktreeId }), path)
            toast.success(`Saved ${path}`, open && { action: { label: OPEN, onClick: open } })
            reloadNow()
          },
        })
      )
  }

  const status =
    current === null
      ? LOADING_WORKBOOK
      : "error" in current
        ? current.error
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
  return (
    <section className="flex min-h-0 flex-1 flex-col" aria-label={item.title} data-testid="sheet-viewer">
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
      </div>
      {save.status === "conflict" && (
        <div role="alert" className="shrink-0 border-b bg-muted px-3 py-2 text-xs" data-testid="sheet-conflict">
          <p>{conflictText(save.error)}</p>
          <div className="flex flex-wrap">
            <button className="media-action" onClick={saveCopy}>
              {SAVE_AS_COPY}
            </button>
            <button
              className="media-action"
              onClick={() => setAction({ title: RELOAD_TITLE, description: RELOAD_DESCRIPTION, action: RELOAD, destructive: true, run: async () => reloadNow() })}
            >
              {RELOAD}
            </button>
          </div>
        </div>
      )}
      {workbook ? (
        <div ref={setRoot} className="relative min-h-0 flex-1 overflow-hidden">
          {root && shown && (
            <IronCalc
              key={`${workbook.serial}:${theme}:${editable}`}
              model={workbook.model}
              rootContainer={root}
              canEdit={editable}
              themeVariables={theme === "dark" ? darkThemeVariables : undefined}
            />
          )}
        </div>
      ) : item.preview ? (
        <div className="min-h-0 flex-1 overflow-auto p-2">
          <SheetGrid preview={item.preview} />
        </div>
      ) : (
        <p className="media-placeholder">{item.title}</p>
      )}
      {action && <WorkbenchDialog action={action} close={() => setAction(null)} />}
    </section>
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

/** Why a prompt waits in vain for the edits to the workbook `title`, as the chat says it. */
function unsavedReason(title: string, error: unknown): string {
  return changedOnDisk(error) ? `${title} changed on disk since it was opened` : `${title}: ${mediaError(error)}`
}
