import { useEffect, useRef, useState } from "react"
import type { BrowserFallback } from "@/store/browser"
import { frameQueue, fromFrame, type DomMessage } from "./dom-messages"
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

export default function DomView({
  dom,
  send,
  ack,
  enabled,
  selection
}: BrowserViewProps & { dom: DomViewConnection }) {
  const frame = useRef<HTMLIFrameElement>(null)
  const [url, setUrl] = useState<string | null>(null)
  const queue = useRef<ReturnType<typeof frameQueue> | null>(null)
  const state = useRef({ type: "state" as const, enabled, selection })
  state.current = { type: "state", enabled, selection }
  const { capability, frameTicket, subscribe, fallback } = dom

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
          pending.push(state.current)
          pending.ready()
          break
        case "input":
          if (state.current.enabled) send({ type: "domInput", seq: ++seq, input: message.input })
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
    queue.current?.push(state.current)
  }, [enabled, selection])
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
        <iframe
          ref={frame}
          className="browser-dom-frame"
          title="DOM browser page"
          src={url}
          sandbox="allow-scripts"
        />
      ) : (
        <p className="browser-empty" role="status">
          Opening DOM view…
        </p>
      )}
    </div>
  )
}
