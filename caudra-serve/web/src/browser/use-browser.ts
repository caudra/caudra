import {
  useCallback,
  useEffect,
  useEffectEvent,
  useMemo,
  useReducer,
  useRef,
  useState
} from "react"
import { signedIn } from "@/lib/api"
import type { NodeId } from "@/lib/node"
import { useApp, type BrowserFallback } from "@/store"
import { errorMessage } from "@/workbench/model"
import { browserClient, type Frame, type Viewer } from "./client"
import { connectViewer, type ConnectionState } from "./connection"
import { EMPTY_CONSOLE, consoleLog } from "./console"
import type { DomMessage } from "./dom-messages"
import { installing, ownership, selectTab, startable } from "./model"
import type { BrowserStatus, ClientMessage, ServerMessage, Tab, ViewerKind } from "./schema"

type Download = Extract<ServerMessage, { type: "download" }>["download"]
const STATUS_INTERVAL_MS = 1500
const MAX_DOWNLOADS = 30
const OWNER_BLOCKED = "Agent is using this tab. Choose Take over to interact with it."
const tabKeyOf = (project: string, tab: string) => `${project}:${tab}`

export function useBrowser(
  project: string,
  node: NodeId,
  requested: string | undefined,
  onGrab: (payload: unknown, error: string | null) => void
) {
  const client = useMemo(() => browserClient(project, signedIn(fetch, localStorage), location, node), [project, node])
  const [visible, setVisible] = useState(!document.hidden)
  const [status, setStatus] = useState<BrowserStatus | null>(null)
  const [connection, setConnection] = useState<ConnectionState>("connecting")
  const preferredKind = useApp((state) => state.browserView)
  const fallbacks = useApp((state) => state.browserFallbacks)
  const chooseView = useApp((state) => state.chooseBrowserView)
  const recordFallback = useApp((state) => state.fallbackBrowserView)
  const [capability, setCapability] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [tabs, setTabs] = useState<Tab[]>([])
  const [selected, setSelected] = useState<string | null>(requested ?? null)
  const [downloads, setDownloads] = useState<Download[]>([])
  const [cursor, setCursor] = useState<Extract<ServerMessage, { type: "agentCursor" }> | null>(null)
  const [picker, setPicker] = useState<Extract<ServerMessage, { type: "picker" }> | null>(null)
  const [selection, setSelection] = useState("")
  const [retry, setRetry] = useState(0)
  const [grabbing, setGrabbing] = useState(false)
  const [consoleState, dispatchConsole] = useReducer(consoleLog, EMPTY_CONSOLE)
  const grabbed = useEffectEvent(onGrab)
  const viewer = useRef<Viewer | null>(null)
  const frameListener = useRef<((frame: Frame) => void) | null>(null)
  const domListener = useRef<((message: DomMessage) => void) | null>(null)
  const waitingForNewTab = useRef<Set<string> | null>(null)
  const tabsRef = useRef(tabs)
  tabsRef.current = tabs
  const current = tabs.find((tab) => tab.id === selected) ?? null
  const tabKey = selected ? tabKeyOf(project, selected) : null
  const fallback = tabKey ? fallbacks[tabKey] : undefined
  const kind: ViewerKind = fallback ? "screencast" : preferredKind
  const currentRef = useRef(current)
  currentRef.current = current

  const rawSend = useCallback((message: ClientMessage) => viewer.current?.send(message), [])
  const failDom = useCallback(
    (reason: BrowserFallback) => {
      const id = currentRef.current?.id
      if (id) recordFallback(tabKeyOf(project, id), reason)
    },
    [project, recordFallback]
  )
  const subscribeDom = useCallback(
    (listener: (message: DomMessage) => void) => {
      domListener.current = listener
      rawSend({ type: "domSnapshot" })
      return () => {
        if (domListener.current === listener) domListener.current = null
      }
    },
    [rawSend]
  )
  const send = useCallback(
    (message: ClientMessage) => {
      const tab = currentRef.current
      if (tab && ownership(tab.owner, message) === "takeControl") {
        setError(OWNER_BLOCKED)
        return
      }
      if (message.type === "newTab")
        waitingForNewTab.current = new Set(tabsRef.current.map((tab) => tab.id))
      rawSend(message)
    },
    [rawSend]
  )
  const subscribe = useCallback((listener: (frame: Frame) => void) => {
    frameListener.current = listener
    return () => {
      if (frameListener.current === listener) frameListener.current = null
    }
  }, [])

  useEffect(() => {
    const change = () => setVisible(!document.hidden)
    document.addEventListener("visibilitychange", change)
    return () => document.removeEventListener("visibilitychange", change)
  }, [])
  useEffect(() => {
    if (requested) setSelected(requested)
  }, [requested])
  useEffect(() => {
    if (!visible) return
    let disposed = false
    let timer: ReturnType<typeof setTimeout>
    async function refresh() {
      try {
        const next = await client.status()
        if (disposed) return
        setStatus(next)
        setError(null)
        if (!next.executable || installing(next.install))
          timer = setTimeout(refresh, STATUS_INTERVAL_MS)
      } catch (error) {
        if (!disposed) {
          setError(errorMessage(error))
          setConnection("failed")
        }
      }
    }
    void refresh()
    return () => {
      disposed = true
      clearTimeout(timer)
    }
  }, [client, visible, retry])

  const available = startable(status)
  useEffect(() => {
    if (!available || !visible) return
    setCapability(null)
    const socket = connectViewer((events) => client.connect(kind, events), {
      state: (state, reason) => {
        setConnection(state)
        setError(reason ?? null)
      },
      frame: (frame) => {
        if (frameListener.current) frameListener.current(frame)
        else socket.send({ type: "ack", seq: frame.header.seq })
      },
      region: (region) => domListener.current?.({ type: "region", region }),
      message: (message) => {
        switch (message.type) {
          case "domSession":
            setCapability(message.capability)
            break
          case "domBatch":
          case "domInputResult":
            domListener.current?.(message)
            break
          case "domFallback":
            failDom(message.reason)
            break
          case "tabs": {
            const created =
              waitingForNewTab.current &&
              message.tabs.find(
                (tab) => !waitingForNewTab.current!.has(tab.id) && tab.owner === "user"
              )
            setTabs(message.tabs)
            dispatchConsole({ type: "keep", tabs: message.tabs.map((tab) => tab.id) })
            setSelected((previous) =>
              selectTab(message.tabs, created?.id ?? previous, message.active)
            )
            if (created) waitingForNewTab.current = null
            break
          }
          case "needSwitch":
            setSelected(message.id)
            break
          case "agentCursor":
            setCursor(message)
            break
          case "picker":
            setPicker(message)
            break
          case "console":
            dispatchConsole({ type: "add", tab: message.tab, entry: message.entry })
            break
          case "grab":
            setGrabbing(false)
            grabbed(message.payload, message.error)
            break
          case "selection":
            setSelection(message.text)
            break
          case "download":
            setDownloads((items) =>
              [
                ...items.filter((item) => item.guid !== message.download.guid),
                message.download
              ].slice(-MAX_DOWNLOADS)
            )
            break
          case "ownerBlocked":
            setGrabbing(false)
            setError(OWNER_BLOCKED)
            break
          case "error":
            waitingForNewTab.current = null
            setGrabbing(false)
            setError(message.message)
            break
          case "restarted":
            setGrabbing(false)
            setError(message.reason)
            break
        }
      }
    })
    viewer.current = socket
    return () => {
      socket.close()
      viewer.current = null
      waitingForNewTab.current = null
    }
  }, [client, available, visible, retry, kind, failDom])
  useEffect(() => {
    if (connection === "live" && selected) rawSend({ type: "attach", id: selected })
    setPicker(null)
    setCursor(null)
    setSelection("")
    setGrabbing(false)
  }, [selected, connection, rawSend, visible])
  const agentOwned = current?.owner === "agent"
  useEffect(() => {
    if (!agentOwned || !grabbing) return
    rawSend({ type: "grab", on: false })
    setGrabbing(false)
  }, [agentOwned, grabbing, rawSend])

  return {
    client,
    status,
    connection,
    kind,
    chooseView: (next: ViewerKind) => chooseView(next, tabKey),
    fallback,
    dom: { capability, frameTicket: client.domFrame, subscribe: subscribeDom, fallback: failDom },
    error,
    tabs,
    current,
    downloads,
    cursor,
    picker,
    selection,
    grabbing,
    grab: (on: boolean) => {
      setGrabbing(on)
      send({ type: "grab", on })
    },
    consoleLines: current ? (consoleState.tabs[current.id] ?? []) : [],
    clearConsole: () => {
      if (current) dispatchConsole({ type: "clear", tab: current.id })
    },
    send,
    rawSend,
    subscribe,
    select: setSelected,
    setError,
    dismissPicker: () => setPicker(null),
    refresh: () => setRetry((value) => value + 1),
    visible
  }
}

export type BrowserSession = ReturnType<typeof useBrowser>
