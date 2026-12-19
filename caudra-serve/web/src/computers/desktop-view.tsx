import { useCallback, useEffect, useEffectEvent, useRef, useState, type CSSProperties, type ReactNode } from "react"
import { useRouter } from "@tanstack/react-router"
import {
  CameraIcon,
  ClipboardCopyIcon,
  ClipboardIcon,
  ClipboardPasteIcon,
  InfoIcon,
  LoaderCircleIcon,
  MaximizeIcon,
  MinimizeIcon,
  MonitorIcon,
  PanelTopIcon,
  PlayIcon,
  RefreshCwIcon,
  RotateCwIcon,
  ScalingIcon,
  ScanIcon,
  ScrollTextIcon,
  SquareIcon,
  SquareTerminalIcon,
} from "lucide-react"
import { toast } from "sonner"

import type { ClientMessage, ShotArea } from "@/browser/schema"
import { reachingForPage } from "@/browser/take-over"
import type { ImageAttachment } from "@/composer/draft"
import {
  asPicture,
  chosenSize,
  comboMessages,
  desktopPlan,
  guestCursorCss,
  MATCH_WINDOW,
  matchedSize,
  PICTURES,
  SCREEN_SIZES,
  sizeValue,
  stripState,
} from "@/computers/desktop"
import type { Computer } from "@/computers/api"
import { fenceOf } from "@/computers/templates"
import {
  ACTUAL_SIZE,
  CLIPBOARD,
  CLIPBOARD_EMPTY,
  CLIPBOARD_NEEDS_CONTROL,
  CLIPBOARD_UNREADABLE,
  COMPUTER_DETAILS,
  COMPUTER_STOPPED,
  CONNECTING,
  COPY_CLIPBOARD,
  copiedFrom,
  DESKTOP_LABEL,
  DESKTOP_STARTING_UP,
  desktopFailed,
  desktopOf,
  disconnected,
  EXIT_FULL_SCREEN,
  FIRST_FRAME,
  FIT,
  FULL_SCREEN,
  GRAB,
  GRAB_ADDS_TO,
  GRAB_AREA,
  GRAB_DESKTOP,
  imageText,
  isRunning,
  isUp,
  keysGoTo,
  machineOffline,
  MATCH_WINDOW_LABEL,
  OPEN_IN_TAB,
  PICTURE,
  PICTURE_CHOICES,
  RECONNECTING,
  REFRESH_SCREEN,
  RESIZE_NEEDS_CONTROL,
  RESOLUTION,
  RETRY,
  screenText,
  screenshotName,
  SELECTING_AREA,
  SEND_CLIPBOARD,
  sentTo,
  SHOW_LOGS,
  STOP,
  STOP_COMPUTER,
  STOP_DETAIL,
  stopTitle,
  WAITS_FOR_DESKTOP,
} from "@/computers/text"
import { useNodeComputers } from "@/headless/use-computers"
import { useNodeFirewalls } from "@/headless/use-firewalls"
import type { NodeId } from "@/lib/node"
import { randomId } from "@/lib/random-id"
import { machineLabel, nodeOffline, useApp } from "@/store"
import { Annotator } from "#web/annotate/annotator"
import type { AreaControl } from "#web/browser/area-select"
import { sayUnavailable } from "#web/browser/control"
import Screencast, { type ScreencastHandle } from "#web/browser/screencast"
import { RunStepView } from "#web/browser/run"
import { base64Bytes } from "#web/browser/screenshot"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Button } from "#web/components/ui/button"
import { useTouchTargets } from "#web/hooks/use-mobile"
import { formatBytes } from "#web/lib/bytes"
import { copyText, couldNotCopy } from "#web/lib/clipboard"
import type { AppRouter } from "#web/router"
import { addToLabel, AddToSessionMenu, sendOrPick, useSessionPickerDialog } from "#web/sessions/send-to-session"
import { useSendTo } from "#web/sessions/use-send-to"
import { useOpenComputerDesktop, useOpenComputerTerminal } from "./address"
import { DisposableEnding, DisposableStatus, useDisposableDeadline } from "./disposable-status"
import { DesktopFirewall } from "./firewall-sheet"
import { DesktopLifecycle, useStopConfirm } from "./lifecycle"
import { OPEN_TERMINAL, START } from "./parts"
import { ConnectionBadge, HeaderMenu, Identity, MoreMenu, Toggle, type MenuSection } from "./desktop-header"
import { KeysMenu, PhoneKeyRow } from "./desktop-keys"
import { CompactStrip, ControlStrip, OwnershipAction, type StripProps } from "./desktop-strip"
import { useDesktop, type ScreenSize } from "./use-desktop"
import "#web/browser/browser.css"
import "./desktop.css"

const OFFLINE = {
  connecting: "The desktop is still connecting.",
  reconnecting: "The desktop is reconnecting.",
  failed: "The desktop connection failed. Choose Retry.",
  live: FIRST_FRAME,
} as const
/** Where the desktop's Fit or 1:1 choice is kept, per computer. */
const SCALE_KEY = "caudra-desktop-scale"
/** Where the desktop's picture choice is kept, per computer. */
const PICTURE_KEY = "caudra-desktop-picture"
/** Where the desktop's resolution choice is kept, per computer. */
const RESOLUTION_KEY = "caudra-desktop-resolution"
/** How long the viewport keeps its size before Match window resizes the desktop to it. */
const MATCH_DELAY_MS = 500
const ACTUAL = "1:1"
const PICTURE_OPTIONS = PICTURES.map((picture) => [picture, PICTURE_CHOICES[picture]] as const)
const RESOLUTION_OPTIONS = [
  [MATCH_WINDOW, MATCH_WINDOW_LABEL] as const,
  ...SCREEN_SIZES.map(([width, height]) => [sizeValue(width, height), screenText(width, height)] as const),
]
const PNG = "image/png"
/** What adds keeps the desktop in front: the toast's Open chat shows the session. */
const STAY = { stay: true }

type Region = Extract<ShotArea, { kind: "region" }>
type KeyboardLock = { lock?: () => Promise<void> }

/** Where a desktop shows: its own center tab, or the Desktop tab of its computer's page. */
export type DesktopPlace = "tab" | "detail"

/** The box the desktop canvas takes in the viewport: its own size at 1:1, else at most that, shrunk to fit both sides
 * in the screen's shape, so a run's target and the frame stay on the canvas. */
const screenFit = (size: ScreenSize, actual: boolean): CSSProperties => ({
  width: actual ? `${size.width}px` : `min(${size.width}px, 100cqw, calc(100cqh * ${size.width} / ${size.height}))`,
})

/** Where choice `key` is kept for computer `name` on `node`. */
const keptAt = (key: string, node: NodeId, name: string) => `${key}:${node}:${name}`

/** The part of `canvas`, all of it without `region`, as a PNG image attachment called `name`. */
function captured(canvas: HTMLCanvasElement, name: string, region: Region | null): ImageAttachment {
  const [x, y, width, height] = region ? [region.x, region.y, region.width, region.height] : [0, 0, canvas.width, canvas.height]
  const picture = document.createElement("canvas")
  picture.width = Math.round(width)
  picture.height = Math.round(height)
  picture.getContext("2d")?.drawImage(canvas, x, y, width, height, 0, 0, picture.width, picture.height)
  const url = picture.toDataURL(PNG)
  const data = url.slice(url.indexOf(",") + 1)
  return { id: randomId(), kind: "image", name, size: base64Bytes(data), mimeType: PNG, data }
}

const byteSize = (text: string) => formatBytes(new TextEncoder().encode(text).length)

/** Computer `name`'s desktop, which the user watches, takes over from the agent, and hands back, with keys, the
 * clipboard, screenshots, scale and full screen in its header. */
export function DesktopView({ node, name, place = "tab" }: { node: NodeId; name: string; place?: DesktopPlace }) {
  const offline = useApp((state) => nodeOffline(state, node))
  const { listing, images, error: unlisted } = useNodeComputers(node, !offline)
  const machine = useApp((state) => machineLabel(state, node))
  const startComputer = useApp((state) => state.startComputer)
  const stopComputer = useApp((state) => state.stopComputer)
  const openTerminal = useOpenComputerTerminal()
  const openDesktop = useOpenComputerDesktop()
  const router = useRouter({ warn: false }) as AppRouter | undefined
  const touch = useTouchTargets()
  const computer = listing ? (listing.find((listed) => listed.name === name) ?? null) : unlisted ? null : undefined
  const plan = desktopPlan(computer, offline)
  const connectable = plan.kind === "connect"
  const [picture, setPicture] = useState(() => asPicture(localStorage.getItem(keptAt(PICTURE_KEY, node, name))))
  const [resolution, setResolution] = useState(() => localStorage.getItem(keptAt(RESOLUTION_KEY, node, name)))
  const desktop = useDesktop(node, name, connectable, picture, computer ? fenceOf(computer) : undefined)
  const { connection, reason, error, control, cursor, guestCursor, run, size, health, decodeMs, socket, drawn, fresh, send, resize } = desktop
  const live = connection === "live"
  const unavailable = fresh ? null : OFFLINE[connection]
  const driving = run?.driving ?? null
  const step = driving && run?.step?.run === driving.run ? run.step : null
  const driven = control?.owner === "agent"

  const section = useRef<HTMLElement>(null)
  const viewport = useRef<HTMLDivElement>(null)
  const screencast = useRef<ScreencastHandle>(null)
  const keysTrigger = useRef<HTMLButtonElement>(null)
  const refocus = useRef(true)
  const [focused, setFocused] = useState(false)
  const [ignored, setIgnored] = useState(false)
  const [reaching] = useState(reachingForPage)
  const [sticky, setSticky] = useState<string[]>([])
  const [compact, setCompact] = useState(false)
  const [actual, setActual] = useState(() => localStorage.getItem(keptAt(SCALE_KEY, node, name)) === ACTUAL)
  const [fullscreen, setFullscreen] = useState(false)
  const [locked, setLocked] = useState(false)
  const [selecting, setSelecting] = useState(false)
  const [shot, setShot] = useState<ImageAttachment | null>(null)
  const [stopping, setStopping] = useState<Computer | null>(null)
  const stopConfirm = useStopConfirm(node, stopping ?? computer)
  const disposable = useDisposableDeadline(node, computer)
  useNodeFirewalls(node, !offline && !!computer)
  const [starting, setStarting] = useState(false)

  const sendTo = useSendTo({ kind: "other", key: `computer:${node}:${name}` }, control?.hold ? [{ id: control.hold.session, reason: WAITS_FOR_DESKTOP }] : [], STAY)
  const { choose, picker } = useSessionPickerDialog(sendTo)

  /** Lets the keyboard go, then focuses Keys unless a menu that opened takes the focus. */
  const release = useCallback(
    (focusKeys = true) => {
      if (!focused) return
      refocus.current = focusKeys
      screencast.current?.release()
    },
    [focused],
  )
  const released = useCallback(() => {
    if (refocus.current) keysTrigger.current?.focus()
    refocus.current = true
  }, [])
  const menuOpened = (open: boolean) => {
    if (open) release(false)
  }

  useEffect(() => {
    setIgnored(false)
    if (driven) release()
  }, [driven])
  useEffect(() => {
    if (!live) release()
  }, [live])

  useEffect(() => {
    const change = () => {
      const on = !!section.current && document.fullscreenElement === section.current
      setFullscreen(on)
      if (!on) setLocked(false)
    }
    document.addEventListener("fullscreenchange", change)
    return () => document.removeEventListener("fullscreenchange", change)
  }, [])

  const observeHeader = useCallback((header: HTMLDivElement | null) => {
    if (!header) return
    const measure = () => {
      if (header.offsetWidth === 0) return
      setCompact(getComputedStyle(header).getPropertyValue("--browser-compact").trim() === "1")
    }
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(header)
    return () => observer.disconnect()
  }, [])

  const sendToScreen = useCallback(
    (message: ClientMessage) => {
      if (driven && reaching(message)) setIgnored(true)
      if (sticky.length && message.type === "insertText" && [...message.text].length === 1) {
        for (const key of comboMessages([...sticky, message.text])) send(key)
        setSticky([])
        return
      }
      send(message)
    },
    [driven, reaching, send, sticky],
  )
  const press = (keys: string[]) => {
    if (driven) setIgnored(true)
    for (const key of comboMessages(keys)) send(key)
  }
  const takeOver = () => {
    setIgnored(false)
    send({ type: "takeControl" })
  }

  const stopSelecting = () => {
    setSelecting(false)
    desktop.freeze(false)
  }
  const grab = (region: Region | null) => {
    const canvas = screencast.current?.canvas()
    if (canvas?.width) setShot(captured(canvas, screenshotName(name, !!region), region))
  }
  const area: AreaControl | null = selecting
    ? {
        select: (region) => {
          grab(region)
          stopSelecting()
        },
        cancel: stopSelecting,
      }
    : null
  const cancelSelecting = useEffectEvent((event: KeyboardEvent) => {
    if (event.key !== "Escape") return
    event.preventDefault()
    event.stopPropagation()
    stopSelecting()
  })
  useEffect(() => {
    if (!selecting) return
    window.addEventListener("keydown", cancelSelecting, true)
    return () => window.removeEventListener("keydown", cancelSelecting, true)
  }, [selecting])

  const clipboardBlocked = unavailable ?? (control?.owner === "user" ? null : CLIPBOARD_NEEDS_CONTROL)
  const sendClipboard = async () => {
    const generation = desktop.holding()
    const text = await navigator.clipboard?.readText().catch(() => undefined)
    if (text === undefined) {
      toast.error(CLIPBOARD_UNREADABLE)
      return
    }
    const result = await desktop.clipboard(text, generation)
    if (result.error) toast.error(result.error)
    else toast(sentTo(byteSize(text)))
  }
  const copyClipboard = async () => {
    const result = await desktop.clipboard(null)
    if (result.error) return void toast.error(result.error)
    if (!result.text) return void toast(CLIPBOARD_EMPTY)
    try {
      await copyText(result.text)
      toast(copiedFrom(byteSize(result.text), result.truncated))
    } catch {
      toast.error(couldNotCopy(CLIPBOARD))
    }
  }

  const toggleActual = () => {
    if (actual) localStorage.removeItem(keptAt(SCALE_KEY, node, name))
    else localStorage.setItem(keptAt(SCALE_KEY, node, name), ACTUAL)
    setActual(!actual)
  }
  const choosePicture = (value: string) => {
    const chosen = asPicture(value)
    localStorage.setItem(keptAt(PICTURE_KEY, node, name), chosen)
    setPicture(chosen)
  }
  const holds = live && control?.owner === "user"
  const chooseResolution = (value: string) => {
    if (!holds) return sayUnavailable(unavailable ?? RESIZE_NEEDS_CONTROL)
    localStorage.setItem(keptAt(RESOLUTION_KEY, node, name), value)
    setResolution(value)
    const fixed = chosenSize(value)
    if (fixed) resize(fixed.width, fixed.height)
  }
  const matching = holds && resolution === MATCH_WINDOW
  const match = useEffectEvent((element: HTMLElement) => {
    const wanted = matchedSize(element.clientWidth, element.clientHeight)
    if (size?.width !== wanted.width || size.height !== wanted.height) resize(wanted.width, wanted.height)
  })
  useEffect(() => {
    const element = viewport.current
    if (!matching || !element) return
    let timer: ReturnType<typeof setTimeout> | undefined
    const observer = new ResizeObserver(() => {
      clearTimeout(timer)
      timer = setTimeout(() => match(element), MATCH_DELAY_MS)
    })
    observer.observe(element)
    return () => {
      clearTimeout(timer)
      observer.disconnect()
    }
  }, [matching])
  const toggleFullscreen = async () => {
    if (fullscreen) return void document.exitFullscreen()
    await section.current?.requestFullscreen()
    const keyboard = (navigator as Navigator & { keyboard?: KeyboardLock }).keyboard
    try {
      await keyboard?.lock?.()
      setLocked(!!keyboard?.lock)
    } catch {
      setLocked(false)
    }
  }
  const showDetails = () => void router?.navigate({ to: "/hub/computers/$node/$name", params: { node, name } })
  const start = async () => {
    if (!computer) return
    setStarting(true)
    const refusal = await startComputer(node, computer)
    setStarting(false)
    if (refusal) toast.error(refusal.error)
  }
  const stop = async () => {
    if (!stopping) return
    const refusal = await stopComputer(node, stopping)
    if (refusal) toast.error(refusal.error)
  }

  const grabActions = [
    { label: GRAB_DESKTOP, icon: MonitorIcon, unavailable, run: () => grab(null) },
    {
      label: GRAB_AREA,
      icon: ScanIcon,
      unavailable,
      run: () => {
        desktop.freeze(true)
        setSelecting(true)
      },
    },
  ]
  const clipboardActions = [
    { label: SEND_CLIPBOARD, icon: ClipboardPasteIcon, unavailable: clipboardBlocked, run: () => void sendClipboard() },
    { label: COPY_CLIPBOARD, icon: ClipboardCopyIcon, unavailable: clipboardBlocked, run: () => void copyClipboard() },
  ]
  const viewActions = [
    { label: actual ? FIT : ACTUAL_SIZE, icon: ScalingIcon, unavailable: null, run: toggleActual },
    { label: fullscreen ? EXIT_FULL_SCREEN : FULL_SCREEN, icon: fullscreen ? MinimizeIcon : MaximizeIcon, unavailable: null, run: () => void toggleFullscreen() },
  ]
  const moreActions = [
    {
      label: OPEN_TERMINAL,
      icon: SquareTerminalIcon,
      unavailable: computer && !isRunning(computer) ? COMPUTER_STOPPED : null,
      run: () => void openTerminal(node, name).then((refused) => refused && toast.error(refused)),
    },
    place === "detail"
      ? { label: OPEN_IN_TAB, icon: PanelTopIcon, unavailable: null, run: () => openDesktop(node, name) }
      : { label: COMPUTER_DETAILS, icon: InfoIcon, unavailable: null, run: showDetails },
    { label: REFRESH_SCREEN, icon: RefreshCwIcon, unavailable: live ? null : OFFLINE[connection], run: desktop.refresh },
    ...(stopConfirm && computer ? [{ label: STOP_COMPUTER, icon: SquareIcon, unavailable: !isUp(computer) ? COMPUTER_STOPPED : null, run: () => setStopping(computer) }] : []),
  ]
  const desktopTools = connectable && !compact
  const screenSections: MenuSection[] = connectable
    ? [
        { label: PICTURE, choice: { value: picture, options: PICTURE_OPTIONS, choose: choosePicture }, actions: [] },
        {
          label: RESOLUTION,
          choice: {
            value: resolution === MATCH_WINDOW ? MATCH_WINDOW : size ? sizeValue(size.width, size.height) : "",
            options: RESOLUTION_OPTIONS,
            choose: chooseResolution,
          },
          actions: [],
        },
      ]
    : []
  const moreSections: MenuSection[] = connectable && compact
    ? [
        { label: GRAB, actions: grabActions },
        { label: CLIPBOARD, actions: clipboardActions },
        { actions: viewActions },
        ...screenSections,
        { actions: moreActions },
      ]
    : [...screenSections, { actions: moreActions }]

  const stripProps: StripProps = {
    state: stripState({ error, control, ignored, capture: focused ? { name, locked: fullscreen && locked } : null, run }),
    control,
    send,
    unavailable,
    takeOver,
    keepWatching: () => setIgnored(false),
    dismissError: desktop.dismissError,
    release: () => release(),
  }
  const showStrip = connectable && (!!control || !!error)
  /** Whether keys reach the desktop: the user controls it or its canvas holds the keyboard. */
  const typing = control?.owner === "user" || focused
  const screenStyle: CSSProperties | null = size && { aspectRatio: `${size.width} / ${size.height}`, height: "auto", ...screenFit(size, actual) }

  return (
    <section ref={section} className="browser-panel desktop-view" aria-label={desktopOf(name)} data-testid="desktop-view">
      <div ref={observeHeader} className="browser-toolbar desktop-header">
        <Identity
          node={node}
          name={place === "detail" ? null : name}
          computer={computer ?? null}
          image={computer ? imageText(computer, images) : null}
          machine={machine}
          connection={connectable ? connection : null}
          health={health}
          decodeMs={decodeMs}
          size={size}
        />
        <div className="browser-tools">
          {connectable && <ConnectionBadge connection={connection} health={health} />}
          {compact && <OwnershipAction control={control} send={send} unavailable={unavailable} takeOver={takeOver} />}
          {desktopTools && (
            <HeaderMenu label={GRAB} icon={CameraIcon} sections={[{ actions: grabActions }]} onOpenChange={menuOpened} testId="desktop-grab">
              <AddToSessionMenu sendTo={sendTo} choose={choose} heading={GRAB_ADDS_TO} />
            </HeaderMenu>
          )}
          {connectable && <KeysMenu press={press} unavailable={unavailable} onOpenChange={menuOpened} trigger={keysTrigger} captured={focused && control?.owner === "user" ? keysGoTo(name) : null} />}
          {desktopTools && (
            <HeaderMenu label={CLIPBOARD} icon={ClipboardIcon} sections={[{ actions: clipboardActions }]} onOpenChange={menuOpened} testId="desktop-clipboard" />
          )}
          {desktopTools && <Toggle label={ACTUAL_SIZE} icon={ScalingIcon} pressed={actual} toggle={toggleActual} testId="desktop-actual-size" />}
          {desktopTools && (
            <Toggle label={FULL_SCREEN} icon={fullscreen ? MinimizeIcon : MaximizeIcon} pressed={fullscreen} toggle={() => void toggleFullscreen()} testId="desktop-full-screen" />
          )}
          {computer && disposable === null && computer.state !== "creating" && !offline && <DesktopFirewall node={node} computer={computer} opened={() => release(false)} />}
          {computer && disposable !== null && <DisposableStatus node={node} computer={computer} deadline={disposable} opened={() => release(false)} />}
          <MoreMenu sections={moreSections} onOpenChange={menuOpened} />
        </div>
      </div>
      {computer && <DesktopLifecycle node={node} computer={computer} />}
      {computer && disposable !== null && <DisposableEnding node={node} computer={computer} deadline={disposable} />}
      {connectable && (showStrip ? compact ? <CompactStrip {...stripProps} /> : <ControlStrip {...stripProps} /> : <div className="desktop-strip" aria-hidden />)}
      <div
        ref={viewport}
        className="browser-viewport desktop-viewport"
        data-scale={actual ? "actual" : "fit"}
        data-owner={control?.owner}
        data-focused={focused || undefined}
        data-dimmed={connectable && size && !live ? true : undefined}
        data-sized={size ? true : undefined}
        style={size ? ({ "--screen-width": `${size.width}px`, "--screen-ratio": `${size.width} / ${size.height}` } as CSSProperties) : undefined}
      >
        {connectable && (
          <Screencast
            key={socket}
            subscribe={desktop.subscribe}
            send={sendToScreen}
            ack={send}
            enabled={fresh}
            cursor={cursor}
            pageCursor={control?.owner === "user" ? guestCursorCss(guestCursor) : null}
            marksCursor
            selection=""
            label={DESKTOP_LABEL}
            touchAsMouse
            typedAsText
            refresh={desktop.refresh}
            onDecode={desktop.decoded}
            onFocusChange={setFocused}
            onRelease={released}
            handle={screencast}
            agentAction={false}
            keyboardButton={control?.owner !== "agent"}
            area={area}
          >
            {screenStyle && <div className="desktop-frame" style={screenStyle} aria-hidden />}
            {step && size && <RunStepView step={step} size={size} fit={screenFit(size, actual)} />}
          </Screencast>
        )}
        <CanvasState
          plan={plan}
          connection={connection}
          reason={reason}
          drawn={drawn}
          machine={machine ?? node}
          retry={desktop.retry}
          start={() => void start()}
          starting={starting}
          showLogs={showDetails}
        />
        {selecting && (
          <p className="browser-stage-hint" role="status">
            {SELECTING_AREA}
          </p>
        )}
      </div>
      {connectable && touch && typing && <PhoneKeyRow press={press} sticky={sticky} setSticky={setSticky} unavailable={unavailable} />}
      {shot && (
        <Annotator
          image={shot}
          title={shot.name}
          confirmLabel={addToLabel(sendTo.target)}
          close={() => setShot(null)}
          save={(image) => {
            sendOrPick(sendTo, () => ({ attachments: [image] }))
            return true
          }}
        />
      )}
      {picker}
      <ConfirmAction
        title={stopTitle(name)}
        detail={stopConfirm?.detail ?? STOP_DETAIL}
        confirm={stopConfirm?.confirm ?? STOP}
        open={stopping !== null}
        onOpenChange={(open) => { if (!open) setStopping(null) }}
        onConfirm={() => void stop()}
        testId="desktop-stop-confirm"
      />
    </section>
  )
}

/** What the viewport says over or instead of the screen: the record's reason not to connect, else how the
 * connection stands until the first frame, and over the last frame while it reconnects. */
function CanvasState({
  plan,
  connection,
  reason,
  drawn,
  machine,
  retry,
  start,
  starting,
  showLogs,
}: {
  plan: ReturnType<typeof desktopPlan>
  connection: keyof typeof OFFLINE
  reason: string | null
  drawn: boolean
  machine: string
  retry: () => void
  start: () => void
  starting: boolean
  showLogs: () => void
}) {
  switch (plan.kind) {
    case "loading":
      return <Shown>{CONNECTING}</Shown>
    case "offline":
      return <Shown>{machineOffline(machine)}</Shown>
    case "starting":
      return <Shown>{DESKTOP_STARTING_UP}</Shown>
    case "stopped":
      return (
        <Shown
          action={
            plan.startable && (
              <Button size="sm" disabled={starting} onClick={start} className="pointer-coarse:min-h-11" data-testid="desktop-start">
                <PlayIcon />
                {START}
              </Button>
            )
          }
        >
          {COMPUTER_STOPPED}
        </Shown>
      )
    case "failed":
      return (
        <Shown
          alert
          action={
            <Button size="sm" variant="outline" onClick={showLogs} className="pointer-coarse:min-h-11" data-testid="desktop-show-logs">
              <ScrollTextIcon />
              {SHOW_LOGS}
            </Button>
          }
        >
          {desktopFailed(plan.reason)}
        </Shown>
      )
    case "connect":
      switch (connection) {
        case "failed":
          return (
            <Shown
              alert
              action={
                <Button size="sm" variant="outline" onClick={retry} className="pointer-coarse:min-h-11" data-testid="desktop-canvas-retry">
                  <RotateCwIcon />
                  {RETRY}
                </Button>
              }
            >
              {disconnected(reason)}
            </Shown>
          )
        case "connecting":
          return <Shown>{CONNECTING}</Shown>
        case "reconnecting":
          return <Shown spinner>{RECONNECTING}</Shown>
        case "live":
          return drawn ? null : <Shown>{FIRST_FRAME}</Shown>
      }
  }
}

function Shown({ children, action, spinner = false, alert = false }: { children: ReactNode; action?: ReactNode; spinner?: boolean; alert?: boolean }) {
  return (
    <div className="desktop-canvas-state" data-testid="desktop-canvas-state">
      <div className="desktop-canvas-message">
        <p role={alert ? "alert" : "status"}>
          {spinner && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
          {children}
        </p>
        {action}
      </div>
    </div>
  )
}
