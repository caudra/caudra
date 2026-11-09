import { useEffect, useEffectEvent, useState } from "react"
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
import { CHAT_TAB, type CenterTab, type TabId } from "@/center/model"
import type { Context } from "@/composer/draft"
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog"
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { useOpenSession } from "@/router"
import { MachineName } from "@/nodes/machine"
import { useApp } from "@/store"
import { errorMessage } from "@/workbench/model"
import type { ConnectionState } from "./connection"
import { consoleContext } from "./console"
import { ConsoleDrawer } from "./console-drawer"
import { Control } from "./control"
import { MENU_ITEM } from "./dom-menu"
import { fallbackText } from "./dom-messages"
import { receiveGrab, selectionContext } from "./grab"
import { installing } from "./model"
import { SandboxRefused, UnsandboxedNotice } from "./sandbox"
import type { Flavor, InstallProgress, ListeningPort, ShotArea, Tab } from "./schema"
import { receiveScreenshot } from "./screenshot"
import { SendTo, useSendTarget } from "./send-to"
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
const OPENING = "The tab is still opening."
const AGENT_TAB = "The agent is using this tab. Take over first."
const NO_BACK = "This tab has no earlier page."
const NO_FORWARD = "This tab has no later page."
const NO_DEVTOOLS =
  "DevTools is unavailable with headless shell. It needs a full Chrome or Chromium."
const NO_SESSION = "This project has no session yet. Choose Send to, then New session."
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
  const name = sendTarget.project?.name ?? project
  const added = (label: string, to: TargetSession) =>
    toast.success(`Added ${label} to ${to.title}`, {
      action: {
        label: "Open chat",
        onClick: () => {
          openSession(to.id)
          focusTab(CHAT_TAB)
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
      const outcome = receiveScreenshot(message, shown.url, shown.title, (attachments) =>
        addAttachments(target.id, attachments)
      )
      if (outcome && "error" in outcome) toast.error(outcome.error)
      else if (outcome) {
        added(outcome.added, target)
        if (outcome.warning) toast.warning(outcome.warning)
      }
    },
    (page) => bindTab(id, { kind: "browser", node, project, page })
  )
  const [url, setUrl] = useState("")
  const [ports, setPorts] = useState<ListeningPort[] | null>(null)
  const [portsLoading, setPortsLoading] = useState(false)
  const [devtools, setDevtools] = useState<{ tab: string; url: string } | null>(null)
  const [devtoolsLoading, setDevtoolsLoading] = useState(false)
  const { current, send, status } = browser
  const live = browser.connection === "live" && browser.visible
  const devtoolsOpen = !!devtools && devtools.tab === current?.id && live
  const controlled = current?.owner === "agent"
  const offline = !browser.visible
    ? OFFLINE.paused
    : browser.connection === "live"
      ? null
      : OFFLINE[browser.connection]
  const tabBlocked = offline ?? (current ? null : OPENING)
  const inputBlocked = tabBlocked ?? (controlled ? AGENT_TAB : null)
  const grabBlocked = target
    ? browser.kind === "dom"
      ? tabBlocked
      : inputBlocked
    : NO_SESSION
  const grabFix =
    grabBlocked === AGENT_TAB
      ? { label: "Take over to grab", run: () => send({ type: "takeControl" }) }
      : null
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
  const openDevtools = async () => {
    if (devtools && devtools.tab === current?.id) {
      setDevtools(null)
      return
    }
    if (!current) return
    setDevtoolsLoading(true)
    try {
      setDevtools({ tab: current.id, url: await browser.client.devtools(current.id) })
    } catch (error) {
      browser.setError(errorMessage(error))
    } finally {
      setDevtoolsLoading(false)
    }
  }
  return (
    <section className="browser-panel" aria-label="Built-in browser">
      <div className="browser-project">
        <span className="truncate" title={name}>
          {name}
        </span>
        <MachineName node={node} />
        <span>Experimental</span>
      </div>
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
            <div className="browser-navigation">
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
            </div>
            <input
              aria-label="Browser address"
              placeholder="Enter a URL"
              value={url}
              onChange={(event) => setUrl(event.target.value)}
              disabled={!!inputBlocked}
              title={inputBlocked ?? undefined}
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              inputMode="url"
            />
            <Control unavailable={inputBlocked}>Go</Control>
          </form>
          <div className="browser-toolbar">
            <Tabs
              value={browser.kind}
              onValueChange={(value) => browser.chooseView(value === "dom" ? "dom" : "screencast")}
              className="browser-view-choice"
            >
              <TabsList aria-label="Browser view">
                <TabsTrigger value="screencast">Screencast</TabsTrigger>
                <TabsTrigger value="dom">DOM (experimental)</TabsTrigger>
              </TabsList>
            </Tabs>
            <Control
              unavailable={inputBlocked}
              disabled={portsLoading}
              onClick={async () => {
                setPortsLoading(true)
                try {
                  setPorts(await browser.client.ports())
                } catch (error) {
                  browser.setError(errorMessage(error))
                } finally {
                  setPortsLoading(false)
                }
              }}
            >
              {portsLoading ? "Finding ports…" : "Local ports"}
            </Control>
            <Control
              unavailable={tabBlocked ?? (status.devtools ? null : NO_DEVTOOLS)}
              disabled={devtoolsLoading}
              onClick={() => void openDevtools()}
            >
              {devtoolsOpen ? "Close DevTools" : "DevTools"}
            </Control>
            <SendTo id={id} tab={tab} {...sendTarget} />
            <Control
              unavailable={grabBlocked}
              aria-pressed={grabbing}
              onClick={() => browser.setGrab(!grabbing)}
            >
              <CrosshairIcon />
              Grab
            </Control>
            {grabFix && (
              <button className="browser-button" onClick={grabFix.run}>
                {grabFix.label}
              </button>
            )}
            {shotBlocked ? (
              <Control unavailable={shotBlocked}>
                {browser.shooting ? (
                  <LoaderCircleIcon className="animate-spin motion-reduce:animate-none" />
                ) : (
                  <CameraIcon />
                )}
                Screenshot
              </Control>
            ) : (
              <DropdownMenu.Root>
                <DropdownMenu.Trigger className="browser-button" aria-pressed={browser.selecting}>
                  <CameraIcon />
                  Screenshot
                </DropdownMenu.Trigger>
                <DropdownMenu.Portal>
                  <DropdownMenu.Content
                    align="start"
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
            <span role="status" className="browser-connection">
              {live
                ? current?.loading
                  ? "Loading page…"
                  : "Live"
                : browser.visible
                  ? browser.connection
                  : "Paused"}
            </span>
          </div>
          {browser.fallback && (
            <p className="browser-dom-notice" role="status">
              {fallbackText[browser.fallback]} The tab shows the screencast until you choose DOM
              (experimental) again.
            </p>
          )}
          {(grabbing || browser.selecting) && (
            <p className="browser-dom-notice" role="status">
              {grabbing ? GRABBING : SELECTING}
            </p>
          )}
          {current && (
            <div className="browser-ownership" data-owner={current.owner}>
              <span>
                {controlled
                  ? "Agent is using this tab"
                  : current.owner === "user"
                    ? "You control this tab"
                    : "Ready for you or the agent"}
              </span>
              <Control
                unavailable={offline}
                onClick={() => {
                  browser.setError(null)
                  send({
                    type: current.owner === "user" ? "release" : "takeControl"
                  })
                }}
              >
                {current.owner === "user" ? "Hand back to agent" : "Take over"}
              </Control>
            </div>
          )}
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
          {current && (
            <ConsoleDrawer
              lines={browser.consoleLines}
              clear={browser.clearConsole}
              cite={(line) => cite(consoleContext(line, current.url))}
              citeBlocked={target ? null : NO_SESSION}
            />
          )}
          {devtools && devtoolsOpen && (
            <iframe
              className="browser-devtools"
              title="Browser DevTools"
              src={devtools.url}
              sandbox="allow-scripts allow-popups allow-modals allow-downloads"
            />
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
            <DialogTitle>Open a local dev server</DialogTitle>
            <DialogDescription>HTTP servers on the machine running Caudra.</DialogDescription>
            <div className="browser-port-list">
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
            </div>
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
            <DialogTitle>Choose an option</DialogTitle>
            <DialogDescription>Options from the browser page.</DialogDescription>
            <div className="browser-port-list">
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
            </div>
          </DialogContent>
        </Dialog>
      )}
      {current?.fileChooser && (
        <p className="browser-empty" role="status">
          The page is asking for files. File upload is not available in this tab yet.
        </p>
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
        <DialogTitle>
          {dialog.kind === "beforeunload"
            ? "Leave this page?"
            : dialog.kind === "prompt"
              ? "Page prompt"
              : dialog.kind === "confirm"
                ? "Page confirmation"
                : "Page alert"}
        </DialogTitle>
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
        {controlled ? (
          <button
            className="browser-button border"
            onClick={() => browser.send({ type: "takeControl" })}
          >
            Take over to answer
          </button>
        ) : (
          <div className="flex justify-end gap-2">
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
          </div>
        )}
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
