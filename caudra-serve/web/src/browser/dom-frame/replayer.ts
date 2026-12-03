import { Replayer, type playerConfig } from "@rrweb/replay"
import { EventType, IncrementalSource, type eventWithTime } from "@rrweb/types"
import type { FrameMessage, ToFrame } from "../dom-messages"
import type { DomTarget } from "@/browser/schema"
import type { Region } from "../client"
import { installInput, NO_HOVER } from "./input"
import { addsRegions } from "./regions"

const MAX_REGIONS = 16
const MAX_LOG_LENGTH = 4096
const STALE_INPUT_ERRORS = new Set(["document", "generation", "stale", "detached", "blocked"])
const GRAB_CURSOR = "* { cursor: crosshair !important; }"

type ReplayInternals = Pick<
  Replayer,
  "wrapper" | "iframe" | "config" | "service" | "startLive" | "on" | "getMirror" | "enableInteract"
> & {
  mouse: HTMLDivElement
  UNSAFE_replayCanvas: boolean
  setupDom(): void
  getCastFn: (event: eventWithTime, sync: boolean) => () => void
}
// rrweb 2.2.0's private hooks let the opaque frame replay without an inaccessible nested iframe.
const ReplayBase = Replayer as unknown as new (
  events: eventWithTime[],
  config: Partial<playerConfig>
) => ReplayInternals
class OwnDocumentReplayer extends ReplayBase {
  setupDom() {
    this.wrapper = document.createElement("div")
    this.mouse = document.createElement("div")
    this.wrapper.append(this.mouse)
    this.iframe = {
      contentDocument: document,
      contentWindow: window,
      style: {},
      setAttribute() {},
      removeAttribute() {},
      getAttribute() {
        return null
      }
    } as unknown as HTMLIFrameElement
    this.UNSAFE_replayCanvas = true
  }
}

const parentWindow = parent
const post = (message: FrameMessage) => parentWindow.postMessage(message, "*")
const localScroll = new Map<number, number>()
const remoteScroll = new Map<number, { left: number; top: number }>()
const composition = { node: null as number | null }
const overlays = new Map<number, HTMLCanvasElement>()
const overlayNodes = new WeakMap<Node, Node>()
const painting = new Map<number, object>()
let doc = ""
let generation = 0
let seeded = false
let enabled = false
let selection = ""
let applying = false
let grabbing = false
let installed: ReturnType<typeof installInput> | undefined
let regionKey = ""
let regionNodes: Element[] = []
const grabCursor = new CSSStyleSheet()
grabCursor.replaceSync(GRAB_CURSOR)

/** Shows the crosshair while grabbing. The copy may replace the document's adopted sheets, so
 * every change checks it again. */
function showGrab() {
  const sheets = document.adoptedStyleSheets
  const adopted = sheets.includes(grabCursor)
  if (grabbing && !adopted) document.adoptedStyleSheets = [...sheets, grabCursor]
  else if (!grabbing && adopted)
    document.adoptedStyleSheets = sheets.filter((sheet) => sheet !== grabCursor)
  installed?.refresh()
}
const replayer = new OwnDocumentReplayer([], {
  root: document.body,
  liveMode: true,
  mouseTail: false,
  showWarning: false,
  showDebug: false,
  useVirtualDom: false,
  triggerFocus: false,
  pauseAnimation: false,
  insertStyleRules: []
})
replayer.startLive(Date.now())
replayer.enableInteract()

function aim(original: Node, x?: number, y?: number): DomTarget | null {
  let node = overlayNodes.get(original) ?? original
  if (node.nodeType === Node.TEXT_NODE && node.parentNode) node = node.parentNode
  const id = replayer.getMirror().getId(node)
  if (id < 0 || !doc) return null
  const rect = node instanceof Element ? node.getBoundingClientRect() : null
  const fraction = (point: number | undefined, start: number, size: number) =>
    point === undefined || !size ? 0.5 : Math.max(0, Math.min(1, (point - start) / size))
  return {
    doc,
    generation,
    node: id,
    fx: rect ? fraction(x, rect.left, rect.width) : 0.5,
    fy: rect ? fraction(y, rect.top, rect.height) : 0.5
  }
}

function placeRegions() {
  for (const [id, canvas] of overlays) {
    const node = replayer.getMirror().getNode(id)
    if (!(node instanceof Element) || !node.isConnected) {
      canvas.remove()
      overlays.delete(id)
      continue
    }
    const rect = node.getBoundingClientRect()
    Object.assign(canvas.style, {
      left: `${rect.left}px`,
      top: `${rect.top}px`,
      width: `${rect.width}px`,
      height: `${rect.height}px`
    })
  }
}

function scanRegions() {
  const nodes: number[] = []
  regionNodes = []
  const scan = (root: Document | ShadowRoot) => {
    for (const node of root.querySelectorAll("*")) {
      if (node.shadowRoot) scan(node.shadowRoot)
      if (!node.matches("canvas,iframe") || overlayNodes.has(node)) continue
      const id = replayer.getMirror().getId(node)
      if (id > 0 && nodes.length < MAX_REGIONS) {
        nodes.push(id)
        regionNodes.push(node)
      }
    }
  }
  scan(document)
  const key = `${doc}:${generation}:${nodes.join(",")}`
  if (key !== regionKey) {
    regionKey = key
    post({ type: "regions", nodes })
  }
  placeRegions()
}

async function paintRegion({ header, jpeg }: Region) {
  if (header.doc !== doc || header.generation !== generation) return
  const node = replayer.getMirror().getNode(header.node)
  if (!(node instanceof Element)) return
  const token = {}
  painting.set(header.node, token)
  const bitmap = await createImageBitmap(new Blob([new Uint8Array(jpeg)], { type: "image/jpeg" }))
  try {
    if (
      painting.get(header.node) !== token ||
      header.doc !== doc ||
      header.generation !== generation ||
      !node.isConnected
    )
      return
    let canvas = node instanceof HTMLCanvasElement ? node : overlays.get(header.node)
    if (!canvas) {
      canvas = document.createElement("canvas")
      canvas.style.position = "fixed"
      canvas.setAttribute("aria-hidden", "true")
      overlayNodes.set(canvas, node)
      overlays.set(header.node, canvas)
      document.body.append(canvas)
    }
    const rect = node.getBoundingClientRect()
    const width =
      node instanceof HTMLCanvasElement ? node.width : Math.max(1, Math.round(rect.width))
    const height =
      node instanceof HTMLCanvasElement ? node.height : Math.max(1, Math.round(rect.height))
    if (canvas.width !== width) canvas.width = width
    if (canvas.height !== height) canvas.height = height
    const [left, top, right, bottom] = header.part
    canvas
      .getContext("2d")
      ?.drawImage(
        bitmap,
        left * width,
        top * height,
        (right - left) * width,
        (bottom - top) * height
      )
    placeRegions()
  } finally {
    bitmap.close()
  }
}

function custom(event: Extract<eventWithTime, { type: EventType.Custom }>) {
  const { tag } = event.data
  const payload = event.data.payload as {
    id?: number
    ids?: number[]
    modals?: number[]
    start?: number
    end?: number
    direction?: "forward" | "backward" | "none"
  }
  if (!payload || typeof payload !== "object") return
  const mirror = replayer.getMirror()
  if (tag === "toplayer") {
    const wanted = new Set((payload.ids ?? []).map((id) => mirror.getNode(id)))
    for (const node of document.querySelectorAll<HTMLElement>("[popover]")) {
      if (wanted.has(node) && !node.matches(":popover-open")) node.showPopover()
      else if (!wanted.has(node) && node.matches(":popover-open")) node.hidePopover()
    }
    const modals = new Set((payload.modals ?? []).map((id) => mirror.getNode(id)))
    for (const node of document.querySelectorAll("dialog")) {
      if (modals.has(node) && !node.matches(":modal")) {
        node.close()
        node.showModal()
      } else if (!modals.has(node) && node.matches(":modal")) node.close()
    }
    return
  }
  const node = payload.id === undefined ? null : mirror.getNode(payload.id)
  if (!(node instanceof HTMLElement)) return
  if (tag === "focus" && document.hasFocus()) node.focus({ preventScroll: true })
  if (tag === "blur") node.blur()
  if (
    tag === "caret" &&
    composition.node === null &&
    (node instanceof HTMLInputElement || node instanceof HTMLTextAreaElement) &&
    node.selectionStart !== null &&
    payload.start !== undefined &&
    payload.end !== undefined
  )
    node.setSelectionRange(payload.start, payload.end, payload.direction ?? "none")
}

function apply(message: Extract<ToFrame, { type: "domBatch" }>) {
  applying = true
  let regionsChanged = false
  let mutated = false
  try {
    if (doc !== message.doc || generation !== message.generation) {
      localScroll.clear()
      remoteScroll.clear()
      painting.clear()
      composition.node = null
    }
    doc = message.doc
    generation = message.generation
    for (const event of message.events as eventWithTime[]) {
      if (!seeded) {
        replayer.service.state.context.events.push(event)
        seeded = true
      }
      if (event.type === EventType.Custom) {
        custom(event)
        continue
      }
      if (event.type === EventType.FullSnapshot) {
        regionsChanged = true
        remoteScroll.set(event.data.node.id, {
          left: event.data.initialOffset.left,
          top: event.data.initialOffset.top
        })
      }
      if (event.type === EventType.IncrementalSnapshot) {
        if (event.data.source === IncrementalSource.Mutation) {
          mutated = true
          if (addsRegions(event.data.adds)) regionsChanged = true
        }
        if (event.data.source === IncrementalSource.Scroll) {
          if ((localScroll.get(event.data.id) ?? 0) > performance.now()) continue
          remoteScroll.set(event.data.id, { left: event.data.x, top: event.data.y })
        }
        if (event.data.source === IncrementalSource.Input && composition.node === event.data.id)
          continue
      }
      const sync = !(
        event.type === EventType.IncrementalSnapshot &&
        event.data.source === IncrementalSource.Selection
      )
      replayer.getCastFn(event, sync)()
    }
    if (regionsChanged || regionNodes.some((node) => !node.isConnected)) scanRegions()
    else if (mutated) placeRegions()
    showGrab()
  } catch (error) {
    post({ type: "log", text: String(error).slice(0, MAX_LOG_LENGTH) })
    post({ type: "fallback", reason: "frameFailed" })
  } finally {
    applying = false
  }
}

function receive(event: MessageEvent<ToFrame>) {
  if (event.source !== parentWindow || !event.data) return
  const message = event.data
  switch (message.type) {
    case "domBatch":
      apply(message)
      break
    case "region":
      void paintRegion(message.region).catch(() =>
        post({ type: "fallback", reason: "frameFailed" })
      )
      break
    case "state":
      enabled = message.enabled
      selection = message.selection
      grabbing = message.grabbing
      showGrab()
      break
    case "domInputResult":
      if (message.error && STALE_INPUT_ERRORS.has(message.error)) post({ type: "snapshot" })
      break
  }
}

replayer.on("fullsnapshot-rebuilded", () => {
  installed?.stop()
  overlays.clear()
  window.addEventListener("message", receive)
  post({ type: "hover", ...NO_HOVER })
  installed = installInput({
    aim,
    input: (input) => {
      if (enabled && !applying) post({ type: "input", input })
    },
    enabled: () => enabled,
    selection: () => selection,
    localScroll,
    remoteScroll,
    composition,
    applying: () => applying,
    moved: placeRegions,
    grabbing: () => grabbing,
    post
  })
  showGrab()
})
window.addEventListener("message", receive)
post({ type: "ready" })
