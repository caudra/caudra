import { useEffect } from "react"
import { useShallow } from "zustand/react/shallow"

import { signedIn } from "@/lib/api"
import { nodeOf, type NodeId } from "@/lib/node"
import { usePanel } from "@/router"
import { projectsOf, sessionNode, useApp, type AppState } from "@/store"
import { browserClient, type Viewer } from "./client"
import { selectedProject } from "./model"

const BROWSER_DISCOVERY_INTERVAL_MS = 5000
const CLOSE_TIMEOUT_MS = 5000
const KEY_SEPARATOR = "\n"

/** Per project, how many viewers stream its pages, and a count that moves
 * whenever one starts or stops, so a poll answered meanwhile is dropped. */
const viewers = new Map<string, { open: number; generation: number }>()

function entry(key: string) {
  let found = viewers.get(key)
  if (found === undefined) {
    found = { open: 0, generation: 0 }
    viewers.set(key, found)
  }
  return found
}

function watchKey(node: NodeId, project: string): string {
  return `${node}${KEY_SEPARATOR}${project}`
}

/** Marks a viewer of `project` open until the returned release: its own
 * `tabs` messages keep the project's pages current, so polling it pauses. */
export function holdDiscovery(node: NodeId, project: string): () => void {
  const watched = entry(watchKey(node, project))
  watched.open++
  watched.generation++
  return () => {
    watched.open--
    watched.generation++
  }
}

export function browserFor(project: string, node: NodeId) {
  return browserClient(project, signedIn(fetch, localStorage), location, node)
}

export interface SessionBrowserProject {
  node: NodeId
  /** Where the session runs, or the picked project's root. */
  cwd: string | null
  project: string | null
}

/** The project whose browser a new browser tab opens: the open session's,
 * or the picked project's, on the node that holds it. */
export function sessionBrowserProject(state: AppState, sessionId: string | null): SessionBrowserProject {
  const node = sessionId ? sessionNode(state, sessionId) : nodeOf(state.group)
  const cwd = sessionId ? (state.sessions[sessionId]?.cwd ?? null) : (state.group?.root ?? null)
  return { node, cwd, project: selectedProject(projectsOf(state, node), sessionId, cwd)?.id ?? null }
}

export function useSessionBrowserProject(): SessionBrowserProject {
  const { sessionId } = usePanel()
  return useApp(useShallow((state) => sessionBrowserProject(state, sessionId)))
}

/** Polls the browser of the session's project, and of every project with a
 * page in the layout, for the pages it has open, while the page is visible. */
export function useBrowserDiscovery() {
  const online = useApp((state) => state.connection === "online")
  const { node, project: current } = useSessionBrowserProject()
  const watched = useApp(
    useShallow((state) => {
      const keys = new Set<string>()
      if (current !== null) keys.add(watchKey(node, current))
      for (const tab of Object.values(state.center.tabs)) {
        if (tab.kind === "browser" || tab.kind === "browser-new") keys.add(watchKey(tab.node, tab.project))
      }
      return [...keys].sort()
    })
  )
  const report = useApp((state) => state.reportBrowserPages)
  useEffect(() => {
    if (!online || watched.length === 0) return
    let disposed = false
    const projects = watched.map((key) => {
      const [node, project] = key.split(KEY_SEPARATOR) as [NodeId, string]
      return { key, node, project }
    })
    const poll = () => {
      if (document.hidden) return
      for (const { key, node, project } of projects) {
        const watching = entry(key)
        if (watching.open > 0) continue
        const generation = watching.generation
        browserFor(project, node)
          .status()
          .then((status) => {
            if (!disposed && watching.open === 0 && watching.generation === generation) report(node, project, status.tabs)
          })
          .catch((error: unknown) => console.debug("Caudra did not check the project's browser", error))
      }
    }
    poll()
    const timer = setInterval(poll, BROWSER_DISCOVERY_INTERVAL_MS)
    document.addEventListener("visibilitychange", poll)
    return () => {
      disposed = true
      clearInterval(timer)
      document.removeEventListener("visibilitychange", poll)
    }
  }, [online, watched, report])
}

/** Closes `page` in `project`'s browser over a viewer of its own, which
 * attaches to no page, and lets the viewer go once the page is gone.
 * Polling the project waits meanwhile, so it cannot reopen the tab. */
export function closeBrowserPage(project: string, node: NodeId, page: string) {
  const release = holdDiscovery(node, project)
  let viewer: Viewer | null = null
  let done = false
  const finish = () => {
    if (done) return
    done = true
    clearTimeout(timer)
    viewer?.close()
    release()
  }
  const timer = setTimeout(finish, CLOSE_TIMEOUT_MS)
  browserFor(project, node)
    .connect("screencast", {
      message: (message) => {
        if (message.type === "hello") viewer?.send({ type: "closeTab", id: page })
        else if (message.type === "tabs" && !message.tabs.some((tab) => tab.id === page)) finish()
        else if (message.type === "error") finish()
      },
      frame: () => undefined,
      closed: finish,
    })
    .then((opened) => {
      viewer = opened
      if (done) opened.close()
    })
    .catch((error: unknown) => {
      console.debug("Caudra did not close the browser page", error)
      finish()
    })
}
