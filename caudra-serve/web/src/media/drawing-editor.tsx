import "@excalidraw/excalidraw/index.css"
import "./drawing-editor.css"
import { CaptureUpdateAction, Excalidraw, getNonDeletedElements, getSceneVersion, MainMenu, newElementWith, serializeAsJSON, viewportCoordsToSceneCoords } from "@excalidraw/excalidraw"
import type { OrderedExcalidrawElement } from "@excalidraw/excalidraw/element/types"
import type { AppState, BinaryFiles, ExcalidrawImperativeAPI, ExcalidrawInitialDataState, ExcalidrawProps } from "@excalidraw/excalidraw/types"
import { useEffect, useMemo, useRef } from "react"
import { toast } from "sonner"

import { linkable } from "@/chat/markdown-blocks"
import type { DrawingScene } from "@/drawing/scene"
import { Admission, dropRefusal, pasteRefusal, verifiedImage } from "./drawing-guards"
import { editRefusal } from "./drawing-render"
import type { DrawingSaver } from "./drawing-saver"

declare global {
  interface Window {
    /** What Excalidraw writes as the `source` of a file it saves. */
    EXCALIDRAW_EXPORT_SOURCE?: string
    /** The URL the locked-down Excalidraw gives the anchor of an element's link, or none. */
    EXCALIDRAW_LINK_HREF?: (link: string) => string | undefined
  }
}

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
/** The digest the pinned Excalidraw names an image file by. */
const FILE_ID_DIGEST = "SHA-1"
/** What the person does in the editor that marks a change after it as theirs. */
const TOUCHES = ["pointerdown", "keydown", "paste"] as const

type Scene = { elements: readonly OrderedExcalidrawElement[]; appState: AppState; files: BinaryFiles }
/** The package's API with what the lockdown adds: putting image files into the drawing as images. */
type LockedDownApi = ExcalidrawImperativeAPI & { insertImages?: (files: File[], sceneX: number, sceneY: number) => Promise<void> }

window.EXCALIDRAW_EXPORT_SOURCE = FILE_SOURCE
window.EXCALIDRAW_LINK_HREF = (link) => linkable(link) ?? undefined
const refuseEmbeds = () => false

/** Excalidraw on the drawing `drawing`, as the viewer admitted it, whose changes `saver` saves, with
 * every way to open, export or share a drawing, embed the web, or reach a library taken out. Links
 * open through `openLink`. */
export default function DrawingEditor({ drawing, title, theme, saver, openLink }: { drawing: DrawingScene; title: string; theme: "light" | "dark"; saver: DrawingSaver; openLink: (href: string) => void }) {
  const root = useRef<HTMLDivElement>(null)
  const excalidraw = useRef<LockedDownApi | null>(null)
  const shownTheme = useRef(theme)
  shownTheme.current = theme
  const reported = useRef<{ signature: string; files: BinaryFiles } | null>(null)
  const initialData = useMemo(() => editorInput(drawing), [drawing])
  const admission = useMemo(
    () =>
      new Admission<Scene>(
        (scene) => editRefusal(fileText(scene), shownTheme.current),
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

  useEffect(
    () =>
      saver.attach(async () => {
        const scene = await admission.settled()
        return scene ? fileText(scene) : saver.saved.text
      }),
    [saver, admission]
  )

  useEffect(() => {
    const element = root.current
    if (element === null) return
    const touch = (event: Event) => {
      if (event.isTrusted) saver.touch()
    }
    const drop = (event: DragEvent) => {
      event.preventDefault()
      event.stopPropagation()
      const files = Array.from(event.dataTransfer?.files ?? [])
      const refusal = dropRefusal(files)
      if (refusal) return void toast.error(refusal)
      const api = excalidraw.current
      if (api === null) return
      touch(event)
      admission.arriving(insertImages(api, event, files).then(() => admission.change({ elements: api.getSceneElementsIncludingDeleted(), appState: api.getAppState(), files: api.getFiles() })))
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
        autoFocus
        aiEnabled={false}
        UIOptions={UI_OPTIONS}
        imageOptions={IMAGE_OPTIONS}
        validateEmbeddable={refuseEmbeds}
        generateIdForFile={chosenImage}
        onPaste={refusePaste}
        onLinkOpen={(element, event) => {
          event.preventDefault()
          if (element.link) openLink(element.link)
        }}
        onExcalidrawAPI={(api) => (excalidraw.current = api)}
        onChange={(elements, appState, files) => {
          const signature = signatureOf(elements, appState)
          if (signature === reported.current?.signature && files === reported.current.files) return
          reported.current = { signature, files }
          admission.change({ elements, appState, files })
          saver.change(signature)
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
function editorInput({ elements, files, background, settings }: DrawingScene): ExcalidrawInitialDataState {
  const created = Date.now()
  return {
    elements: elements as unknown as ExcalidrawInitialDataState["elements"],
    appState: { ...settings, viewBackgroundColor: background },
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
  return JSON.stringify([getSceneVersion(elements), FILED_STATE.map((field) => appState[field])])
}

/** Names an image the pinned Excalidraw inserts as it would, by the digest of its bytes, once they
 * are an image of the type it claims that a picture of the drawing draws: throwing stops the insert,
 * and the editor shows the message. */
async function chosenImage(file: File): Promise<string> {
  const verified = await verifiedImage(file)
  if (typeof verified === "string") throw new Error(verified)
  const digest = new Uint8Array(await crypto.subtle.digest(FILE_ID_DIGEST, await verified.arrayBuffer()))
  return Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join("")
}

function refusePaste(pasted: unknown): boolean {
  const refusal = pasteRefusal(pasted, MAX_IMAGE_BYTES)
  if (refusal) toast.error(refusal)
  return refusal === null
}

/** Puts the image files `files` into the drawing as images where `at` dropped them, once each is
 * verified, and none when one is not. */
async function insertImages(api: LockedDownApi, at: { clientX: number; clientY: number }, files: readonly File[]) {
  const verified = await Promise.all(files.map(verifiedImage))
  const refusal = verified.find((image) => typeof image === "string")
  if (refusal !== undefined) return void toast.error(refusal)
  if (!api.insertImages) return
  const { x, y } = viewportCoordsToSceneCoords(at, api.getAppState())
  await api.insertImages(verified as File[], x, y)
}
