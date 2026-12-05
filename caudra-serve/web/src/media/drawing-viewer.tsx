import { lazy, Suspense, useContext, useEffect, useId, useMemo, useReducer, useRef, useState, useSyncExternalStore } from "react"
import { AtSignIcon, PresentationIcon, TextQuoteIcon } from "lucide-react"
import { toast } from "sonner"
import { useShallow } from "zustand/react/shallow"

import { useResolvedTheme } from "#web/components/theme"
import { DocsLinks, docsLinkPlace } from "#web/docs/links"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { useSnippetParser } from "#web/hooks/use-snippet-parser"
import { useHistoryEntry, usePanel, useReplaceSearch, useSearchHref } from "#web/router"
import { WorkbenchDialog, type ActionDialog } from "#web/workbench/dialogs"
import { useAddToChat } from "#web/workbench/open"
import { keyOf as treeKeyOf, useWorktree } from "#web/workbench/use-worktree"
import { worktreeKey, worktreeRef } from "@/center/model"
import { linkable } from "@/chat/markdown-blocks"
import { byteLength } from "@/composer/draft"
import { readDrawing, type DrawingFile, type DrawingTarget } from "@/drawing/file"
import { openDrawing, readOnlyReasons, type DrawingScene } from "@/drawing/scene"
import { nodeOf } from "@/lib/node"
import { knownLinks, offerAttach, openEditor, subscribeLinks } from "@/media/editors"
import { mediaKey, type DrawingMedia, type FileSource } from "@/media/model"
import { copyPath, freeCopyPath, writeFileBytes } from "@/media/sheet"
import { agentDrawing, agentTurn, agentWrites, takenWith } from "@/sheet/editing"
import { StoreContext, useApp } from "@/store"
import { EVERY_SESSION } from "@/store/send-gate"
import { fileLocation, type TextSnapshot } from "@/workbench/model"
import { mediaError, mediaRequest } from "./client"
import { useMediaSession, useMediaTarget, useMediaWorktree } from "./context"
import { drawingAttachments } from "./drawing-chat"
import { deckOptions, downloadDeck, DrawingExportMenu, useExports, type DeckExport } from "./drawing-export-menu"
import { deckOf, DrawingPresent, type Talk } from "./drawing-present"
import type { Place } from "./present/navigation"
import { linkedPlace, NOT_PRESENTING, presentSearch } from "./present/link"
import { deckKey, rememberedPlace, rememberPlace } from "./present/memory"
import type { DeckChange } from "./present/change"
import { writeChange } from "./present/notes"
import type { Slide } from "@/drawing/slides"
import { drawingPicture, EmptyDrawing, loadExcalidraw, NotDrawn, pictureKey, pictureLeftOut, usePicture, VIEW_PIXELS } from "./drawing-render"
import { DrawingSaver, keptDrawings, type SaveState, type Unsaved } from "./drawing-saver"
import { ADD_SELECTION, ADD_TO_CHAT, PRESENT, EMPTY_DRAWING, LOADING_DRAWING, LOADING_EDITOR, MERGE_REFUSED, NO_SESSION, notDrawn, readOnlyText, RETRY, shownAsText, STORED_VERSION } from "./drawing-words"
import { agentEditingText, conflictText, HeldEdits, keptText, savedText, unsavedReason } from "./held-edits"
import { images } from "./image-store"
import { TEXT_CUT, textStart } from "./resource"
import type { Incoming } from "./drawing-editor"
import {
  COPY_DESCRIPTION,
  DISCARD,
  DISCARD_DESCRIPTION,
  DISCARD_TITLE,
  editsKept,
  KEPT_COPY_DESCRIPTION,
  KEPT_HINT,
  NOT_ATTACHED,
  OPEN,
  RELOAD,
  RELOAD_DESCRIPTION,
  RELOAD_TITLE,
  SAVE_AS_COPY,
  SAVE_COPY,
  STOP,
} from "./sheet-words"
import { ZoomControls } from "./zoom-controls"

const DrawingEditor = lazy(() => loadExcalidraw().then(() => import("./drawing-editor")))
const NEW_TAB = "_blank"
const NO_OPENER = "noopener,noreferrer"
const NO_PATHS: ReadonlySet<string> = new Set()
const NONE_SELECTED: readonly string[] = []
const NOT_EDITING: SaveState = { status: "saved" }
const NO_UNSUBSCRIBE = () => {}
const notEditing = () => NOT_EDITING
const subscribeNone = () => NO_UNSUBSCRIBE
const NO_WRITES: readonly string[] = []
/** How long a change of the file waits for a turn that runs to answer with it as the agent's. */
export const AGENT_ANSWER_WAIT_MS = 5000

type Failure = { key: string; error: string }
/** The editor the viewer shows: the hash of the file it opened, the drawing the viewer admitted
 * from it, and the saver of its edits. */
type Editing = { hash: string; drawing: DrawingScene; saver: DrawingSaver }

/** Numbers the holds that going editors put on prompts, so an editor's second hold never replaces
 * its first. */
let holds = 0

/** A worktree drawing that draws whole, in Excalidraw, unless the tab says it is not `editable` or
 * the page is laid out for a phone. Otherwise, a picture to zoom, with why the editor must leave it
 * as it is, which names what the picture shows as empty boxes; or, when it does not draw, its file's
 * text and why. `snapshot` is the worktree file a Files tab holds, which `reread` has the tab read
 * from disk again; without it the viewer reads the file or stored version `item` names.
 *
 * The editor saves the person's edits to the file a second after the last, and never over a version
 * of the file it did not open or write: once the file changes under it, it keeps the edits and
 * offers to save them as a copy or reload the file. Once the viewer goes, the editor saves what it
 * holds, and until the file has it a prompt waits and leaving the page asks first.
 *
 * With `filePath`, the absolute path agents name the file by, the editor turns view-only with Stop
 * while an agent's `drawing` call writes the file, and merges each version such a call leaves into
 * the person's edits rather than stopping. A version that no longer opens as a picture to edit closes
 * the editor, which keeps the edits the file did not take, as when it closes over a changed file.
 * With `tab`, the id of the tab that shows it, that tab's menu adds the drawing to the chat as
 * Add to chat does. */
export default function DrawingViewer({
  item,
  snapshot,
  reread,
  editable = true,
  filePath,
  tab,
}: {
  item: DrawingMedia
  snapshot?: TextSnapshot
  reread?: () => Promise<unknown>
  editable?: boolean
  filePath?: string
  tab?: string
}) {
  const worktree = useMediaWorktree()
  const { node, instance } = useMediaTarget()
  const session = useMediaSession()
  const theme = useResolvedTheme()
  const phone = usePhoneLayout()
  const openDocs = useContext(DocsLinks)
  const openFile = useApp((state) => state.openFile)
  const flushBeforeSend = useApp((state) => state.flushBeforeSend)
  const stop = useApp((state) => state.stop)
  const store = useContext(StoreContext)!
  const parser = useSnippetParser()
  const [read, setRead] = useState<{ key: string; file: DrawingFile } | Failure | null>(null)
  const [failed, setFailed] = useState<{ key: string; error: unknown } | null>(null)
  const [attempt, setAttempt] = useState(0)
  const [zoom, setZoom] = useState(1)
  const [editing, setEditing] = useState<Editing | null>(null)
  const [rereading, setRereading] = useState(false)
  const [action, setAction] = useState<ActionDialog | null>(null)
  const [selection, setSelection] = useState(NONE_SELECTED)
  const [adding, setAdding] = useState(false)
  const { sessionId, search } = usePanel()
  const replaceSearch = useReplaceSearch()
  const searchHref = useSearchHref()
  const addToChat = useAddToChat()
  const gateKey = useId()
  const save = useSyncExternalStore(editing?.saver.subscribe ?? subscribeNone, editing?.saver.state ?? notEditing)
  const source = item.source.type === "file" ? item.source : null
  const fileKey = source && keyOf(source)
  const shownFile = source !== null && filePath !== undefined ? { path: filePath, node: source.node } : null
  const kept = useSyncExternalStore(keptDrawings.subscribe, keptDrawings.all).find((entry) => entry.file === fileKey)
  const key = mediaKey(item)
  const shown = useRef(item)
  shown.current = item
  const target = (): DrawingTarget => ({ tree: worktree(), node, instance, session })
  useEffect(() => {
    if (snapshot) return
    const controller = new AbortController()
    readDrawing(shown.current, { tree: worktree(), node, instance, session }, mediaRequest, controller.signal).then(
      (file) => {
        if (!controller.signal.aborted) setRead({ key, file })
      },
      (error: unknown) => {
        if (!controller.signal.aborted) setRead({ key, error: mediaError(error) })
      }
    )
    return () => controller.abort()
  }, [key, snapshot, worktree, node, instance, session, attempt])
  const file = useMemo(
    () =>
      snapshot
        ? { text: snapshot.contents, bytes: byteLength(snapshot.contents), hash: snapshot.hash }
        : read?.key === key && "file" in read
          ? read.file
          : null,
    [snapshot, read, key]
  )
  const opened = useMemo(() => file && openDrawing(file.text, file.bytes), [file])
  const deck = useMemo(() => file && deckOf(file.text), [file])
  const [presenting, setPresenting] = useState<{ hash: string; deck: NonNullable<typeof deck>; start: Place | null } | null>(null)
  const placeKey = source && deckKey(source)
  const sessionTree = useWorktree()
  /** The file, when the viewer is a Files tab's of the worktree the address opens files in, so the
   * address can name it by its path. */
  const addressable = source !== null && tab !== undefined && inTree(source, sessionTree === null ? null : treeKeyOf(sessionTree)) ? source : null
  /** Where the address presents this drawing, when it does and names this file. */
  const linked = addressable !== null && search.file !== undefined && fileLocation(search.file).path === addressable.path ? linkedPlace(search) : null
  const historyEntry = useHistoryEntry()
  const linkTaken = useRef(false)
  const exports = useExports()
  const drawing = opened && "scene" in opened ? opened : null
  const picture = file && drawing ? pictureKey(file.hash, { theme, pixels: VIEW_PIXELS }) : null
  const url = usePicture(picture)
  useEffect(() => {
    if (picture === null || url !== undefined || !file || !drawing) return
    const controller = new AbortController()
    drawingPicture(file.hash, drawing, { theme, pixels: VIEW_PIXELS }, controller.signal).catch((error: unknown) => {
      if (!controller.signal.aborted) setFailed({ key: picture, error })
    })
    return () => controller.abort()
  }, [picture, url, attempt])
  const failure = failed !== null && failed.key === picture ? failed.error : null
  const empty = failure instanceof EmptyDrawing
  const refusal = opened && "refused" in opened ? opened.refused : failure instanceof NotDrawn ? failure.message : null
  const error = read?.key === key && "error" in read ? read.error : failure !== null && !empty && refusal === null ? mediaError(failure) : null
  const drawn = picture === null || url === undefined ? null : pictureLeftOut(images.peek(picture))
  const readOnly = drawing ? [...(item.source.type === "media" ? [STORED_VERSION] : []), ...(drawn ? readOnlyReasons(drawing, drawn) : drawing.readOnly)] : []
  const status = error ?? (refusal !== null ? shownAsText(refusal) : readOnly.length > 0 ? readOnlyText(readOnly) : "")
  const unopened = refusal !== null || error !== null || readOnly.length > 0
  const pictured = drawn !== null || empty
  const canEdit = editable && !phone && source !== null && file !== null && drawing !== null && pictured && !unopened
  const retry = () => {
    setRead(null)
    setFailed(null)
    setAttempt((count) => count + 1)
  }

  /** Reads the file from disk again: through the Files tab that holds it, or else here. */
  const readAnew = (): Promise<unknown> => {
    if (snapshot) return reread?.() ?? Promise.resolve()
    retry()
    return Promise.resolve()
  }

  /** Closes the editor and reads the file anew, which opens again once the file is read, if it may. */
  const leave = () => {
    setEditing(null)
    setRereading(true)
    void readAnew().finally(() => setRereading(false))
  }

  useEffect(() => {
    if (editing !== null || !canEdit || rereading) return
    const where = target()
    const write = async (text: string, base: string) => (await writeFileBytes(source, where, encoded(text), base, mediaRequest)).hash
    const saver = new DrawingSaver(file.hash, file.text, write)
    if (shownFile) saver.take(agentWrites(store.getState().sessions, shownFile).keys())
    setEditing({ hash: file.hash, drawing: drawing.scene, saver })
  }, [editing, canEdit, rereading, file])

  const openLink = (href: string) => {
    const place = openDocs && docsLinkPlace(href)
    if (openDocs && place) return openDocs(place)
    const url = linkable(href)
    if (url !== null) window.open(url, NEW_TAB, NO_OPENER)
  }

  /** Opens the file at `path` in the worktree that holds the drawing, while the page knows it. */
  const openerOf = (path: string) => {
    if (source?.worktreeId === undefined) return undefined
    const tree = worktreeRef({ node: nodeOf(source), instance: source.instance, worktree: source.worktreeId })
    return () => openFile(tree, path)
  }

  /** Asks where beside the file a copy holding `text` goes, under `description`, writes it there as
   * a new file, then runs `then`. */
  const saveCopy = (text: string, description: string, then: () => void) => {
    if (source === null) return
    const where = target()
    void freeCopyPath(source, where, mediaRequest)
      .catch(() => copyPath(source.path, NO_PATHS))
      .then((suggested) =>
        setAction({
          title: SAVE_AS_COPY,
          description,
          action: SAVE_COPY,
          initial: suggested,
          run: async (value) => {
            const path = value.trim()
            await writeFileBytes({ ...source, path }, where, encoded(text), null, mediaRequest)
            const open = openerOf(path)
            toast.success(`Saved ${path}`, open && { action: { label: OPEN, onClick: open } })
            then()
          },
        })
      )
  }

  /** Holds every prompt, and asks before the page is left, until the save `released` waits for
   * ends, then keeps the edits the file did not take for the file's next viewer to offer. */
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
      if (!unsaved || fileKey === null) return
      keptDrawings.keep({ ...unsaved, file: fileKey })
      const open = source === null ? undefined : openerOf(source.path)
      toast.error(editsKept(item.title), { description: KEPT_HINT, action: open && { label: OPEN, onClick: open } })
    })
  }

  useEffect(() => {
    if (editing === null) return
    const { saver } = editing
    const unregister = flushBeforeSend(EVERY_SESSION, gateKey, () =>
      saver.drain().catch((error: unknown) => {
        throw new Error(unsavedReason(item.title, error))
      })
    )
    const warn = (event: BeforeUnloadEvent) => {
      if (saver.clean()) return
      void saver.save().catch(() => {})
      event.preventDefault()
    }
    window.addEventListener("beforeunload", warn)
    return () => {
      unregister()
      window.removeEventListener("beforeunload", warn)
      const released = saver.release()
      if (released) holdUntilSaved(released)
    }
  }, [editing])

  const agentFile = editing !== null ? shownFile : null
  useSyncExternalStore(subscribeLinks, knownLinks)
  const agent = useApp((state) => (agentFile ? agentDrawing(state.sessions, agentFile, parser) : null))
  const agentPath = agentFile?.path
  const agentNode = agentFile?.node
  useEffect(() => {
    if (editing === null || agentPath === undefined) return
    const { saver } = editing
    return openEditor({ path: agentPath, node: agentNode }, () => saver.drain())
  }, [editing, agentPath, agentNode])
  const locked = agent !== null
  const changed = editing !== null && file !== null && !editing.saver.knows(file.hash)
  const changedHash = changed ? file.hash : null
  const [, recheck] = useReducer((count: number) => count + 1, 0)
  useEffect(() => {
    if (file === null || editing === null) return
    const { saver } = editing
    const known = saver.knows(file.hash)
    if (saver.seen(file.hash)) {
      if (snapshot && !reread) saver.seen(file.hash)
      else void readAnew()
    }
    if (saver.knows(file.hash) !== known) recheck()
  }, [editing, file])
  /** The agent's writes that left the changed version, which the editor has not merged in or opened after. */
  const fresh = useApp(
    useShallow((state) =>
      agentFile === null || changedHash === null || editing === null
        ? NO_WRITES
        : [...agentWrites(state.sessions, agentFile)].flatMap(([key, version]) => (version === changedHash && !editing.saver.took(key) ? [key] : []))
    )
  )
  const fromAgent = fresh.length > 0
  const turnRuns = useApp((state) => agentFile !== null && changedHash !== null && agentTurn(state.sessions, agentFile) !== null)
  const [waitedFor, setWaitedFor] = useState<string | null>(null)
  useEffect(() => {
    if (!turnRuns || changedHash === null) return
    const timer = setTimeout(() => setWaitedFor(changedHash), AGENT_ANSWER_WAIT_MS)
    return () => clearTimeout(timer)
  }, [turnRuns, changedHash])
  /** Whether a turn that may yet name the changed version as its own runs, so the change waits for it,
   * though no longer than `AGENT_ANSWER_WAIT_MS`. */
  const awaited = turnRuns && waitedFor !== changedHash
  const incoming = useMemo<Incoming | null>(
    () =>
      fromAgent && agentPath !== undefined && file && drawing && !unopened && pictured
        ? { hash: file.hash, text: file.text, drawing: drawing.scene, writes: takenWith(agentWrites(store.getState().sessions, { path: agentPath, node: agentNode }), fresh) }
        : null,
    [fromAgent, agentPath, agentNode, fresh, file, drawing, unopened, pictured]
  )
  useEffect(() => {
    if (changed && (fromAgent ? unopened : !locked && !awaited && editing?.saver.clean())) leave()
  }, [changed, fromAgent, unopened, locked, awaited, save])

  /** Closes the editor, whose edits would not merge with the agent's version into a drawing it can
   * edit, and keeps those edits for the next editor of the file to offer as a copy. */
  const unmerged = (saver: DrawingSaver) => {
    const held = saver.clean() ? null : saver.current()
    saver.discard()
    leave()
    void held?.then((text) => {
      if (fileKey === null) return
      keptDrawings.keep({ text, error: new Error(MERGE_REFUSED), file: fileKey })
      toast.error(editsKept(item.title), { description: MERGE_REFUSED })
    })
  }

  /** Adds a picture of the drawing, or of the elements `ids` name, to the chat, with what the model
   * reads beside it, from the file once it holds every edit the editor made. */
  const attach = (ids: readonly string[] | null) => {
    if (filePath === undefined) return
    const saver = editing?.saver
    setAdding(true)
    void (async () => {
      if (saver && !saver.clean())
        await saver.drain().catch((error: unknown) => {
          throw new Error(unsavedReason(item.title, error))
        })
      const shown = saver?.saved ?? file
      if (shown) addToChat(...(await drawingAttachments(filePath, item.title, shown, ids)))
    })()
      .catch((error: unknown) => toast.error(`${NOT_ATTACHED}: ${error instanceof NotDrawn ? notDrawn(error.message) : mediaError(error)}`))
      .finally(() => setAdding(false))
  }
  /** The file once it holds every edit the editor made. */
  const savedFile = async () => {
    const saver = editing?.saver
    if (saver && !saver.clean())
      await saver.drain().catch((error: unknown) => {
        throw new Error(unsavedReason(item.title, error))
      })
    return saver?.saved ?? file
  }
  /** Presents the drawing as the file holds it once it holds every edit the editor made. */
  const present = () => {
    void (async () => {
      const shown = await savedFile()
      const shownDeck = shown && deckOf(shown.text)
      if (shown && shownDeck && shownDeck.slides.length > 0) setPresenting({ hash: shown.hash, deck: shownDeck, start: placeKey ? rememberedPlace(localStorage, placeKey) : null })
    })().catch((error: unknown) => toast.error(mediaError(error)))
  }
  /** Exports the slides of the file once it holds every edit the editor made. */
  const exportDeck =
    source === null
      ? undefined
      : async (kind: DeckExport) => {
          const shown = await savedFile()
          if (shown) await downloadDeck(source, target(), shown, deckOptions(kind, theme))
        }
  const addSlide = (slide: Slide, title: string, ids: string[]) => {
    const shown = presenting && (editing?.saver.saved ?? file)
    if (filePath === undefined || !shown) return
    void drawingAttachments(filePath, item.title, shown, ids, { frame: slide, title })
      .then((attachments) => addToChat(...attachments))
      .catch((error: unknown) => toast.error(`${NOT_ATTACHED}: ${error instanceof NotDrawn ? notDrawn(error.message) : mediaError(error)}`))
  }
  const attachable = filePath !== undefined && (editing !== null || url !== undefined)
  const addTitle = sessionId ? undefined : NO_SESSION
  const attachWhole = useRef<(() => void) | null>(null)
  attachWhole.current = adding ? null : () => attach(null)
  useEffect(() => (tab === undefined || !attachable ? undefined : offerAttach(tab, () => attachWhole.current?.())), [tab, attachable])

  const closePresenting = (place?: Place) => {
    if (place && placeKey) rememberPlace(localStorage, placeKey, place)
    setPresenting(null)
    if (linked) replaceSearch({ file: undefined, ...NOT_PRESENTING })
  }
  /** Keeps where Present settled for the next time the drawing presents, and in the address of a
   * Files tab of the address's worktree, which a reload or a shared link opens Present at. */
  const presentMoved = (place: Place) => {
    if (placeKey) rememberPlace(localStorage, placeKey, place)
    if (addressable !== null) replaceSearch({ file: addressable.path, ...presentSearch(place) })
  }
  /** Present in a Files tab of the address's worktree runs a talk across windows, each of which its
   * address names. */
  const talk: Talk | undefined =
    addressable !== null && placeKey !== null
      ? {
          role: linked ? (search.role ?? null) : null,
          id: linked ? (search.talk ?? null) : null,
          become: (role, talk) => replaceSearch({ file: addressable.path, present: 1, role, talk }),
          audienceHref: (place, talk) => searchHref({ file: addressable.path, ...presentSearch(place), role: "audience", talk }),
          deck: placeKey,
        }
      : undefined
  /** Writes `change` of the file once it holds every edit the editor made, then reads the file anew,
   * so Present and the editor show the change, or what changed instead when the change was refused. */
  const changeDeck = async (change: DeckChange) => {
    const shown = await savedFile()
    if (source === null || !shown) return
    const where = target()
    const write = async (text: string, base: string) => (await writeFileBytes(source, where, encoded(text), base, mediaRequest)).hash
    try {
      await writeChange(shown, change, write, () => readDrawing(item, where, mediaRequest))
    } finally {
      await readAnew()
    }
  }
  const deckEditable = editable && source !== null && drawing !== null && !unopened
  useEffect(() => {
    if (linked === null) {
      if (presenting && linkTaken.current) setPresenting(null)
      linkTaken.current = false
    } else if (presenting) linkTaken.current = true
    else if (!linkTaken.current && file && deck && deck.slides.length > 0) {
      linkTaken.current = true
      setPresenting({ hash: file.hash, deck, start: linked })
    }
  }, [linked?.slide, linked?.step, linked === null, presenting, file, deck])
  useEffect(() => {
    if (!presenting || !file || !deck || file.hash === presenting.hash) return
    if (deck.slides.length === 0) closePresenting()
    else setPresenting({ ...presenting, hash: file.hash, deck })
  }, [file, deck])
  const conflict = editing !== null && save.status === "conflict" && !locked && !fromAgent && !awaited ? { saver: editing.saver, error: save.error } : null
  return (
    <section className="flex min-h-0 flex-1 flex-col" aria-label={item.title} data-testid="drawing-viewer">
      <div className="media-toolbar">
        <span className="min-w-0 flex-1 px-1 text-xs break-words" role="status">
          {editing ? (locked ? agentEditingText(save) : savedText(save)) : status}
        </span>
        {!editing && error !== null && (
          <button className="media-action" onClick={retry}>
            {RETRY}
          </button>
        )}
        {editing && save.status === "failed" && (
          <button className="media-action" onClick={() => void editing.saver.save().catch(() => {})}>
            {RETRY}
          </button>
        )}
        {editing && agent !== null && (
          <button className="media-action" onClick={() => stop(agent)}>
            {STOP}
          </button>
        )}
        {attachable && (
          <button className="media-action" disabled={!sessionId || adding} title={addTitle} onClick={() => attach(null)}>
            <AtSignIcon className="size-4" />
            {ADD_TO_CHAT}
          </button>
        )}
        {attachable && editing && (
          <button className="media-action" disabled={!sessionId || adding || selection.length === 0} title={addTitle} onClick={() => attach(selection)}>
            <TextQuoteIcon className="size-4" />
            {ADD_SELECTION}
          </button>
        )}
        {deck && deck.slides.length > 0 && (
          <button className="media-action" onClick={present}>
            <PresentationIcon className="size-4" />
            {PRESENT}
          </button>
        )}
        {deck && deck.slides.length > 0 && exportDeck && <DrawingExportMenu exports={exports} exportDeck={exportDeck} />}
        {!editing && !canEdit && url !== undefined && <ZoomControls zoom={zoom} setZoom={setZoom} />}
      </div>
      {presenting && <DrawingPresent deck={presenting.deck} start={presenting.start} addressed={linked} historyEntry={historyEntry} close={closePresenting} moved={presentMoved} addSlide={filePath !== undefined && sessionId ? addSlide : undefined} exports={exports} exportDeck={exportDeck} talk={talk} changeDeck={deckEditable ? changeDeck : undefined} />}
      {conflict && (
        <HeldEdits
          testId="drawing-conflict"
          reason={conflictText(conflict.error)}
          copy={() =>
            void conflict.saver.current().then((text) =>
              saveCopy(text, COPY_DESCRIPTION, () => {
                conflict.saver.discard()
                leave()
              })
            )
          }
          drop={{
            title: RELOAD_TITLE,
            description: RELOAD_DESCRIPTION,
            action: RELOAD,
            destructive: true,
            run: async () => {
              conflict.saver.discard()
              leave()
            },
          }}
          confirm={setAction}
        />
      )}
      {kept && (
        <HeldEdits
          testId="drawing-kept"
          reason={keptText(kept.error)}
          copy={() => saveCopy(kept.text, KEPT_COPY_DESCRIPTION, () => keptDrawings.drop(kept))}
          drop={{ title: DISCARD_TITLE, description: DISCARD_DESCRIPTION, action: DISCARD, destructive: true, run: async () => keptDrawings.drop(kept) }}
          confirm={setAction}
        />
      )}
      {editing ? (
        <Suspense fallback={<p className="media-placeholder flex-1">{LOADING_EDITOR}</p>}>
          <DrawingEditor
            key={editing.hash}
            drawing={editing.drawing}
            title={item.title}
            theme={theme}
            saver={editing.saver}
            openLink={openLink}
            locked={locked}
            incoming={incoming}
            unmerged={() => unmerged(editing.saver)}
            select={setSelection}
            addSelection={attachable && sessionId ? attach : null}
          />
        </Suspense>
      ) : canEdit ? (
        <p className="media-placeholder flex-1">{LOADING_EDITOR}</p>
      ) : file && refusal !== null ? (
        <FileText text={file.text} />
      ) : url !== undefined ? (
        <div className="relative min-h-0 flex-1 overflow-auto bg-muted/30">
          <img
            className="absolute inset-0 h-full w-full origin-top-left object-contain"
            style={{ transform: `scale(${zoom})` }}
            alt={item.title}
            src={url}
            draggable={false}
          />
        </div>
      ) : (
        <p className="media-placeholder flex-1">{error !== null ? item.title : empty ? EMPTY_DRAWING : LOADING_DRAWING}</p>
      )}
      {action && <WorkbenchDialog action={action} close={() => setAction(null)} />}
    </section>
  )
}

/** A drawing file's text, its start alone when it is long. */
function FileText({ text }: { text: string }) {
  const start = useMemo(() => textStart(text), [text])
  return (
    <div className="min-h-0 flex-1 overflow-auto p-3" data-testid="drawing-text">
      <pre className="font-mono text-xs break-words whitespace-pre-wrap">{start.text}</pre>
      {start.truncated && <p className="mt-2 text-xs text-muted-foreground">{TEXT_CUT}</p>}
    </div>
  )
}

/** Whether `file` is in the worktree whose key is `tree`, as far as either is known. */
function inTree(file: FileSource, tree: string | null): boolean {
  return tree === null || file.worktreeId === undefined || worktreeKey(worktreeRef({ node: nodeOf(file), instance: file.instance, worktree: file.worktreeId })) === tree
}

function keyOf(file: FileSource): string {
  return [nodeOf(file), file.instance ?? "", file.worktreeId ?? "", file.path].join("\n")
}

function encoded(text: string): Uint8Array<ArrayBuffer> {
  return new TextEncoder().encode(text)
}
