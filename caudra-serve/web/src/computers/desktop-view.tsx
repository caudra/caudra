import { useCallback, useEffect, useRef, useState, type CSSProperties } from "react"
import { MonitorIcon, Undo2Icon } from "lucide-react"

import type { ClientMessage } from "@/browser/schema"
import { ownerControl, reachingForPage } from "@/browser/take-over"
import {
  forDesktop,
  guestCursorCss,
  type DesktopClientMessage,
  type DesktopControl,
  type DesktopCursor,
  type DesktopMessage,
  type DesktopRun,
  type GuestCursor,
} from "@/computers/desktop"
import { DESKTOP_LABEL } from "@/computers/text"
import { signedIn } from "@/lib/api"
import type { NodeId } from "@/lib/node"
import { connectViewer, type ConnectionState } from "#web/browser/connection"
import { Control } from "#web/browser/control"
import { HAND_BACK, HoldBar } from "#web/browser/hold"
import { RunBar, RunStepView } from "#web/browser/run"
import Screencast from "#web/browser/screencast"
import { ASK_TAKE_OVER_DESKTOP, TakeOverBar } from "#web/browser/take-over"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { usePageVisible } from "#web/hooks/use-page-visible"
import { connectDesktop, type DesktopFrame } from "./desktop-client"
import "#web/browser/browser.css"

const DESKTOP = "desktop"
const NOUN = "Desktop"
const CONNECTION: Record<Exclude<ConnectionState, "live">, string> = {
  connecting: "Connecting…",
  reconnecting: "Reconnecting…",
  failed: "Disconnected",
}
export const USER_HOLDS = "You control this desktop. The agent cannot use it until you hand it back."
export const DESKTOP_DRIVING = "Agent is driving. Take over to use the desktop."
const OFFLINE: Record<Exclude<ConnectionState, "live">, string> = {
  connecting: "The desktop is still connecting.",
  reconnecting: "The desktop is reconnecting.",
  failed: "The desktop connection failed.",
}

type Listener = (frame: DesktopFrame) => void
type ScreenSize = { width: number; height: number }

/** The box the desktop canvas takes in the viewport: its own size at most, shrunk to fit both
 * sides in the screen's shape, so a run's target stays on its element. */
const screenBox = (size: ScreenSize): CSSProperties => ({
  width: `min(${size.width}px, 100cqw, calc(100cqh * ${size.width} / ${size.height}))`,
})

/** The desktop of computer `name` on `node` while the page is visible: who controls it, where the
 * agent's pointer last landed, and its frames for the one screen that subscribes. */
function useDesktop(node: NodeId, name: string) {
  const visible = usePageVisible()
  const [connection, setConnection] = useState<ConnectionState>("connecting")
  const [error, setError] = useState<string | null>(null)
  const [control, setControl] = useState<DesktopControl | null>(null)
  const [cursor, setCursor] = useState<DesktopCursor | null>(null)
  const [guestCursor, setGuestCursor] = useState<GuestCursor | null>(null)
  const [run, setRun] = useState<DesktopRun | null>(null)
  const [size, setSize] = useState<ScreenSize | null>(null)
  const viewer = useRef<{ send: (message: DesktopClientMessage) => void } | null>(null)
  const shown = useRef<DesktopControl | null>(null)
  const listener = useRef<Listener | null>(null)
  /** Frames that came before the screen subscribed. Each draws over the ones before, so none is dropped. */
  const waiting = useRef<DesktopFrame[]>([])

  const send = useCallback((message: ClientMessage) => {
    const sent = forDesktop(message, shown.current)
    if (sent) viewer.current?.send(sent)
  }, [])
  const refresh = useCallback(() => viewer.current?.send({ type: "refresh" }), [])
  const subscribe = useCallback((next: Listener) => {
    listener.current = next
    for (const frame of waiting.current.splice(0)) next(frame)
    return () => {
      if (listener.current === next) listener.current = null
    }
  }, [])

  useEffect(() => {
    if (!visible) return
    const socket = connectViewer<DesktopMessage, DesktopFrame, never, DesktopClientMessage>(
      (events) => connectDesktop(signedIn(fetch, localStorage), node, name, events),
      {
        state: (state, reason) => {
          if (state !== "live") {
            waiting.current = []
            setGuestCursor(null)
          }
          setConnection(state)
          setError(reason ?? null)
        },
        frame: (frame) => {
          const { width, height } = frame.header
          setSize((shown) => (shown?.width === width && shown.height === height ? shown : { width, height }))
          if (listener.current) listener.current(frame)
          else waiting.current.push(frame)
        },
        message: (message) => {
          switch (message.type) {
            case "control":
              shown.current = { owner: message.owner, generation: message.generation, hold: message.hold }
              setControl(shown.current)
              if (message.owner === "user") setCursor(null)
              break
            case "agentCursor":
              setCursor({ x: message.x, y: message.y, action: message.action })
              break
            case "cursor":
              setGuestCursor({ png: message.png, x: message.x, y: message.y })
              break
            case "run":
              setRun({ driving: message.driving, step: message.step })
              break
            case "error":
              setError(message.message)
              break
          }
        },
      },
      undefined,
      NOUN,
    )
    viewer.current = socket
    return () => {
      socket.close()
      viewer.current = null
    }
  }, [node, name, visible])

  return { connection, error, control, cursor, guestCursor, run, size, send, refresh, subscribe }
}

/** Computer `name`'s desktop, which the user watches, takes over from the agent, and hands back. */
export function DesktopView({ node, name }: { node: NodeId; name: string }) {
  const { connection, error, control, cursor, guestCursor, run, size, send, refresh, subscribe } = useDesktop(node, name)
  const driving = run?.driving ?? null
  const step = driving && run?.step?.run === driving.run ? run.step : null
  const [reaching] = useState(reachingForPage)
  const [asked, setAsked] = useState(false)
  const driven = control?.owner === "agent"
  useEffect(() => {
    setAsked(false)
  }, [driven])
  const sendToScreen = useCallback(
    (message: ClientMessage) => {
      if (driven && reaching(message)) setAsked(true)
      send(message)
    },
    [driven, reaching, send],
  )
  const live = connection === "live"
  const unavailable = live ? null : OFFLINE[connection]
  const owner = control && ownerControl(control, DESKTOP)
  return (
    <section className="browser-panel" aria-label={`${name} desktop`} data-testid="desktop-view">
      <div className="browser-toolbar">
        <div className="browser-tools">
          <span role="status" className="browser-connection">
            {!live && CONNECTION[connection]}
          </span>
          {owner && control && (
            <Control
              className="browser-button browser-owner"
              unavailable={unavailable}
              aria-label={owner.title}
              title={owner.title}
              data-owner={control.owner}
              data-testid="desktop-owner"
              onClick={() => send({ type: owner.claim })}
            >
              <StatusPill size="sm" tone={driven ? "busy" : "muted"} label={owner.chip} />
            </Control>
          )}
        </div>
      </div>
      {error && (
        <Notice tone="danger" role="alert">
          {error}
        </Notice>
      )}
      {driving && <RunBar driving={driving} send={send} unavailable={unavailable} chip={DESKTOP_DRIVING} endable />}
      {driven && asked && <TakeOverBar send={send} unavailable={unavailable} dismiss={() => setAsked(false)} ask={ASK_TAKE_OVER_DESKTOP} />}
      {control?.hold && <HoldBar hold={control.hold} send={send} unavailable={unavailable} held={DESKTOP} />}
      {control?.owner === "user" && !control.hold && (
        <div className="browser-run" data-testid="desktop-user-holds">
          <Notice tone="info" role="status">
            {USER_HOLDS}
          </Notice>
          <Button size="sm" className="self-start" disabled={!!unavailable} onClick={() => send({ type: "handBack" })}>
            <Undo2Icon />
            {HAND_BACK}
          </Button>
        </div>
      )}
      <div className="browser-viewport flex min-h-0 flex-1 flex-col [container-type:size] [&_.browser-canvas]:w-auto [&_.browser-canvas]:max-w-full">
        {live ? (
          <Screencast
            subscribe={subscribe}
            send={sendToScreen}
            ack={send}
            enabled
            cursor={cursor}
            pageCursor={control?.owner === "user" ? guestCursorCss(guestCursor) : null}
            marksCursor
            selection=""
            label={DESKTOP_LABEL}
            touchAsMouse
            typedAsText
            refresh={refresh}
          />
        ) : (
          <div className="browser-empty">
            <MonitorIcon />
            <p>{CONNECTION[connection]}</p>
          </div>
        )}
        {live && step && size && <RunStepView step={step} size={size} fit={screenBox(size)} />}
      </div>
    </section>
  )
}
