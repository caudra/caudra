import { useEffect, useEffectEvent, useId, useState } from "react"
import { toast } from "sonner"
import { DropdownMenu } from "radix-ui"
import {
  ArrowLeftIcon,
  ArrowRightIcon,
  CameraIcon,
  CrosshairIcon,
  GlobeIcon,
  LoaderCircleIcon,
  RotateCwIcon,
  SquareIcon,
  XIcon
} from "lucide-react"
import { Annotator } from "#web/annotate/annotator"
import { chatTabId, type CenterTab, type TabId } from "@/center/model"
import type { Context } from "@/composer/draft"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { useOpenSession } from "#web/router"
import { useApp } from "@/store"
import { errorMessage } from "@/lib/error-message"
import type { ConnectionState } from "./connection"
import { consoleContext, type ConsoleLine } from "./console"
import { ConsoleButton, ConsolePanel, ConsoleSheet } from "./console-drawer"
import { Control } from "./control"
import { MENU_ITEM } from "./dom-menu"
import { fallbackText } from "./dom-messages"
import { receiveGrab, selectionContext } from "./grab"
import { BrowserMenu, type MenuAction } from "./menu"
import { installing } from "./model"
import { SandboxRefused, UnsandboxedNotice } from "./sandbox"
import type { Flavor, InstallProgress, ListeningPort, ShotArea, Tab } from "@/browser/schema"
import { receiveScreenshot, type ReceivedShot } from "./screenshot"
import { useSendTarget } from "./send-to"
import { BrowserSplit } from "./split"
import type { TargetSession } from "./target"
import { useBrowserPage, type BrowserSession } from "./use-browser"
import { BrowserView } from "./views"
import "./browser.css"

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
const OWNERS: Record<Tab["owner"], { chip: string; title: string }> = {
  agent: { chip: "Agent", title: "Agent is using this tab" },
  user: { chip: "You", title: "You control this tab" },
  unclaimed: { chip: "Free", title: "Ready for you or the agent" }
}
const OPENING = "The tab is still opening."
const AGENT_TAB = "The agent is using this tab. Take over first."
const NO_BACK = "This tab has no earlier page."
const NO_FORWARD = "This tab has no later page."
const NO_DEVTOOLS =
  "DevTools is unavailable with headless shell. It needs a full Chrome or Chromium."
const NO_SESSION = "This project has no session yet. Choose Send to in the browser menu, then New session."
const GRABBING =
  "Click or tap an element in the page to add it to the composer. Shift-click to keep picking. Press Escape to cancel."
const SELECTING = "Drag over the page to capture an area. Press Escape to cancel."
const SHOOTING = "Taking a screenshot…"
const SHOTS: { label: string; area: ShotArea | null }[] = [
  { label: "Select area", area: null },
  { label: "Visible page", area: { kind: "visible" } },
  { label: "Full page", area: { kind: "full" } }
]
const AGENT_PICKER = "The agent is using this tab. Take over to choose."

export type BrowserTab = Extract<CenterTab, { kind: "browser" | "browser-new" }>

/** One page of a project's built-in browser, as a center tab. A new tab
 * opens its page once the browser can start, and then names that page. */
export default function BrowserPage({ id, tab }: { id: TabId; tab: BrowserTab }) {
  const { node, project } = tab
  const addContext = useApp((state) => state.addContext)
  const addAttachments = useApp((state) => state.addAttachments)
  const focusTab = useApp((state) => state.focusCenterTab)
  const bindTab = useApp((state) => state.bindCenterTab)
  const openSession = useOpenSession()
  const sendTarget = useSendTarget(tab)
  const { target } = sendTarget
  const added = (label: string, to: TargetSession) =>
    toast.success(`Added ${label} to ${to.title}`, {
      action: {
        label: "Open chat",
        onClick: () => {
          openSession(to.id)
          focusTab(chatTabId(to.id))
        }
      }
    })
  const browser = useBrowserPage(
    project,
    node,
    tab.kind === "browser" ? tab.page : null,
    (payload, error) => {
      if (!target) return
      const outcome = receiveGrab(payload, error, (context) => addContext(target.id, context))
      if (outcome && "error" in outcome) toast.error(outcome.error)
      else if (outcome) added(outcome.added, target)
    },
    (message) => {
      const shown = browser.current
      if (!target || !shown) return
      const received = receiveScreenshot(message, shown.url, shown.title)
      if ("error" in received) toast.error(received.error)
      else setShot(received)
    },
    (page) => bindTab(id, { kind: "browser", node, project, page })
  )
  const [shot, setShot] = useState<ReceivedShot | null>(null)
  const [url, setUrl] = useState("")
  const [ports, setPorts] = useState<ListeningPort[] | null>(null)
  const [portsLoading, setPortsLoading] = useState(false)
  const [devtools, setDevtools] = useState<{ tab: string; url: string } | null>(null)
  const [devtoolsLoading, setDevtoolsLoading] = useState(false)
  const [consoleOpen, setConsoleOpen] = useState(false)
  const consoleId = useId()
  const phone = usePhoneLayout()
  const { current, send, status } = browser
  const live = browser.connection === "live" && browser.visible
  const devtoolsOpen = !!devtools && devtools.tab === current?.id && live
  const controlled = current?.owner === "agent"
  const away = !browser.visible ? "paused" : browser.connection === "live" ? null : browser.connection
  const offline = away && OFFLINE[away]
  const tabBlocked = offline ?? (current ? null : OPENING)
  const inputBlocked = tabBlocked ?? (controlled ? AGENT_TAB : null)
  const grabBlocked = target
    ? browser.kind === "dom"
      ? tabBlocked
      : inputBlocked
    : NO_SESSION
  const shotBlocked = target
    ? (tabBlocked ?? (browser.shooting ? SHOOTING : null))
    : NO_SESSION
  const grabbing = browser.grab.on
  const picking = grabbing || browser.selecting
  const cancelPicking = useEffectEvent((event: KeyboardEvent) => {
    if (event.key !== "Escape") return
    event.preventDefault()
    event.stopPropagation()
    browser.setGrab(false)
    browser.selectArea(false)
  })
  useEffect(() => {
    if (!picking) return
    window.addEventListener("keydown", cancelPicking, true)
    return () => window.removeEventListener("keydown", cancelPicking, true)
  }, [picking])
  const cite = (context: Context) => {
    if (target && addContext(target.id, context)) added(context.label, target)
  }
  const quote =
    target && current ? (text: string) => cite(selectionContext(text, current.url)) : null
  useEffect(() => {
    setUrl(current?.url === "about:blank" ? "" : (current?.url ?? ""))
  }, [current?.url, current?.id])
  useEffect(() => {
    setDevtools(null)
  }, [current?.id, browser.visible])
  const claim = (owner: "release" | "takeControl") => {
    browser.setError(null)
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
      setDevtools({ tab: current.id, url: await browser.client.devtools(current.id) })
    } catch (error) {
      browser.setError(errorMessage(error))
    } finally {
      setDevtoolsLoading(false)
    }
  }
  const findPorts = async () => {
    if (portsLoading) return
    setPortsLoading(true)
    try {
      setPorts(await browser.client.ports())
    } catch (error) {
      browser.setError(errorMessage(error))
    } finally {
      setPortsLoading(false)
    }
  }
  const consoleProps = current && {
    lines: browser.consoleLines,
    clear: browser.clearConsole,
    cite: (line: ConsoleLine) => cite(consoleContext(line, current.url)),
    citeBlocked: target ? null : NO_SESSION
  }
  const menuActions: MenuAction[] = [
    ...(current && !controlled
      ? [
          current.owner === "user"
            ? { label: "Hand back to agent", unavailable: offline, run: () => claim("release") }
            : { label: "Take over", unavailable: offline, run: () => claim("takeControl") }
        ]
      : []),
    {
      label: portsLoading ? "Finding ports…" : "Local ports…",
      unavailable: inputBlocked,
      run: () => void findPorts()
    },
    {
      label: devtoolsOpen ? "Close DevTools" : "DevTools",
      unavailable: tabBlocked ?? (status?.devtools ? null : NO_DEVTOOLS),
      run: () => void openDevtools()
    }
  ]
  return (
    <section className="browser-panel" aria-label="Built-in browser">
      {status?.unsandboxed && <UnsandboxedNotice cause={status.unsandboxed} />}
      {browser.error && (
        <div className="browser-error">
          <p role="alert">{browser.error}</p>
          <button className="browser-button" onClick={browser.refresh}>
            Retry
          </button>
          <button
            className="browser-button"
            aria-label="Dismiss browser error"
            onClick={() => browser.setError(null)}
          >
            <XIcon />
          </button>
        </div>
      )}
      {!status ? (
        <p className="browser-empty" role="status">
          Checking browser…
        </p>
      ) : status.refused ? (
        <SandboxRefused reason={status.refused} />
      ) : !status.executable ? (
        <InstallBrowser browser={browser} />
      ) : (
        <>
          <div className="browser-toolbar">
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
                unavailable={inputBlocked ?? (current?.canBack ? null : NO_BACK)}
                onClick={() => send({ type: "back" })}
              >
                <ArrowLeftIcon />
              </Control>
              <Control
                type="button"
                aria-label="Forward"
                unavailable={inputBlocked ?? (current?.canForward ? null : NO_FORWARD)}
                onClick={() => send({ type: "forward" })}
              >
                <ArrowRightIcon />
              </Control>
              <Control
                type="button"
                aria-label={current?.loading ? "Stop loading" : "Reload page"}
                unavailable={inputBlocked}
                onClick={() => send({ type: current?.loading ? "stop" : "reload" })}
              >
                {current?.loading ? <SquareIcon /> : <RotateCwIcon />}
              </Control>
              <input
                aria-label="Browser address"
                placeholder="Enter a URL"
                value={url}
                onChange={(event) => setUrl(event.target.value)}
                disabled={!!inputBlocked}
                title={inputBlocked ?? undefined}
                autoCapitalize="off"
                autoCorrect="off" autoComplete="off"
                spellCheck={false}
                inputMode="url"
                enterKeyHint="go"
              />
            </form>
            <div className="browser-tools">
              <span role="status" className="browser-connection">
                {away && CONNECTION[away]}
              </span>
              {current && (
                <span
                  className="browser-owner"
                  data-owner={current.owner}
                  data-testid="browser-owner"
                  title={OWNERS[current.owner].title}
                >
                  {OWNERS[current.owner].chip}
                </span>
              )}
              {controlled && (
                <Control unavailable={offline} onClick={() => claim("takeControl")}>
                  Take over
                </Control>
              )}
              <Control
                aria-label="Grab"
                title="Grab an element"
                unavailable={grabBlocked}
                aria-pressed={grabbing}
                onClick={() => browser.setGrab(!grabbing)}
              >
                <CrosshairIcon />
                <span className="browser-label">Grab</span>
              </Control>
              {shotBlocked ? (
                <Control aria-label="Screenshot" unavailable={shotBlocked}>
                  {browser.shooting ? (
                    <LoaderCircleIcon className="animate-spin motion-reduce:animate-none" />
                  ) : (
                    <CameraIcon />
                  )}
                  <span className="browser-label">Screenshot</span>
                </Control>
              ) : (
                <DropdownMenu.Root>
                  <DropdownMenu.Trigger
                    className="browser-button"
                    aria-label="Screenshot"
                    title="Screenshot"
                    aria-pressed={browser.selecting}
                  >
                    <CameraIcon />
                    <span className="browser-label">Screenshot</span>
                  </DropdownMenu.Trigger>
                  <DropdownMenu.Portal>
                    <DropdownMenu.Content
                      align="end"
                      className="z-50 min-w-40 rounded-lg border bg-popover p-1 text-popover-foreground shadow-lg"
                    >
                      {SHOTS.map(({ label, area }) => (
                        <DropdownMenu.Item
                          key={label}
                          className={MENU_ITEM}
                          onSelect={() => (area ? browser.screenshot(area) : browser.selectArea(true))}
                        >
                          {label}
                        </DropdownMenu.Item>
                      ))}
                    </DropdownMenu.Content>
                  </DropdownMenu.Portal>
                </DropdownMenu.Root>
              )}
              {current && (
                <ConsoleButton
                  lines={browser.consoleLines}
                  id={consoleId}
                  open={consoleOpen}
                  setOpen={setConsoleOpen}
                />
              )}
              <BrowserMenu
                id={id}
                tab={tab}
                sendTarget={sendTarget}
                view={browser.kind}
                chooseView={browser.chooseView}
                actions={menuActions}
              />
            </div>
          </div>
          {browser.fallback && (
            <p className="browser-dom-notice" role="status">
              {fallbackText[browser.fallback]} Showing the screencast until you choose DOM view in
              the browser menu.
            </p>
          )}
          <BrowserSplit
            page={
              <div className="browser-viewport">
                {current && live ? (
                  <BrowserView
                    key={`${current.id}:${browser.connection}:${browser.kind}`}
                    kind={browser.kind}
                    subscribe={browser.subscribe}
                    send={send}
                    ack={browser.rawSend}
                    enabled={!controlled}
                    cursor={browser.cursor?.tab === current.id ? browser.cursor : null}
                    selection={browser.selection}
                    dom={browser.dom}
                    grab={browser.grab}
                    area={browser.area}
                    quote={quote}
                  />
                ) : (
                  <div className="browser-empty">
                    <GlobeIcon />
                    <p>{live ? "Opening the tab…" : "Connecting to the project's browser…"}</p>
                  </div>
                )}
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
          {!!browser.downloads.length && (
            <details className="browser-downloads">
              <summary>Downloads ({browser.downloads.length})</summary>
              <ul>
                {browser.downloads.map((item) => (
                  <li key={item.guid}>
                    <span className="truncate" title={item.name}>
                      {item.name}
                    </span>
                    <span>
                      {item.state === "inProgress"
                        ? `${Math.round((item.bytes ?? 0) / 1024)} KB`
                        : item.state}
                    </span>
                  </li>
                ))}
              </ul>
            </details>
          )}
        </>
      )}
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
                ports.map((port) => (
                  <button
                    className="browser-port"
                    key={port.port}
                    onClick={() => {
                      send({ type: "navigate", url: port.url })
                      setPorts(null)
                    }}
                  >
                    <strong>{port.title || port.url}</strong>
                    <span>
                      {port.url} · {port.command || port.server || "HTTP"}
                      {port.pid ? ` · PID ${port.pid}` : ""}
                    </span>
                  </button>
                ))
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
          browser={browser}
        />
      )}
      {browser.picker && browser.picker.tab === current?.id && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) browser.dismissPicker()
          }}
        >
          <DialogContent className="browser-dialog">
            <DialogHeader>
              <DialogTitle>Choose an option</DialogTitle>
              <DialogDescription>Options from the browser page.</DialogDescription>
            </DialogHeader>
            <DialogBody>
              {browser.picker.picker.options.map((option, index) => (
                <Control
                  key={index}
                  className="browser-port"
                  disabled={option.disabled}
                  unavailable={controlled ? AGENT_PICKER : null}
                  onClick={() => {
                    send({ type: "pick", index })
                    browser.dismissPicker()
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
            if (!target || !addAttachments(target.id, shot.context ? [image, shot.context] : [image]))
              return false
            added(shot.added, target)
            if (shot.warning) toast.warning(shot.warning)
            return true
          }}
        />
      )}
    </section>
  )
}

function PageDialog({ tab, browser }: { tab: Tab; browser: BrowserSession }) {
  const dialog = tab.dialog!
  const [text, setText] = useState(dialog.defaultPrompt)
  const controlled = tab.owner === "agent"
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !controlled) browser.send({ type: "dialog", accept: false })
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
              onClick={() => browser.send({ type: "takeControl" })}
            >
              Take over to answer
            </button>
          ) : (
            <>
              {dialog.kind !== "alert" && (
                <button
                  className="browser-button border"
                  onClick={() => browser.send({ type: "dialog", accept: false })}
                >
                  Cancel
                </button>
              )}
              <button
                className="browser-button border"
                onClick={() => browser.send({ type: "dialog", accept: true, text })}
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

function progressText(progress: InstallProgress) {
  switch (progress.state) {
    case "idle":
      return null
    case "resolving":
      return "Finding the current Chrome for Testing release…"
    case "downloading":
      return `Downloading ${Math.round(progress.received / 1024 / 1024)} MB${progress.total ? ` of ${Math.round(progress.total / 1024 / 1024)} MB` : ""}…`
    case "unpacking":
      return "Unpacking the browser…"
    case "done":
      return "Browser installed. Connecting…"
    case "failed":
      return progress.error
  }
}

function InstallBrowser({ browser }: { browser: BrowserSession }) {
  const [flavor, setFlavor] = useState<Flavor>("headlessShell")
  const [submitting, setSubmitting] = useState(false)
  const progress = browser.status!.install
  const busy = submitting || installing(progress)
  const progressMessage = progressText(progress)
  return (
    <div className="browser-install">
      <GlobeIcon className="size-8 text-muted-foreground" />
      <h2>No browser found</h2>
      <p>{browser.status!.missing}</p>
      <p>
        Use an installed Chrome or Chromium, or download Chrome for Testing to the server. The
        download is 100 to 200 MB, depending on platform and version.
      </p>
      <fieldset disabled={busy}>
        <legend>Browser to download</legend>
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
      <button
        className="browser-button border"
        disabled={busy}
        onClick={async () => {
          setSubmitting(true)
          try {
            await browser.client.install(flavor)
            browser.refresh()
          } catch (error) {
            browser.setError(errorMessage(error))
          } finally {
            setSubmitting(false)
          }
        }}
      >
        {busy ? "Installing browser…" : "Download browser"}
      </button>
      {progressMessage && (
        <p role={progress.state === "failed" ? "alert" : "status"}>{progressMessage}</p>
      )}
      {progress.state === "downloading" && (
        <progress
          aria-label="Browser download"
          value={progress.total ? progress.received : undefined}
          max={progress.total ?? undefined}
        />
      )}
    </div>
  )
}
