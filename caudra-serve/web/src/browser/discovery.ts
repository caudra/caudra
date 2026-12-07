import { useEffect, useMemo, useRef } from "react"
import { useShallow } from "zustand/react/shallow"

import { browserProjectKey } from "@/center/model"
import type { BrowserNews } from "@/events/stream"
import { signedIn } from "@/lib/api"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { usePanel } from "#web/router"
import { projectInstance, projectNode, projectsOf, sessionNode, useApp, type AppState } from "@/store"
import { browserClient, type Viewer } from "./client"
import { selectedProject } from "./model"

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

export function browserFor(project: string, node: NodeId, instance?: string) {
  return browserClient(project, signedIn(fetch, localStorage), location, node, instance)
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
  const node = projectNode(state, sessionId ? sessionNode(state, sessionId) : nodeOf(state.group))
  const cwd = sessionId ? (state.sessions[sessionId]?.cwd ?? null) : (state.group?.root ?? null)
  return { node, cwd, project: selectedProject(projectsOf(state, node), sessionId, cwd)?.id ?? null }
}

export function useSessionBrowserProject(): SessionBrowserProject {
  const { sessionId } = usePanel()
  return useApp(useShallow((state) => sessionBrowserProject(state, sessionId)))
}

/** Shows the pages the browser of the session's project, and of every
 * project with a page in the layout, has open, as the event stream tells
 * them. A project it has told nothing of is asked once, which also has the
 * server tell of it from then on. */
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
  const projects = useMemo(
    () =>
      watched.map((key) => {
        const [node, project] = key.split(KEY_SEPARATOR) as [NodeId, string]
        return { key, node, project }
      }),
    [watched]
  )
  const news = useApp(
    useShallow((state) => projects.map(({ node, project }) => state.browserNews[browserProjectKey(node, project)] ?? null))
  )
  const instances = useApp(useShallow((state) => projects.map(({ node, project }) => projectInstance(state, node, project))))
  const report = useApp((state) => state.reportBrowserPages)
  const asked = useRef(new Set<string>())
  const reported = useRef(new Map<string, BrowserNews>())
  useEffect(() => {
    if (!online) asked.current.clear()
  }, [online])
  useEffect(() => {
    if (!online) return
    let disposed = false
    projects.forEach(({ key, node, project }, index) => {
      const told = news[index]
      const watching = entry(key)
      if (told) {
        if (reported.current.get(key) === told) return
        reported.current.set(key, told)
        report(node, project, told.tabs)
        return
      }
      const instance = instances[index]
      if (watching.open > 0 || asked.current.has(key) || (node !== SELF_NODE && instance === undefined)) return
      asked.current.add(key)
      const generation = watching.generation
      browserFor(project, node, instance)
        .status()
        .then((status) => {
          if (!disposed && watching.open === 0 && watching.generation === generation) report(node, project, status.tabs)
        })
        .catch((error: unknown) => console.debug("Caudra did not check the project's browser", error))
    })
    return () => {
      disposed = true
    }
  }, [online, projects, news, instances, report])
}

/** Runs {@link useBrowserDiscovery} on its own, so the browser news it
 * reads redraws only this. */
export function BrowserDiscovery() {
  useBrowserDiscovery()
  return null
}

/** Closes `page` in `project`'s browser over a viewer of its own, which
 * attaches to no page, and lets the viewer go once the page is gone.
 * Polling the project waits meanwhile, so it cannot reopen the tab. */
export function closeBrowserPage(project: string, node: NodeId, page: string, instance?: string) {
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
  browserFor(project, node, instance)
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
