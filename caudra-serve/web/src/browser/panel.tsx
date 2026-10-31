import { useEffect, useEffectEvent, useState } from "react"
import {
  ArrowLeftIcon,
  ArrowRightIcon,
  GlobeIcon,
  LoaderCircleIcon,
  PlusIcon,
  RotateCwIcon,
  SquareIcon,
  XIcon
} from "lucide-react"
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog"
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { usePanel } from "@/router"
import { ADDING, useApp } from "@/store"
import { errorMessage } from "@/workbench/model"
import { fallbackText } from "./dom-messages"
import { installing, selectedProject } from "./model"
import { Favicon } from "./favicon"
import type { Flavor, InstallProgress, ListeningPort, Tab } from "./schema"
import { useBrowser, type BrowserSession } from "./use-browser"
import { BrowserView } from "./views"
import "./browser.css"

export default function BrowserPanel() {
  const { sessionId, search } = usePanel()
  const online = useApp((state) => state.connection === "online")
  const projects = useApp((state) => state.projectTree)
  const cwd = useApp((state) =>
    sessionId ? (state.sessions[sessionId]?.cwd ?? null) : (state.group?.root ?? null)
  )
  const refresh = useApp((state) => state.refreshProjects)
  const addProject = useApp((state) => state.addProject)
  const projectError = useApp((state) => state.projectsError ?? state.refusals[ADDING])
  useEffect(() => {
    if (online) void refresh()
  }, [online, sessionId, cwd, refresh])
  const project = selectedProject(projects, sessionId, cwd)
  return (
    <section className="browser-panel" aria-label="Built-in browser">
      {!online ? (
        <p className="browser-empty">Sign in to open the browser.</p>
      ) : project ? (
        <ProjectBrowser
          key={project.id}
          project={project.id}
          name={project.name}
          requested={search.tab}
        />
      ) : (
        <div className="browser-empty">
          <p>
            {cwd
              ? "Add this directory as a project to open its browser."
              : "Choose a project or session to open its browser."}
          </p>
          {projectError && <p role="alert">{projectError}</p>}
          {cwd && (
            <button className="browser-button" onClick={() => void addProject(cwd)}>
              Use current directory
            </button>
          )}
          <button className="browser-button" onClick={() => void refresh()}>
            Refresh projects
          </button>
        </div>
      )}
    </section>
  )
}

function ProjectBrowser({
  project,
  name,
  requested
}: {
  project: string
  name: string
  requested?: string
}) {
  const browser = useBrowser(project, requested)
  const { setPanel } = usePanel()
  const [url, setUrl] = useState("")
  const [ports, setPorts] = useState<ListeningPort[] | null>(null)
  const [portsLoading, setPortsLoading] = useState(false)
  const [devtools, setDevtools] = useState<{ tab: string; url: string } | null>(null)
  const [devtoolsLoading, setDevtoolsLoading] = useState(false)
  const { current, send, status } = browser
  const live = browser.connection === "live" && browser.visible
  const devtoolsOpen = !!devtools && devtools.tab === current?.id && live
  const controlled = current?.owner === "agent"
  useEffect(() => {
    setUrl(current?.url === "about:blank" ? "" : (current?.url ?? ""))
  }, [current?.url, current?.id])
  useEffect(() => {
    setDevtools(null)
  }, [current?.id, browser.visible])
  const syncLink = useEffectEvent((id: string) => {
    if (requested !== id) setPanel("browser", { tab: id })
  })
  useEffect(() => {
    if (current?.id) syncLink(current.id)
  }, [current?.id])
  const openDevtools = async () => {
    if (devtools && devtools.tab === current?.id) {
      setDevtools(null)
      return
    }
    if (!status?.devtools) {
      browser.setError(
        "DevTools is unavailable with headless shell. It needs a full Chrome or Chromium."
      )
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
    <>
      <div className="browser-project">
        <span className="truncate" title={name}>
          {name}
        </span>
        <span>Experimental</span>
      </div>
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
      ) : !status.executable ? (
        <InstallBrowser browser={browser} />
      ) : (
        <>
          <div className="browser-tabs" role="tablist" aria-label="Browser tabs">
            {browser.tabs.map((tab) => (
              <div className="browser-tab" key={tab.id} data-owner={tab.owner}>
                <button
                  role="tab"
                  aria-selected={tab.id === current?.id}
                  title={tab.url}
                  onClick={() => browser.select(tab.id)}
                >
                  {tab.loading ? (
                    <LoaderCircleIcon className="animate-spin motion-reduce:animate-none" />
                  ) : (
                    <Favicon source={tab.favicon} />
                  )}
                  <span className="truncate">{tab.title || "New tab"}</span>
                  <span className="browser-owner">
                    {tab.owner === "agent" ? "Agent" : tab.owner === "user" ? "You" : "Free"}
                  </span>
                </button>
                <button
                  className="browser-button"
                  aria-label={`Close ${tab.title || "tab"}`}
                  disabled={!live}
                  onClick={() => send({ type: "closeTab", id: tab.id })}
                >
                  <XIcon />
                </button>
              </div>
            ))}
            <button
              className="browser-button"
              aria-label="New browser tab"
              disabled={!live}
              onClick={() => send({ type: "newTab" })}
            >
              <PlusIcon />
            </button>
          </div>
          <form
            className="browser-address"
            onSubmit={(event) => {
              event.preventDefault()
              const address = url.trim()
              if (!address) return
              const target = /^[a-z][a-z\d+.-]*:/i.test(address) ? address : `http://${address}`
              send(current ? { type: "navigate", url: target } : { type: "newTab", url: target })
            }}
          >
            <div className="browser-navigation">
              <button
                type="button"
                className="browser-button"
                aria-label="Back"
                disabled={!live || controlled || !current?.canBack}
                onClick={() => send({ type: "back" })}
              >
                <ArrowLeftIcon />
              </button>
              <button
                type="button"
                className="browser-button"
                aria-label="Forward"
                disabled={!live || controlled || !current?.canForward}
                onClick={() => send({ type: "forward" })}
              >
                <ArrowRightIcon />
              </button>
              <button
                type="button"
                className="browser-button"
                aria-label={current?.loading ? "Stop loading" : "Reload page"}
                disabled={!live || controlled || !current}
                onClick={() => send({ type: current?.loading ? "stop" : "reload" })}
              >
                {current?.loading ? <SquareIcon /> : <RotateCwIcon />}
              </button>
            </div>
            <input
              aria-label="Browser address"
              placeholder="Enter a URL"
              value={url}
              onChange={(event) => setUrl(event.target.value)}
              disabled={!live || controlled}
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              inputMode="url"
            />
            <button className="browser-button" disabled={!live || controlled}>
              Go
            </button>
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
            <button
              className="browser-button"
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
            </button>
            <button
              className="browser-button"
              disabled={!live || !current || devtoolsLoading}
              onClick={() => void openDevtools()}
            >
              {devtoolsOpen ? "Close DevTools" : "DevTools"}
            </button>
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
          {current && (
            <div className="browser-ownership" data-owner={current.owner}>
              <span>
                {controlled
                  ? "Agent is using this tab"
                  : current.owner === "user"
                    ? "You control this tab"
                    : "Ready for you or the agent"}
              </span>
              <button
                className="browser-button"
                disabled={!live}
                onClick={() => {
                  browser.setError(null)
                  send({
                    type: current.owner === "user" ? "release" : "takeControl"
                  })
                }}
              >
                {current.owner === "user" ? "Hand back to agent" : "Take over"}
              </button>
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
            />
          ) : (
            <div className="browser-empty">
              <GlobeIcon />
              <p>{live ? "Open a tab or enter a URL." : "Connecting to the project's browser…"}</p>
            </div>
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
                      send({ type: "newTab", url: port.url })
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
                <button
                  key={index}
                  className="browser-port"
                  disabled={option.disabled || controlled}
                  onClick={() => {
                    send({ type: "pick", index })
                    browser.dismissPicker()
                  }}
                >
                  {option.group ? `${option.group}: ` : ""}
                  {option.label}
                </button>
              ))}
            </div>
          </DialogContent>
        </Dialog>
      )}
      {current?.fileChooser && (
        <p className="browser-empty" role="status">
          The page is asking for files. File upload is not available in this panel yet.
        </p>
      )}
    </>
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
