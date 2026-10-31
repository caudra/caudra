import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { signedIn } from "@/lib/api"
import { errorMessage } from "@/workbench/model"
import { browserClient, type Frame, type Viewer } from "./client"
import { connectViewer, type ConnectionState } from "./connection"
import { installing, ownership, selectTab } from "./model"
import type { BrowserStatus, ClientMessage, ServerMessage, Tab, ViewerKind } from "./schema"

type Download = Extract<ServerMessage, { type: "download" }>["download"]
const STATUS_INTERVAL_MS = 1500
const MAX_DOWNLOADS = 30
const OWNER_BLOCKED = "Agent is using this tab. Choose Take over to interact with it."

export function useBrowser(project: string, requested: string | undefined) {
  const client = useMemo(() => browserClient(project, signedIn(fetch, localStorage)), [project])
  const [visible, setVisible] = useState(!document.hidden)
  const [status, setStatus] = useState<BrowserStatus | null>(null)
  const [connection, setConnection] = useState<ConnectionState>("connecting")
  const [kind, setKind] = useState<ViewerKind>("screencast")
  const [error, setError] = useState<string | null>(null)
  const [tabs, setTabs] = useState<Tab[]>([])
  const [selected, setSelected] = useState<string | null>(requested ?? null)
  const [downloads, setDownloads] = useState<Download[]>([])
  const [cursor, setCursor] = useState<Extract<ServerMessage, { type: "agentCursor" }> | null>(null)
  const [picker, setPicker] = useState<Extract<ServerMessage, { type: "picker" }> | null>(null)
  const [selection, setSelection] = useState("")
  const [retry, setRetry] = useState(0)
  const viewer = useRef<Viewer | null>(null)
  const frameListener = useRef<((frame: Frame) => void) | null>(null)
  const waitingForNewTab = useRef<Set<string> | null>(null)
  const tabsRef = useRef(tabs)
  tabsRef.current = tabs
  const current = tabs.find((tab) => tab.id === selected) ?? null
  const currentRef = useRef(current)
  currentRef.current = current

  const rawSend = useCallback((message: ClientMessage) => viewer.current?.send(message), [])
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

  const available = !!status?.executable
  useEffect(() => {
    if (!available || !visible) return
    const socket = connectViewer((events) => client.connect("screencast", events), {
      state: (state, reason) => {
        setConnection(state)
        setError(reason ?? null)
      },
      frame: (frame) => {
        if (frameListener.current) frameListener.current(frame)
        else socket.send({ type: "ack", seq: frame.header.seq })
      },
      message: (message) => {
        switch (message.type) {
          case "hello":
            setKind(message.kind)
            break
          case "tabs": {
            const created =
              waitingForNewTab.current &&
              message.tabs.find(
                (tab) => !waitingForNewTab.current!.has(tab.id) && tab.owner === "user"
              )
            setTabs(message.tabs)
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
            setError(OWNER_BLOCKED)
            break
          case "error":
            waitingForNewTab.current = null
            setError(message.message)
            break
          case "restarted":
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
  }, [client, available, visible, retry])
  useEffect(() => {
    if (connection === "live" && selected) rawSend({ type: "attach", id: selected })
    setPicker(null)
    setCursor(null)
    setSelection("")
  }, [selected, connection, rawSend, visible])

  return {
    client,
    status,
    connection,
    kind,
    error,
    tabs,
    current,
    downloads,
    cursor,
    picker,
    selection,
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
