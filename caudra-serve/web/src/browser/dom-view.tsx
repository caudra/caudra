import { useEffect, useEffectEvent, useRef, useState } from "react"
import type { BrowserFallback } from "@/store/browser"
import { AreaSelect } from "./area-select"
import { DomMenu } from "./dom-menu"
import {
  frameQueue,
  fromFrame,
  type DomMessage,
  type FrameMenu,
  type Hover
} from "./dom-messages"
import { resizeMessage } from "./input"
import type { BrowserViewProps } from "./screencast"

const FRAME_READY_TIMEOUT_MS = 15_000
const COARSE_POINTER = "(pointer: coarse)"

export type DomViewConnection = {
  capability: string | null
  frameTicket: (capability: string) => Promise<string>
  subscribe: (listener: (message: DomMessage) => void) => () => void
  fallback: (reason: BrowserFallback) => void
}

type Box = NonNullable<Hover["box"]>
type Sides = Box["margin"]

const outward = (sides: Sides) => sides.map((side) => Math.max(0, side))
const inset = (sides: Sides) => {
  const [top, right, bottom, left] = outward(sides)
  return { top: -top, right: -right, bottom: -bottom, left: -left }
}
const borders = (sides: Sides) => ({
  borderWidth: outward(sides)
    .map((side) => `${side}px`)
    .join(" ")
})

/** The element under the pointer while grabbing, drawn over the frame so the page cannot hide it. */
function Highlight({ box, label }: Hover) {
  if (!box) return null
  return (
    <div
      className="browser-dom-highlight"
      data-testid="browser-dom-highlight"
      style={{ left: box.x, top: box.y, width: box.width, height: box.height }}
    >
      <div
        className="browser-dom-highlight-margin"
        style={{ ...inset(box.margin), ...borders(box.margin) }}
      />
      <div className="browser-dom-highlight-padding" style={borders(box.padding)} />
      <span className="browser-dom-highlight-label">{label}</span>
    </div>
  )
}

export default function DomView({
  dom,
  send,
  ack,
  enabled,
  selection,
  grab,
  quote,
  target,
  area
}: BrowserViewProps & { dom: DomViewConnection }) {
  const frame = useRef<HTMLIFrameElement>(null)
  const [url, setUrl] = useState<string | null>(null)
  const [hover, setHover] = useState<Hover | null>(null)
  const [menu, setMenu] = useState<FrameMenu | null>(null)
  const queue = useRef<ReturnType<typeof frameQueue> | null>(null)
  const grabbing = grab?.on ?? false
  const viewState = useEffectEvent(() => ({ type: "state" as const, enabled, selection, grabbing }))
  const { capability, frameTicket, subscribe, fallback } = dom
  const picked = useEffectEvent((keep: boolean) => grab?.pick(keep))
  const canceled = useEffectEvent(() => grab?.cancel())

  useEffect(() => {
    if (!capability) return
    let disposed = false
    let seq = 0
    setUrl(null)
    const pending = frameQueue(
      (message) => frame.current?.contentWindow?.postMessage(message, "*"),
      () => fallback("frameFailed")
    )
    queue.current = pending
    const timeout = setTimeout(() => fallback("frameFailed"), FRAME_READY_TIMEOUT_MS)
    const receive = (event: MessageEvent) => {
      const message = fromFrame(event, frame.current?.contentWindow ?? null)
      if (!message) return
      switch (message.type) {
        case "ready":
          clearTimeout(timeout)
          pending.push(viewState())
          pending.ready()
          break
        case "input":
          if (!viewState().enabled) break
          seq += 1
          send({ type: "domInput", seq, input: message.input })
          break
        case "regions":
          ack({ type: "domRegions", nodes: message.nodes })
          break
        case "snapshot":
          ack({ type: "domSnapshot" })
          break
        case "fallback":
          fallback(message.reason)
          break
        case "log":
          console.debug("DOM view", message.text)
          break
        case "hover":
          setHover(message.box ? message : null)
          break
        case "pick":
          if (!viewState().grabbing) break
          picked(message.keep)
          send({ type: "domGrab", target: message.target })
          break
        case "grabCancel":
          canceled()
          break
        case "menu": {
          const { type: _, ...opened } = message
          setMenu(opened)
          break
        }
      }
    }
    window.addEventListener("message", receive)
    const unsubscribe = subscribe(pending.push)
    void frameTicket(capability)
      .then((next) => {
        if (!disposed) setUrl(next)
      })
      .catch(() => {
        if (!disposed) fallback("frameFailed")
      })
    return () => {
      disposed = true
      clearTimeout(timeout)
      window.removeEventListener("message", receive)
      unsubscribe()
      queue.current = null
    }
  }, [capability, frameTicket, subscribe, fallback, send, ack])

  useEffect(() => {
    queue.current?.push({ type: "state", enabled, selection, grabbing })
    if (!grabbing) setHover(null)
  }, [enabled, selection, grabbing])
  useEffect(() => {
    const element = frame.current
    if (!element || !url) return
    const resize = () => {
      const rect = element.getBoundingClientRect()
      if (rect.width && rect.height)
        ack(resizeMessage(rect, devicePixelRatio, matchMedia(COARSE_POINTER).matches))
    }
    const observer = new ResizeObserver(resize)
    observer.observe(element)
    resize()
    return () => observer.disconnect()
  }, [url, ack])

  return (
    <div className="browser-view browser-dom-view">
      {url ? (
        <div className="browser-dom-stage">
          <iframe
            ref={frame}
            className="browser-dom-frame"
            title="DOM browser page"
            src={url}
            sandbox="allow-scripts"
          />
          {grabbing && hover && <Highlight {...hover} />}
          {area && (
            <AreaSelect
              control={area}
              page={() => {
                const rect = frame.current?.getBoundingClientRect()
                return rect ? { rect, viewport: { width: rect.width, height: rect.height } } : null
              }}
            />
          )}
          {menu && (
            <DomMenu
              menu={menu}
              quote={quote ?? null}
              target={target ?? null}
              grab={(target) => send({ type: "domGrab", target })}
              close={() => setMenu(null)}
            />
          )}
        </div>
      ) : (
        <p className="browser-empty" role="status">
          Opening DOM view…
        </p>
      )}
    </div>
  )
}
