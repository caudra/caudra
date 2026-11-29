import "@excalidraw/excalidraw/index.css"
import "./drawing-editor.css"
import { CaptureUpdateAction, Excalidraw, getNonDeletedElements, getSceneVersion, MainMenu, newElementWith, serializeAsJSON } from "@excalidraw/excalidraw"
import type { OrderedExcalidrawElement } from "@excalidraw/excalidraw/element/types"
import type { AppState, BinaryFiles, ExcalidrawImperativeAPI, ExcalidrawInitialDataState, ExcalidrawProps } from "@excalidraw/excalidraw/types"
import { useEffect, useMemo, useRef } from "react"
import { toast } from "sonner"

import { dropRefusal, ImageGate, imageRefusal, pasteRefusal, sceneRefusal } from "./drawing-guards"
import type { DrawingSaver } from "./drawing-saver"
import { IMAGE_TOO_HEAVY } from "./drawing-words"

declare global {
  interface Window {
    /** What Excalidraw writes as the `source` of a file it saves. */
    EXCALIDRAW_EXPORT_SOURCE?: string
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
 * this on its longest side shrinks to it as it goes in, and one still over the bytes is refused. */
const IMAGE_OPTIONS: ExcalidrawProps["imageOptions"] = { maxWidthOrHeight: 1440, maxFileSizeBytes: 4 * 1024 * 1024 }
/** The fields of the editor's state a file keeps, as `serializeAsJSON` writes them. */
const FILED_STATE = ["viewBackgroundColor", "gridSize", "gridStep", "gridModeEnabled", "lockedMultiSelections"] as const
const LOCAL = "local"
/** What the person does in the editor that marks a change after it as theirs. */
const TOUCHES = ["pointerdown", "keydown", "paste"] as const

type Scene = { elements: readonly OrderedExcalidrawElement[]; appState: AppState; files: BinaryFiles }

window.EXCALIDRAW_EXPORT_SOURCE = FILE_SOURCE
const refuseEmbeds = () => false
const redropped = new WeakSet<Event>()

/** Excalidraw on the drawing file `text`, whose changes `saver` saves, with every way to open,
 * export or share a drawing, embed the web, or reach a library taken out. Links open through
 * `openLink`. */
export default function DrawingEditor({ text, title, theme, saver, openLink }: { text: string; title: string; theme: "light" | "dark"; saver: DrawingSaver; openLink: (href: string) => void }) {
  const scene = useRef<Scene | null>(null)
  const root = useRef<HTMLDivElement>(null)
  const excalidraw = useRef<ExcalidrawImperativeAPI | null>(null)
  const images = useMemo(() => new ImageGate(), [])
  const initialData = useMemo(() => openedScene(text), [text])

  /** Takes the image elements `ids` back out of the scene, past undo, and says why. */
  const leaveOut = (ids: ReadonlySet<string>) => {
    const api = excalidraw.current
    if (api === null || ids.size === 0) return
    api.updateScene({
      elements: api.getSceneElementsIncludingDeleted().map((element) => (ids.has(element.id) ? newElementWith(element, { isDeleted: true }) : element)),
      appState: { selectedElementIds: {} },
      captureUpdate: CaptureUpdateAction.NEVER,
    })
    toast.error(IMAGE_TOO_HEAVY)
  }

  useEffect(() => saver.attach(() => (scene.current ? fileText(scene.current) : saver.saved.text)), [saver])

  useEffect(() => {
    const element = root.current
    if (element === null) return
    const touch = (event: Event) => {
      if (event.isTrusted) saver.touch()
    }
    const drop = (event: DragEvent) => {
      if (redropped.has(event)) return
      event.preventDefault()
      event.stopPropagation()
      const transfer = event.dataTransfer
      if (transfer === null) return
      const refusal = dropRefusal(transfer.files)
      if (refusal) return void toast.error(refusal)
      touch(event)
      void redrop(event, Array.from(transfer.files))
    }
    for (const kind of TOUCHES) element.addEventListener(kind, touch, true)
    element.addEventListener("drop", drop, true)
    return () => {
      for (const kind of TOUCHES) element.removeEventListener(kind, touch, true)
      element.removeEventListener("drop", drop, true)
    }
  }, [saver])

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
          const shown = { elements, appState, files }
          scene.current = shown
          saver.change(signature(elements, appState))
          void images.refused(elements, files, () => fileText(shown)).then(leaveOut)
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

/** The scene the file `text` holds, as Excalidraw opens it, framed to show all of it. */
function openedScene(text: string): ExcalidrawInitialDataState {
  const { elements, appState, files } = JSON.parse(text) as ExcalidrawInitialDataState
  return { elements, appState, files, scrollToContent: true }
}

/** The file's text for `scene`, without the elements it deleted or their images. */
function fileText({ elements, appState, files }: Scene): string {
  return serializeAsJSON(getNonDeletedElements(elements), appState, files, LOCAL)
}

/** What changes whenever what a save writes of the scene does. */
function signature(elements: readonly OrderedExcalidrawElement[], appState: AppState): string {
  return JSON.stringify([getSceneVersion(elements), FILED_STATE.map((field) => appState[field])])
}

/** Lets the pinned Excalidraw name an image it inserts by its own rule, once it is of a type a
 * picture of the drawing draws: throwing stops the insert, and the editor shows the message. */
function chosenImage(file: File): string {
  const refusal = imageRefusal(file)
  if (refusal) throw new Error(refusal)
  return ""
}

function refusePaste(pasted: Parameters<NonNullable<ExcalidrawProps["onPaste"]>>[0]): boolean {
  const refusal = pasteRefusal(pasted)
  if (refusal) toast.error(refusal)
  return refusal === null
}

/** Drops `files` again where `event` dropped them, once none is a PNG holding a whole scene, so the
 * package takes them as images. */
async function redrop({ target, clientX, clientY, shiftKey }: DragEvent, files: File[]) {
  const refusal = await sceneRefusal(files)
  if (refusal) return void toast.error(refusal)
  const transfer = new DataTransfer()
  for (const file of files) transfer.items.add(file)
  const again = new DragEvent("drop", { bubbles: true, cancelable: true, clientX, clientY, shiftKey, dataTransfer: transfer })
  redropped.add(again)
  target?.dispatchEvent(again)
}
