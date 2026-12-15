import "@excalidraw/excalidraw/index.css"
import "./drawing-editor.css"
import {
  CaptureUpdateAction,
  Excalidraw,
  getNonDeletedElements,
  MainMenu,
  newElementWith,
  reconcileElements,
  restoreElements,
  serializeAsJSON,
  viewportCoordsToSceneCoords,
} from "@excalidraw/excalidraw"
import type { OrderedExcalidrawElement } from "@excalidraw/excalidraw/element/types"
import type { AppState, BinaryFiles, ExcalidrawImperativeAPI, ExcalidrawInitialDataState, ExcalidrawProps } from "@excalidraw/excalidraw/types"
import { useEffect, useMemo, useRef, useState } from "react"
import { toast } from "sonner"

import { linkable } from "@/chat/markdown-blocks"
import type { DrawingScene } from "@/drawing/scene"
import { Admission, dropRefusal, imageFileId, pasteRefusal, rekeyed, rekeyPaste, verifiedBytes, verifiedImage, type Placed } from "./drawing-guards"
import { agentChanges, changedIds, mergedElements, syncedAfter, versionsOf, type MergePackage, type Versioned } from "./drawing-merge"
import { editRefusal } from "./drawing-render"
import { ADD_SELECTION, DROP_WHILE_AGENT_EDITS } from "./drawing-words"
import type { DrawingSaver } from "./drawing-saver"

declare global {
  interface Window {
    /** What Excalidraw writes as the `source` of a file it saves. */
    EXCALIDRAW_EXPORT_SOURCE?: string
    /** The URL the locked-down Excalidraw gives the anchor of an element's link, or none. */
    EXCALIDRAW_LINK_HREF?: (link: string) => string | undefined
  }
}

const PACKAGE: MergePackage = { restoreElements, reconcileElements, newElementWith }
/** The `source` the `drawing` module writes too. */
const FILE_SOURCE = "https://caudra.ai"
/** Each way into the editor's menus that would open, save, export, clear, or retheme the drawing
 * stays out; the theme follows the page's. The image tool stays. */
const UI_OPTIONS: ExcalidrawProps["UIOptions"] = {
  canvasActions: { changeViewBackgroundColor: true, clearCanvas: false, export: false, loadScene: false, saveAsImage: false, saveToActiveFile: false, toggleTheme: false },
  tools: { image: true },
}
/** The pinned Excalidraw's own defaults, held here so a new pin keeps them: an image larger than
 * this on its longest side shrinks to it as it goes in, and one still over the bytes is refused.
 * A pasted image, which the package puts in as it is, is held to the bytes too. */
const MAX_IMAGE_BYTES = 4 * 1024 * 1024
const IMAGE_OPTIONS: ExcalidrawProps["imageOptions"] = { maxWidthOrHeight: 1440, maxFileSizeBytes: MAX_IMAGE_BYTES }
/** The fields of the editor's state a file keeps, as `serializeAsJSON` writes them. */
const FILED_STATE = ["viewBackgroundColor", "gridSize", "gridStep", "gridModeEnabled", "lockedMultiSelections"] as const
const LOCAL = "local"
const IMAGE = "image"
/** The `status` of an image element whose file the drawing holds. */
const SAVED_IMAGE = "saved" as const
/** The 32-bit FNV-1a offset basis and prime, which `sceneToken` hashes versions with. */
const FNV_OFFSET = 0x811c9dc5
const FNV_PRIME = 0x01000193
/** What the person does in the editor that marks a change after it as theirs. */
const TOUCHES = ["pointerdown", "keydown", "paste"] as const
/** What holds the keys a person types while it shows, such as Present over the editor. */
const DIALOG = '[role="dialog"], [role="alertdialog"]'

type Scene = { elements: readonly OrderedExcalidrawElement[]; appState: AppState; files: BinaryFiles }
/** A version of the drawing the agent wrote, by its hash, its text, the drawing the viewer admitted
 * from it, and the keys of the agent's writes that left it. */
export type Incoming = { hash: string; text: string; drawing: DrawingScene; writes: readonly string[] }
/** The package's API with what the lockdown adds: putting image files into the drawing as images,
 * and hearing of each paste and each such insert, from any tool, as it starts, and of each pick from
 * the image tool once the person picked files. */
type LockedDownApi = ExcalidrawImperativeAPI & {
  insertImages?: (files: File[], sceneX: number, sceneY: number) => Promise<void>
  watchInserts?: (watch: (inserting: Promise<void>) => void) => void
  offerSelection?: (offer: { label: string; take: (ids: readonly string[]) => void } | null) => void
  forgetHistoryOf?: (ids: ReadonlySet<string>) => void
}

window.EXCALIDRAW_EXPORT_SOURCE = FILE_SOURCE
window.EXCALIDRAW_LINK_HREF = (link) => linkable(link) ?? undefined
const refuseEmbeds = () => false

/** Focuses the editor's `container` as it opens, unless focus is in a dialog outside the editor,
 * which keeps what the person types there while the editor loads behind it. */
function takeFocus({ container }: { container: HTMLElement | null }) {
  const holder = document.activeElement?.closest(DIALOG)
  if (container === null || (holder && !holder.contains(container))) return
  container.focus()
}

/** Excalidraw on the drawing `drawing`, as the viewer admitted it, whose changes `saver` saves, with
 * every way to open, export or share a drawing, embed the web, or reach a library taken out. Links
 * open through `openLink`.
 *
 * While `locked`, as while an agent writes the drawing, the editor only shows it, once it saved the
 * edits it held. Each `incoming` version of the file the agent wrote merges into the editor's scene
 * without a step the person's undo would take back: the agent's changes, the elements it added, and
 * the deletion of those it left out, beside the person's own edits, which then save over it. The
 * person's undo and redo then leave each element the merge changed as the agent left it. When
 * both together would make a drawing that no longer opens to edit, the scene stays as it is and
 * `unmerged` hears of it.
 *
 * `select` hears the ids of the elements selected each time they change. With `addSelection`, the
 * context menu of selected elements offers to add them to a session through it. */
export default function DrawingEditor({
  drawing,
  title,
  theme,
  saver,
  openLink,
  locked = false,
  incoming = null,
  unmerged,
  select,
  addSelection = null,
}: {
  drawing: DrawingScene
  title: string
  theme: "light" | "dark"
  saver: DrawingSaver
  openLink: (href: string) => void
  locked?: boolean
  incoming?: Incoming | null
  unmerged?: () => void
  select?: (ids: readonly string[]) => void
  addSelection?: ((ids: readonly string[]) => void) | null
}) {
  const root = useRef<HTMLDivElement>(null)
  const excalidraw = useRef<LockedDownApi | null>(null)
  const [api, setApi] = useState<LockedDownApi | null>(null)
  /** The version each element had while the editor held what the file holds: the version it opened,
   * the agent's version it merged last, or its own last save, a deletion it saved among them. A save
   * writes each element at the version the editor gave it. */
  const synced = useRef(new Map<string, number>())
  const touched = useRef(false)
  const shownTheme = useRef(theme)
  shownTheme.current = theme
  const held = useRef(locked)
  held.current = locked
  const reported = useRef<{ signature: string; files: BinaryFiles } | null>(null)
  const selected = useRef<AppState["selectedElementIds"] | null>(null)
  const adding = useRef(addSelection)
  adding.current = addSelection
  const unmerging = useRef(unmerged)
  unmerging.current = unmerged
  const offering = addSelection !== null
  /** The ids this editor named image files by from their bytes. */
  const named = useRef(new Set<string>())
  const initialData = useMemo(() => editorInput(drawing), [drawing])
  const admission = useMemo(
    () =>
      new Admission<Scene, string>(
        fileText,
        (text) => editRefusal(text, shownTheme.current),
        (ids, reason) => {
          const api = excalidraw.current
          api?.updateScene({
            elements: api.getSceneElementsIncludingDeleted().map((element) => (ids.has(element.id) ? newElementWith(element, { isDeleted: true }) : element)),
            appState: { selectedElementIds: {} },
            captureUpdate: CaptureUpdateAction.NEVER,
          })
          toast.error(reason)
        }
      ),
    []
  )

  useEffect(() => {
    admission.resume()
    saver.attach(
      async () => (await admission.settled()) ?? saver.saved.text,
      () => admission.pending()
    )
    return () => admission.release()
  }, [saver, admission])

  useEffect(() => {
    if (locked) void saver.drain().catch(() => {})
  }, [locked, saver])

  useEffect(
    () =>
      saver.subscribe(() => {
        const api = excalidraw.current
        if (api !== null && saver.clean()) synced.current = versionsOf(api.getSceneElementsIncludingDeleted())
      }),
    [saver]
  )

  useEffect(() => {
    api?.offerSelection?.(offering ? { label: ADD_SELECTION, take: (ids) => adding.current?.(ids) } : null)
  }, [api, offering])

  useEffect(() => {
    if (incoming === null || api === null) return
    let current = true
    void merge(api, incoming, () => current)
    return () => {
      current = false
    }
  }, [incoming, api, saver])

  /** Takes the scene the editor shows now, unless it is the one it took last. */
  const report = (elements: readonly OrderedExcalidrawElement[], appState: AppState, files: BinaryFiles) => {
    const signature = signatureOf(elements, appState)
    if (signature === reported.current?.signature && files === reported.current.files) return
    reported.current = { signature, files }
    if (!touched.current) synced.current = versionsOf(elements)
    admission.change({ elements, appState, files })
    saver.change(signature)
  }
  const reportNow = (api: LockedDownApi) => report(api.getSceneElementsIncludingDeleted(), api.getAppState(), api.getFiles())

  /** The scene that merging the agent's drawing `drawing` into the editor's would show: the elements,
   * their bindings repaired across both sides, the images it adds, and its file's text. */
  const merged = (api: LockedDownApi, drawing: DrawingScene) => {
    const shown = api.getFiles()
    const { elements: raw, files } = rekeyed(drawing.elements as unknown as readonly Placed[], drawing.files, (id, { dataURL }) => !Object.hasOwn(shown, id) || shown[id].dataURL === dataURL)
    const theirs = restoreElements(raw as unknown as readonly OrderedExcalidrawElement[], null, { repairBindings: true, deleteInvisibleElements: true })
    const changes = agentChanges(saver.saved.text, drawing.elements as readonly Partial<Versioned>[])
    const elements = mergedElements(PACKAGE, api.getSceneElementsIncludingDeleted(), theirs, changes, synced.current, api.getAppState())
    const created = Date.now()
    const added = Object.values(files)
      .filter(({ id }) => !Object.hasOwn(shown, id))
      .map((file) => ({ ...file, created }) as BinaryFiles[string])
    const text = fileText({ elements, appState: api.getAppState(), files: { ...shown, ...Object.fromEntries(added.map((file) => [file.id, file])) } })
    return { theirs, elements, added, text, deleted: changes.deleted }
  }

  /** Merges the agent's version `incoming` into the scene, as the next version the editor's edits
   * build on, while `current`, once no save runs and the merged drawing would open to edit as a
   * save would write it. A scene or base that changed while the check ran is merged and checked
   * anew. A merged drawing that would not open goes to `unmerged` instead, and the scene stays. */
  const merge = async (api: LockedDownApi, { hash, text, drawing, writes }: Incoming, current: () => boolean) => {
    let checked: { key: string; refused: boolean } | null = null
    for (;;) {
      await saver.idle()
      if (!current() || saver.knows(hash)) return
      const key = `${signatureOf(api.getSceneElementsIncludingDeleted(), api.getAppState())}:${saver.saved.hash}`
      const candidate = merged(api, drawing)
      if (checked === null || checked.key !== key) {
        checked = { key, refused: (await editRefusal(candidate.text, shownTheme.current)) !== null }
        continue
      }
      if (checked.refused) return unmerging.current?.()
      const edited = !saver.clean()
      const before = api.getSceneElementsIncludingDeleted()
      if (candidate.added.length > 0) api.addFiles(candidate.added)
      api.updateScene({ elements: candidate.elements, captureUpdate: CaptureUpdateAction.NEVER })
      api.forgetHistoryOf?.(new Set([...changedIds(before, candidate.elements), ...candidate.deleted]))
      synced.current = syncedAfter(candidate.elements, candidate.theirs, synced.current)
      const elements = api.getSceneElementsIncludingDeleted()
      const appState = api.getAppState()
      saver.rebase(hash, text, signatureOf(elements, appState), edited)
      saver.take(writes)
      return report(elements, appState, api.getFiles())
    }
  }

  /** Whether the drawing holds a file under `id` that this editor did not name from the bytes that
   * would go in under it now. */
  const foreign = (id: string) => Object.hasOwn(excalidraw.current?.getFiles() ?? {}, id) && !named.current.has(id)

  const chosenImage = async (file: File): Promise<string> => {
    const bytes = await verifiedBytes(file)
    if (typeof bytes === "string") throw new Error(bytes)
    const id = await imageFileId(bytes, foreign)
    named.current.add(id)
    return id
  }

  const takePaste = (pasted: unknown): boolean => {
    const refusal = pasteRefusal(pasted, MAX_IMAGE_BYTES)
    if (refusal) {
      toast.error(refusal)
      return false
    }
    const files = excalidraw.current?.getFiles() ?? {}
    rekeyPaste(pasted as Parameters<typeof rekeyPaste>[0], (id, { dataURL }) => (Object.hasOwn(files, id) ? files[id].dataURL !== dataURL : named.current.has(id)))
    return true
  }

  useEffect(() => {
    const element = root.current
    if (element === null) return
    const touch = (event: Event) => {
      if (!event.isTrusted) return
      touched.current = true
      saver.touch()
    }
    const drop = (event: DragEvent) => {
      event.preventDefault()
      event.stopPropagation()
      if (held.current) return void toast.error(DROP_WHILE_AGENT_EDITS)
      const files = Array.from(event.dataTransfer?.files ?? [])
      const refusal = dropRefusal(files)
      if (refusal) return void toast.error(refusal)
      const api = excalidraw.current
      if (api === null) return
      touch(event)
      admission.arriving(insertImages(api, viewportCoordsToSceneCoords(event, api.getAppState()), files))
    }
    for (const kind of TOUCHES) element.addEventListener(kind, touch, true)
    element.addEventListener("drop", drop, true)
    return () => {
      for (const kind of TOUCHES) element.removeEventListener(kind, touch, true)
      element.removeEventListener("drop", drop, true)
    }
  }, [saver, admission])

  return (
    <div ref={root} className="drawing-editor relative min-h-0 flex-1" data-testid="drawing-editor">
      <Excalidraw
        initialData={initialData}
        name={title}
        theme={theme}
        onMount={takeFocus}
        viewModeEnabled={locked || undefined}
        aiEnabled={false}
        UIOptions={UI_OPTIONS}
        imageOptions={IMAGE_OPTIONS}
        validateEmbeddable={refuseEmbeds}
        generateIdForFile={chosenImage}
        onPaste={takePaste}
        onLinkOpen={(element, event) => {
          event.preventDefault()
          if (element.link) openLink(element.link)
        }}
        onExcalidrawAPI={(api: LockedDownApi | null) => {
          excalidraw.current = api
          setApi(api)
          api?.watchInserts?.((inserting) => {
            const landed = () => reportNow(api)
            admission.arriving(inserting.then(landed, landed))
          })
        }}
        onChange={(elements, appState, files) => {
          if (appState.selectedElementIds !== selected.current) {
            selected.current = appState.selectedElementIds
            select?.(Object.keys(appState.selectedElementIds).filter((id) => appState.selectedElementIds[id]))
          }
          report(elements, appState, files)
        }}
      >
        <MainMenu>
          <MainMenu.DefaultItems.SearchMenu />
          <MainMenu.DefaultItems.Help />
          <MainMenu.DefaultItems.Preferences />
          <MainMenu.DefaultItems.ChangeCanvasBackground />
        </MainMenu>
      </Excalidraw>
    </div>
  )
}

/** What the editor opens: the elements and images of `drawing`, framed to show all of it, with its
 * canvas colour and the settings its file keeps, and no other state the file holds. */
function editorInput(drawing: DrawingScene): ExcalidrawInitialDataState {
  const { elements, files } = rekeyed(drawing.elements as unknown as readonly Placed[], drawing.files)
  const created = Date.now()
  return {
    elements: elements as unknown as ExcalidrawInitialDataState["elements"],
    appState: { ...drawing.settings, viewBackgroundColor: drawing.background },
    files: Object.fromEntries(Object.entries(files).map(([id, file]) => [id, { ...file, created }])) as BinaryFiles,
    scrollToContent: true,
  }
}

/** The file's text for `scene`, without the elements it deleted or their images. An image whose
 * file the text holds is saved, as excalidraw.com marks one once it stores the file. */
function fileText({ elements, appState, files }: Scene): string {
  const kept = getNonDeletedElements(elements).map((element) =>
    element.type === IMAGE && element.status !== SAVED_IMAGE && element.fileId !== null && Object.hasOwn(files, element.fileId) ? { ...element, status: SAVED_IMAGE } : element
  )
  return serializeAsJSON(kept, appState, files, LOCAL)
}

/** What changes whenever what a save writes of the scene does. */
function signatureOf(elements: readonly OrderedExcalidrawElement[], appState: AppState): string {
  return JSON.stringify([sceneToken(elements), FILED_STATE.map((field) => appState[field])])
}

/** What changes whenever an element of `elements` does: a 32-bit FNV-1a hash of their versions and
 * one of their nonces, as the pinned Excalidraw gives a changed element the next version and a fresh
 * random `versionNonce`. The package's scene version, a sum of versions, stops counting past 2^53. */
function sceneToken(elements: readonly OrderedExcalidrawElement[]): string {
  let versions = FNV_OFFSET
  let nonces = FNV_OFFSET
  for (const { version, versionNonce } of elements) {
    versions = Math.imul(versions ^ version, FNV_PRIME)
    nonces = Math.imul(nonces ^ versionNonce, FNV_PRIME)
  }
  return `${elements.length}:${versions >>> 0}:${nonces >>> 0}`
}

/** Puts the image files `files` into the drawing as images at the point of the scene where they were
 * dropped, once each is verified, and none when one is not. */
async function insertImages(api: LockedDownApi, { x, y }: { x: number; y: number }, files: readonly File[]) {
  const verified: File[] = []
  for (const file of files) {
    const image = await verifiedImage(file)
    if (typeof image === "string") return void toast.error(image)
    verified.push(image)
  }
  await api.insertImages?.(verified, x, y)
}
