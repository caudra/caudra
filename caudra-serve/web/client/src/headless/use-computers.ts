import { useEffect, useState } from "react"

import type { ComputerLogs } from "@/computers/api"
import { errorMessage } from "@/lib/error-message"
import { nodeOf, type NodeId } from "@/lib/node"
import { useKept } from "@/lib/use-kept"
import { nodeComputers, shownTerminals, useApp, type NodeComputers } from "@/store"
import type { TerminalInfo } from "@/terminal/api"

export type LogsView = { state: "loading" } | { state: "ready"; logs: ComputerLogs } | { state: "failed"; message: string }

/** Keeps `node`'s computers read while `watching`. */
export function useWatchComputers(node: NodeId, watching = true) {
  const watch = useApp((state) => state.watchComputers)
  useEffect(() => (watching ? watch(node) : undefined), [watch, node, watching])
}

/** Keeps the computers of all `nodes` read. */
export function useWatchedComputers(nodes: readonly NodeId[]) {
  const watch = useApp((state) => state.watchComputers)
  useEffect(() => {
    const watches = nodes.map((node) => watch(node))
    return () => watches.forEach((end) => end())
  }, [watch, nodes.join()])
}

/** Keeps `node`'s templates read with its computers while `watching`. */
export function useWatchTemplates(node: NodeId, watching = true) {
  const watch = useApp((state) => state.watchTemplates)
  useEffect(() => (watching ? watch(node) : undefined), [watch, node, watching])
}

/** What the page read of `node`'s computers, kept read while the hook is mounted and `watching`, and its image catalog,
 * read as it starts watching. */
export function useNodeComputers(node: NodeId, watching = true): NodeComputers {
  const readImages = useApp((state) => state.readComputerImages)
  useWatchComputers(node, watching)
  useEffect(() => {
    if (watching) void readImages(node)
  }, [readImages, node, watching])
  return useApp((state) => nodeComputers(state, node))
}

/** The terminals open in computer `name` on `node`. */
export function useComputerTerminals(node: NodeId, name: string): TerminalInfo[] {
  return useApp(useKept((state) => shownTerminals(state).filter((terminal) => terminal.computer === name && nodeOf(terminal) === node)))
}

/** The end of computer `name`'s logs, read again on `reload`. */
export function useComputerLogs(node: NodeId, name: string) {
  const api = useApp((state) => state.computersApi)
  const [view, setView] = useState<LogsView>({ state: "loading" })
  const [reads, setReads] = useState(0)
  useEffect(() => {
    let current = true
    setView({ state: "loading" })
    api(node).logs(name).then(
      (logs) => current && setView({ state: "ready", logs }),
      (error: unknown) => current && setView({ state: "failed", message: errorMessage(error) })
    )
    return () => {
      current = false
    }
  }, [api, node, name, reads])
  return { view, reload: () => setReads((count) => count + 1) }
}
