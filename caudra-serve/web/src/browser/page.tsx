import { useCallback, useEffect, useEffectEvent, useId, useRef, useState } from "react"
import { toast } from "sonner"
import {
  ArrowLeftIcon,
  ArrowRightIcon,
  CameraIcon,
  CrosshairIcon,
  FullscreenIcon,
  GlobeIcon,
  HandIcon,
  LayersIcon,
  LoaderCircleIcon,
  NetworkIcon,
  RotateCwIcon,
  ScanIcon,
  SquareIcon,
  SquareTerminalIcon,
  Undo2Icon,
  VenetianMaskIcon,
  XIcon,
  type LucideIcon
} from "lucide-react"
import { Annotator } from "#web/annotate/annotator"
import type { CenterTab, TabId } from "@/center/model"
import type { Context } from "@/composer/draft"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { TransferProgress } from "#web/components/surfaces/transfer-progress"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { DropdownMenu, DropdownMenuContent, DropdownMenuLabel, DropdownMenuSeparator, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { useQuietState } from "#web/hooks/use-quiet-state"
import { useApp } from "@/store"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { randomId } from "@/lib/random-id"
import type { ConnectionState } from "./connection"
import { consoleContext, type ConsoleLine } from "./console"
import { ConsoleButton, ConsolePanel, ConsoleSheet } from "./console-drawer"
import { Control } from "./control"
import { fallbackText } from "./dom-messages"
import { receiveGrab, selectionContext } from "./grab"
import { ActionItem, BrowserMenu, type MenuAction } from "./menu"
import { INCOGNITO, installing, installTitle, installTransfer } from "./model"
import { groupPorts, PortSections, useBrowserProject } from "./ports"
import { ProfilePicker } from "./profile-picker"
import { SandboxRefused, UnsandboxedNotice } from "./sandbox"
import type { BrowserStatus, ClientMessage, Flavor, InstallProgress, ListeningPort, ShotArea, Tab } from "@/browser/schema"
import { ownerControl, reachingForPage } from "@/browser/take-over"
import { ApprovalBar, ApprovalTarget } from "./approval"
import { BlockedRequests } from "./blocked"
import { EmulationBadge, RoutesBadge } from "./badges"
import { CapturesButton, captureActions, useCaptures } from "./captures"
import { DownloadNotice, DownloadsButton, useDownloadActions } from "./downloads"
import { HoldBar } from "./hold"
import { RunBar, RunStepOverlay } from "./run"
import { RUNNING_BROWSERS, RunningBrowsers } from "./running"
import { receiveScreenshot, type ReceivedShot } from "./screenshot"
import { BrowserHome } from "./home"
import { BrowserSplit } from "./split"
import { TakeOverBar } from "./take-over"
import { useBrowserPage, type BrowserSession } from "./use-browser"
import { BrowserView } from "./views"
import type { Candidate, Linked } from "@/sessions/send-to"
import { type SendTo, type SendToOptions, useSendTo } from "#web/sessions/use-send-to"
import { ADD_TO_SESSION, addToLabel, useSessionPickerDialog } from "#web/sessions/send-to-session"
import "./browser.css"

const BROWSER_INSTALLED = "Browser installed. Connecting…"
const OFFLINE: Record<Exclude<ConnectionState, "live"> | "paused", string> = {
  connecting: "The browser is still connecting.",
  reconnecting: "The browser is reconnecting.",
  failed: "The browser connection failed. Choose Retry.",
  paused: "The browser pauses while this page is in the background."
}
const CONNECTION: Record<Exclude<ConnectionState, "live"> | "paused", string> = {
  connecting: "Connecting…",
  reconnecting: "Reconnecting…",
  failed: "Disconnected",
  paused: "Paused"
}
const DEFAULT_FLAVOR: Flavor = "full"
const CONFLICT = 409
const OPENING = "The tab is still opening."
const AGENT_TAB = "The agent is using this tab. Take over first."
const NO_BACK = "This tab has no earlier page."
const NO_FORWARD = "This tab has no later page."
const NO_DEVTOOLS =
  "DevTools is unavailable with headless shell. It needs a full Chrome or Chromium."
const NO_SESSION = "No session to add to. Pick one under Add to session in the browser menu."
const GRAB_TITLE = "Grab an element"
export const WAITS_FOR_TAB = "Waits for this tab"
export const ASKS_IN_THIS_TAB = "Asks to act in this tab"
const GRABBING =
  "Click or tap an element in the page to add it to the composer. Shift-click to keep picking. Press Escape to cancel."
const SELECTING = "Drag over the page to capture an area. Press Escape to cancel."
const SHOOTING = "Taking a screenshot…"
const SHOTS: { label: string; icon: LucideIcon; area: ShotArea | null }[] = [
  { label: "Select area", icon: ScanIcon, area: null },
  { label: "Visible page", icon: CameraIcon, area: { kind: "visible" } },
  { label: "Full page", icon: FullscreenIcon, area: { kind: "full" } }
]
export const NO_PAGE = "Open a page first."
export const NEW_INCOGNITO_TAB = "New incognito tab"
const INCOGNITO_TITLE = "This tab shares no cookies or storage with other tabs, and forgets them when it closes"
const BLANK_URL = "about:blank"
/** What a tab adds leaves it in front: the toast's Open chat shows the session. */
const STAY: SendToOptions = { stay: true }

export type BrowserTab = Extract<CenterTab, { kind: "browser" | "browser-new" }>

/** The sessions the page names itself: the one waiting for the tab back, and the one asking to act in it. */
function tabLinks(current: Tab | null): Linked[] {
  return [
    ...(current?.hold ? [{ id: current.hold.session, reason: WAITS_FOR_TAB }] : []),
    ...(current?.approval ? [{ id: current.approval.session, reason: ASKS_IN_THIS_TAB }] : []),
  ]
}

/** One page of a project's built-in browser, as a center tab. A new tab
 * opens its page once the browser can start, and then names that page. */
export default function BrowserPage({ id, tab }: { id: TabId; tab: BrowserTab }) {
  const { node, project } = tab
  const bindTab = useApp((state) => state.bindCenterTab)
  const bindOrOpenTab = useApp((state) => state.bindOrOpenCenterTab)
  const openTab = useApp((state) => state.openCenterTab)
  const openPage = (incognito: boolean) =>
    openTab({ kind: "browser-new", node, project, nonce: randomId(), ...(incognito ? { incognito: true as const } : {}) }, { focus: true })
  const [shot, setShot] = useState<(ReceivedShot & { to: Candidate }) | null>(null)
  // The grab and screenshot handlers come before the page's hold and approval, which rank the target.
  const latestSendTo = useRef<SendTo | null>(null)
  /** The session a grab or a screenshot adds to: the target as it started, whatever it is by the time
   * the page answers. */
  const capturedFor = useRef<Candidate | null>(null)
  const {
    current,
    send,
    status,
    area: areaSelect,
    chooseView,
    clearConsole,
    client,
    connection,
    askBlocked,
    blockedRequests,
    dismissPicker,
    dom,
    downloads,
    finished,
    dismissFinished,
    error: failure,
    fallback,
    grab,
    kind,
    feed,
    picker,
    rawSend,
    refresh,
    screenshot,
    selectArea,
    selecting,
    setError,
    setGrab,
    shooting,
    subscribe,
    visible
  } = useBrowserPage(
    project,
    node,
    tab.kind === "browser" ? tab.page : null,
    tab.kind === "browser-new" && !!tab.incognito,
    (payload, error) => {
      const sendTo = latestSendTo.current
      const to = capturedFor.current
      if (!sendTo || !to) return
      const outcome = receiveGrab(payload, error, (context) => sendTo.send(() => ({ context }), { to }))
      if (outcome && "error" in outcome) toast.error(outcome.error)
    },
    (message, shown) => {
      const to = capturedFor.current
      if (!to || !shown) return
      const received = receiveScreenshot(message, shown.url, shown.title)
      if ("error" in received) toast.error(received.error)
      else setShot({ ...received, to })
    },
    (page) => bindTab(id, { kind: "browser", node, project, page })
  )
  const sendTo = useSendTo({ kind: "browser", tab: id, node, project }, tabLinks(current), STAY)
  useEffect(() => {
    latestSendTo.current = sendTo
  })
  const { target } = sendTo
  const { choose, picker: sessionPicker } = useSessionPickerDialog(sendTo)
  const [ports, setPorts] = useState<ListeningPort[] | null>(null)
  const [portsLoading, setPortsLoading] = useState(false)
  const [listingBrowsers, setListingBrowsers] = useState(false)
  const [devtools, setDevtools] = useQuietState<{ tab: string; url: string } | null>(null)
  const [devtoolsLoading, setDevtoolsLoading] = useState(false)
  const [consoleOpen, setConsoleOpen] = useState(false)
  const [compact, setCompact] = useState(false)
  // The menu is portalled, so read the toolbar's container query before placing its tools.
  const observeToolbar = useCallback((toolbar: HTMLDivElement | null) => {
    if (!toolbar) return
    const measure = () => {
      if (toolbar.offsetWidth === 0) return
      setCompact(getComputedStyle(toolbar).getPropertyValue("--browser-compact").trim() === "1")
    }
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(toolbar)
    return () => observer.disconnect()
  }, [])
  const consoleId = useId()
  const targetId = useId()
  const phone = usePhoneLayout()
  const live = connection === "live" && visible
  const devtoolsOpen = !!devtools && devtools.tab === current?.id && live
  const driving = current?.driving ?? null
  const controlled = current?.owner === "agent" && !driving
  const [reaching] = useState(reachingForPage)
  const [asked, setAsked] = useState<string | null>(null)
  const driven = current?.owner === "agent" ? current.id : null
  const owner = current && ownerControl(current)
  useEffect(() => {
    setAsked(null)
  }, [driven])
  const sendToPage = useCallback((message: ClientMessage) => {
    if (driven && reaching(message)) setAsked(driven)
    send(message)
  }, [driven, reaching, send])
  const away = !visible ? "paused" : connection === "live" ? null : connection
  const offline = away && OFFLINE[away]
  const tabBlocked = offline ?? (current ? null : OPENING)
  const blank = current?.url === BLANK_URL && !current.loading
  const pageBlocked = blank ? NO_PAGE : null
  const grabBlocked = target
    ? (tabBlocked ?? (kind === "screencast" && controlled ? AGENT_TAB : null) ?? pageBlocked)
    : NO_SESSION
  const shotBlocked = target
    ? (tabBlocked ?? pageBlocked ?? (shooting ? SHOOTING : null))
    : NO_SESSION
  const { roots } = useBrowserProject(node, project)
  const recordPage = useApp((state) => state.recordBrowserPage)
  const settledUrl = current && !current.loading ? current.url : null
  const settledTitle = current?.title ?? ""
  useEffect(() => {
    if (settledUrl !== null) recordPage(node, project, { url: settledUrl, title: settledTitle })
  }, [recordPage, node, project, settledUrl, settledTitle])
  const grabbing = grab.on
  const picking = grabbing || selecting
  const cancelPicking = useEffectEvent((event: KeyboardEvent) => {
    if (event.key !== "Escape") return
    event.preventDefault()
    event.stopPropagation()
    setGrab(false)
    selectArea(false)
  })
  useEffect(() => {
    if (!picking) return
    window.addEventListener("keydown", cancelPicking, true)
    return () => window.removeEventListener("keydown", cancelPicking, true)
  }, [picking])
  const { actions: downloadActions, dialog: downloadDialog } = useDownloadActions(
    client,
    node,
    project,
    target
      ? (attachment) => {
          sendTo.send(() => ({ attachments: [attachment] }))
        }
      : NO_SESSION,
    target ? addToLabel(target) : ADD_TO_SESSION
  )
  const { captures, refresh: refreshCaptures } = useCaptures(client, live)
  const traceActions = captureActions(
    client,
    (url) => {
      if (current) setDevtools({ tab: current.id, url })
    },
    status?.devtools ? tabBlocked : NO_DEVTOOLS
  )
  const cite = (context: Context) => {
    sendTo.send(() => ({ context }))
  }
  const quote =
    target && current ? (text: string) => cite(selectionContext(text, current.url)) : null
  useEffect(() => {
    setDevtools(null)
  }, [current?.id, visible])
  const claim = (owner: "handBack" | "takeControl") => {
    setError(null)
    send({ type: owner })
  }
  const openDevtools = async () => {
    if (devtools && devtools.tab === current?.id) {
      setDevtools(null)
      return
    }
    if (!current || devtoolsLoading) return
    setDevtoolsLoading(true)
    try {
      setDevtools({ tab: current.id, url: await client.devtools(current.id) })
    } catch (error) {
      setError(errorMessage(error))
    }
    setDevtoolsLoading(false)
  }
  const findPorts = async () => {
    if (portsLoading) return
    setPortsLoading(true)
    try {
      setPorts(await client.ports())
    } catch (error) {
      setError(errorMessage(error))
    }
    setPortsLoading(false)
  }
  const consoleProps = current && {
    feed,
    tab: current.id,
    clear: clearConsole,
    cite: (line: ConsoleLine) => cite(consoleContext(line, current.url)),
    citeBlocked: target ? null : NO_SESSION,
    citeTo: target?.title ?? null
  }
  const consoleToggle = current && <ConsoleButton feed={feed} tab={current.id} id={consoleId} open={consoleOpen} setOpen={setConsoleOpen} inMenu={compact} />
  const shots = SHOTS.map(({ label, icon, area }) => (
    <ActionItem key={label} label={label} icon={icon} unavailable={shotBlocked} run={() => {
      capturedFor.current = target
      if (area) screenshot(area)
      else selectArea(true)
    }} />
  ))
  const menuActions: MenuAction[] = [
    { label: NEW_INCOGNITO_TAB, icon: VenetianMaskIcon, unavailable: null, run: () => openPage(true) },
    ...(current && !controlled && !current.hold
      ? [
          current.owner === "user"
            ? { label: "Hand back to agent", icon: Undo2Icon, unavailable: offline, run: () => claim("handBack") }
            : { label: "Take over", icon: HandIcon, unavailable: offline, run: () => claim("takeControl") }
        ]
      : []),
    {
      label: portsLoading ? "Finding ports…" : "Local ports…",
      icon: NetworkIcon,
      unavailable: tabBlocked,
      run: () => void findPorts()
    },
    { label: `${RUNNING_BROWSERS}…`, icon: LayersIcon, unavailable: null, run: () => setListingBrowsers(true) },
    {
      label: devtoolsOpen ? "Close DevTools" : "DevTools",
      icon: SquareTerminalIcon,
      unavailable: tabBlocked ?? (status?.devtools ? null : NO_DEVTOOLS),
      run: () => void openDevtools()
    }
  ]
  /** The page once a browser can run, built outside the status checks below, where the compiler
   * would memoize it as one piece, so each control draws again only when its own values change. */
  const browsing = (
    <>
      <div ref={observeToolbar} className="browser-toolbar">
        <AddressBar current={current} blocked={tabBlocked} send={send} focus={blank && !controlled && !phone} />
        <div className="browser-tools">
          <span role="status" className="browser-connection">
            {away && CONNECTION[away]}
          </span>
          {owner && current && (
            <Control
              className="browser-button browser-owner"
              unavailable={offline}
              aria-label={owner.title}
              title={owner.title}
              data-owner={current.owner}
              data-testid="browser-owner"
              onClick={() => claim(owner.claim)}
            >
              <StatusPill size="sm" tone={current.owner === "agent" ? "busy" : "muted"} label={owner.chip} />
            </Control>
          )}
          {current?.incognito && (
            <StatusPill size="sm" tone="muted" label={INCOGNITO} data-testid="browser-incognito" title={INCOGNITO_TITLE} />
          )}
          {current?.emulating && (
            <EmulationBadge tab={current.id} emulating={current.emulating} send={send} unavailable={offline} />
          )}
          {!!current?.routes.length && <RoutesBadge tab={current.id} routes={current.routes} send={send} unavailable={offline} />}
          {!!current?.blocked && <BlockedRequests count={current.blocked} requests={blockedRequests} ask={askBlocked} />}
          {!!downloads.length && <DownloadsButton downloads={downloads} actions={downloadActions} />}
          {!!captures.length && <CapturesButton captures={captures} actions={traceActions} refresh={refreshCaptures} />}
          <ProfilePicker
            node={node}
            profile={status?.profile ?? null}
            filterLists={status?.filterLists ?? []}
            extensions={status?.extensions ?? []}
            client={client}
            chosen={() => bindOrOpenTab(id, { kind: "browser-new", node, project, nonce: randomId() })}
            setError={setError}
          />
          {controlled && (
            <Control unavailable={offline} onClick={() => claim("takeControl")}>
              Take over
            </Control>
          )}
          <Control
            aria-label="Grab"
            title={target ? `${GRAB_TITLE} for ${target.title}` : GRAB_TITLE}
            aria-describedby={target ? targetId : undefined}
            unavailable={grabBlocked}
            aria-pressed={grabbing}
            onClick={() => {
              if (!grabbing) capturedFor.current = target
              setGrab(!grabbing)
            }}
          >
            <CrosshairIcon />
            <span className="browser-label">Grab</span>
          </Control>
          {!compact && (shotBlocked ? (
            <Control aria-label="Screenshot" unavailable={shotBlocked}>
              {shooting ? (
                <LoaderCircleIcon className="animate-spin motion-reduce:animate-none" />
              ) : (
                <CameraIcon />
              )}
              <span className="browser-label">Screenshot</span>
            </Control>
          ) : (
            <DropdownMenu>
              <DropdownMenuTrigger
                className="browser-button"
                aria-label="Screenshot"
                title={target ? `Screenshot for ${target.title}` : "Screenshot"}
                aria-describedby={target ? targetId : undefined}
                aria-pressed={selecting}
              >
                <CameraIcon />
                <span className="browser-label">Screenshot</span>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">{shots}</DropdownMenuContent>
            </DropdownMenu>
          ))}
          {target && (
            <span id={targetId} className="browser-label browser-target" title={addToLabel(target)}>
              {addToLabel(target)}
            </span>
          )}
          {!compact && consoleToggle}
          <BrowserMenu
            tab={tab}
            sendTo={sendTo}
            choose={choose}
            view={kind}
            chooseView={chooseView}
            actions={menuActions}
          >
            {compact && (
              <>
                <DropdownMenuSeparator />
                <DropdownMenuLabel>Screenshot</DropdownMenuLabel>
                {shots}
                {consoleToggle && <DropdownMenuSeparator />}
                {consoleToggle}
              </>
            )}
          </BrowserMenu>
        </div>
      </div>
      {driving && <RunBar driving={driving} send={send} unavailable={offline} />}
      {driven && asked === driven && (
        <TakeOverBar send={send} unavailable={offline} dismiss={() => setAsked(null)} />
      )}
      {finished && <DownloadNotice key={finished.guid} item={finished} actions={downloadActions} dismiss={dismissFinished} />}
      {current?.hold && <HoldBar key={current.id} hold={current.hold} send={send} unavailable={offline} />}
      {current?.approval && (
        <ApprovalBar key={current.approval.id} approval={current.approval} send={send} unavailable={offline} />
      )}
      {fallback && (
        <Notice tone="info" role="status">
          {fallbackText[fallback]} Showing the screencast until you choose DOM view in
          the browser menu.
        </Notice>
      )}
      <BrowserSplit
        page={
          <div className="browser-viewport">
            {current && live && blank ? (
              <BrowserHome node={node} project={project} scan={client.ports} send={send} blocked={tabBlocked} />
            ) : current && live ? (
              <BrowserView
                key={`${current.id}:${connection}:${kind}`}
                kind={kind}
                subscribe={subscribe}
                send={sendToPage}
                ack={rawSend}
                enabled
                feed={feed}
                tab={current.id}
                dom={dom}
                grab={grab}
                area={areaSelect}
                quote={quote}
                target={target?.title ?? null}
              />
            ) : (
              <div className="browser-empty">
                <GlobeIcon />
                <p>{live ? "Opening the tab…" : "Connecting to the project's browser…"}</p>
              </div>
            )}
            {current && live && driving && <RunStepOverlay feed={feed} tab={current.id} run={driving.run} />}
            {live && current?.approval?.rect && <ApprovalTarget feed={feed} rect={current.approval.rect} />}
            {picking && (
              <p className="browser-stage-hint" role="status">
                {grabbing ? GRABBING : SELECTING}
              </p>
            )}
          </div>
        }
        console={
          consoleProps && consoleOpen && !phone && <ConsolePanel id={consoleId} {...consoleProps} />
        }
        devtools={
          devtools &&
          devtoolsOpen && (
            <iframe
              className="browser-devtools"
              title="Browser DevTools"
              src={devtools.url}
              sandbox="allow-scripts allow-popups allow-modals allow-downloads"
            />
          )
        }
      />
      {consoleProps && phone && (
        <ConsoleSheet open={consoleOpen} setOpen={setConsoleOpen} {...consoleProps} />
      )}
      {downloadDialog}
    </>
  )
  return (
    <section className="browser-panel" aria-label="Built-in browser">
      {status?.unsandboxed && <UnsandboxedNotice cause={status.unsandboxed} />}
      {failure && (
        <Notice tone="danger" role="alert" action={
          <>
            <button className="browser-button" onClick={refresh}>Retry</button>
            <button className="browser-button" aria-label="Dismiss browser error" onClick={() => setError(null)}><XIcon /></button>
          </>
        }>{failure}</Notice>
      )}
      {!status ? (
        <p className="browser-empty" role="status">
          Checking browser…
        </p>
      ) : status.refused ? (
        <SandboxRefused reason={status.refused} />
      ) : !status.executable ? (
        <InstallBrowser status={status} client={client} refresh={refresh} setError={setError} />
      ) : (
        browsing
      )}
      {listingBrowsers && <RunningBrowsers client={client} close={() => setListingBrowsers(false)} />}
      {ports && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) setPorts(null)
          }}
        >
          <DialogContent className="browser-dialog">
            <DialogHeader>
              <DialogTitle>Open a local dev server</DialogTitle>
              <DialogDescription>HTTP servers on the machine running Caudra.</DialogDescription>
            </DialogHeader>
            <DialogBody>
              {ports.length ? (
                <PortSections
                  groups={groupPorts(ports, roots)}
                  unavailable={tabBlocked}
                  open={(url) => {
                    send({ type: "navigate", url })
                    setPorts(null)
                  }}
                />
              ) : (
                <p>No local HTTP servers found.</p>
              )}
            </DialogBody>
          </DialogContent>
        </Dialog>
      )}
      {current?.dialog && (
        <PageDialog
          key={`${current.id}:${current.dialog.kind}:${current.dialog.message}`}
          tab={current}
          send={send}
        />
      )}
      {picker && picker.tab === current?.id && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) dismissPicker()
          }}
        >
          <DialogContent className="browser-dialog">
            <DialogHeader>
              <DialogTitle>Choose an option</DialogTitle>
              <DialogDescription>Options from the browser page.</DialogDescription>
            </DialogHeader>
            <DialogBody>
              {picker.picker.options.map((option, index) => (
                <Control
                  key={index}
                  className="browser-port"
                  disabled={option.disabled}
                  unavailable={null}
                  onClick={() => {
                    send({ type: "pick", index })
                    dismissPicker()
                  }}
                >
                  {option.group ? `${option.group}: ` : ""}
                  {option.label}
                </Control>
              ))}
            </DialogBody>
          </DialogContent>
        </Dialog>
      )}
      {sessionPicker}
      {current?.fileChooser && (
        <p className="browser-empty" role="status">
          The page is asking for files. File upload is not available in this tab yet.
        </p>
      )}
      {shot && (
        <Annotator
          image={shot.image}
          title={shot.image.name}
          confirmLabel="Add"
          close={() => setShot(null)}
          save={(image) => {
            if (!sendTo.send(() => ({ attachments: shot.context ? [image, shot.context] : [image], label: shot.added }), { to: shot.to })) return false
            if (shot.warning) toast.warning(shot.warning)
            return true
          }}
        />
      )}
    </section>
  )
}

/** The address and the back, forward and reload buttons, which hold what the user types so a
 * key draws only the bar. */
function AddressBar({
  current,
  blocked,
  send,
  focus
}: {
  current: Tab | null
  blocked: string | null
  send: BrowserSession["send"]
  /** Whether to put the caret in the address once for each page that asks, as on a new tab. */
  focus: boolean
}) {
  const [url, setUrl] = useState("")
  const input = useRef<HTMLInputElement>(null)
  const focusedPage = useRef<string | null>(null)
  useEffect(() => {
    setUrl(current?.url === BLANK_URL ? "" : (current?.url ?? ""))
  }, [current?.url, current?.id])
  useEffect(() => {
    if (!focus || blocked || !current || focusedPage.current === current.id) return
    focusedPage.current = current.id
    input.current?.focus()
  }, [focus, blocked, current])
  return (
    <form
      className="browser-address"
      onSubmit={(event) => {
        event.preventDefault()
        const address = url.trim()
        if (!address) return
        const target = /^[a-z][a-z\d+.-]*:/i.test(address) ? address : `http://${address}`
        send({ type: "navigate", url: target })
      }}
    >
      <Control
        type="button"
        aria-label="Back"
        unavailable={blocked ?? (current?.canBack ? null : NO_BACK)}
        onClick={() => send({ type: "back" })}
      >
        <ArrowLeftIcon />
      </Control>
      <Control
        type="button"
        aria-label="Forward"
        unavailable={blocked ?? (current?.canForward ? null : NO_FORWARD)}
        onClick={() => send({ type: "forward" })}
      >
        <ArrowRightIcon />
      </Control>
      <Control
        type="button"
        aria-label={current?.loading ? "Stop loading" : "Reload page"}
        unavailable={blocked}
        onClick={() => send({ type: current?.loading ? "stop" : "reload" })}
      >
        {current?.loading ? <SquareIcon /> : <RotateCwIcon />}
      </Control>
      <input
        ref={input}
        aria-label="Browser address"
        placeholder="Enter a URL"
        value={url}
        onChange={(event) => setUrl(event.target.value)}
        disabled={!!blocked}
        title={blocked ?? undefined}
        autoCapitalize="off"
        autoCorrect="off" autoComplete="off"
        spellCheck={false}
        inputMode="url"
        enterKeyHint="go"
      />
    </form>
  )
}

function PageDialog({ tab, send }: { tab: Tab; send: BrowserSession["send"] }) {
  const dialog = tab.dialog!
  const [text, setText] = useState(dialog.defaultPrompt)
  const controlled = tab.owner === "agent" && !tab.driving
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !controlled) send({ type: "dialog", id: dialog.id, accept: false })
      }}
    >
      <DialogContent showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>
            {dialog.kind === "beforeunload"
              ? "Leave this page?"
              : dialog.kind === "prompt"
                ? "Page prompt"
                : dialog.kind === "confirm"
                  ? "Page confirmation"
                  : "Page alert"}
          </DialogTitle>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-4">
          <DialogDescription className="break-words whitespace-pre-wrap">
            {dialog.message || "The page is waiting for your answer."}
          </DialogDescription>
          {dialog.kind === "prompt" && (
            <input
              className="browser-prompt"
              aria-label="Prompt answer"
              value={text}
              onChange={(event) => setText(event.target.value)}
            />
          )}
        </DialogBody>
        <DialogFooter>
          {controlled ? (
            <button
              className="browser-button border"
              onClick={() => send({ type: "takeControl" })}
            >
              Take over to answer
            </button>
          ) : (
            <>
              {dialog.kind !== "alert" && (
                <button
                  className="browser-button border"
                  onClick={() => send({ type: "dialog", id: dialog.id, accept: false })}
                >
                  Cancel
                </button>
              )}
              <button
                className="browser-button border"
                onClick={() => send({ type: "dialog", id: dialog.id, accept: true, text })}
              >
                {dialog.kind === "beforeunload" ? "Leave page" : "OK"}
              </button>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/** How an install that is not under way ended, or null before it started. */
function installOutcome(progress: InstallProgress) {
  switch (progress.state) {
    case "done":
      return <p role="status">{BROWSER_INSTALLED}</p>
    case "failed":
      return <p role="alert">{progress.error}</p>
    default:
      return null
  }
}

function InstallBrowser({
  status,
  client,
  refresh,
  setError
}: Pick<BrowserSession, "client" | "refresh" | "setError"> & { status: BrowserStatus }) {
  const [flavor, setFlavor] = useState<Flavor>(DEFAULT_FLAVOR)
  const [submitting, setSubmitting] = useState(false)
  const started = useRef(false)
  const progress = status.install
  const busy = submitting || installing(progress)
  const title = installTitle(progress)
  const start = async (chosen: Flavor) => {
    setSubmitting(true)
    try {
      await client.install(chosen)
      refresh()
    } catch (error) {
      if (error instanceof Refused && error.status === CONFLICT) refresh()
      else setError(errorMessage(error))
    }
    setSubmitting(false)
  }
  const startOnOpen = useEffectEvent(() => {
    if (started.current || progress.state !== "idle") return
    started.current = true
    void start(DEFAULT_FLAVOR)
  })
  useEffect(() => startOnOpen(), [])
  return (
    <div className="browser-install">
      <h2 className="flex items-center gap-2"><GlobeIcon aria-hidden />No browser found</h2>
      <details>
        <summary className="cursor-pointer content-center pointer-coarse:min-h-11">Download options</summary>
        <p>{status.missing}</p>
        <fieldset disabled={busy}>
          <legend>Chrome for Testing (100 to 200 MB)</legend>
          <label>
            <input
              type="radio"
              name="browser-flavor"
              checked={flavor === "headlessShell"}
              onChange={() => setFlavor("headlessShell")}
            />
            Headless shell, smaller download, no DevTools
          </label>
          <label>
            <input
              type="radio"
              name="browser-flavor"
              checked={flavor === "full"}
              onChange={() => setFlavor("full")}
            />
            Full Chrome, includes DevTools
          </label>
        </fieldset>
      </details>
      <button
        className="browser-button border"
        disabled={busy}
        onClick={() => void start(flavor)}
      >
        {busy ? "Installing browser…" : "Download browser"}
      </button>
      {title === null
        ? installOutcome(progress)
        : <TransferProgress title={title} transfer={installTransfer(progress)} data-testid="browser-install-progress" />}
    </div>
  )
}
