import { useEffect, useState } from "react"

import type { ComputerLogs } from "@/computers/api"
import { errorMessage } from "@/lib/error-message"
import { nodeOf, type NodeId } from "@/lib/node"
import { useKept } from "@/lib/use-kept"
import { nodeComputers, shownTerminals, useApp, type NodeComputers } from "@/store"
import type { TerminalInfo } from "@/terminal/api"

export type LogsView = { state: "loading" } | { state: "ready"; logs: ComputerLogs } | { state: "failed"; message: string }

/** What the page read of `node`'s computers and its image catalog, read again as the hook mounts. */
export function useNodeComputers(node: NodeId): NodeComputers {
  const refresh = useApp((state) => state.refreshComputers)
  const readImages = useApp((state) => state.readComputerImages)
  useEffect(() => {
    void refresh(node)
    void readImages(node)
  }, [refresh, readImages, node])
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
