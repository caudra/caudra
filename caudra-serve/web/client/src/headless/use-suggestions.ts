import type { AvailableCommand } from "@agentclientprotocol/sdk"
import { useEffect, useState } from "react"

import type { ChatSession } from "@/chat/types"
import { commandSuggestions, sessionSuggestions, triggerAt, type Suggestion } from "@/composer/suggestions"
import { within } from "@/lib/paths"
import type { ListedSession } from "@/sessions/api"
import { projectsOf, useApp } from "@/store"
import { browsable } from "@/workbench/model"

const SEARCH_DELAY_MS = 120

export function useSuggestions(session: Pick<ChatSession, "id" | "node" | "cwd">, text: string, cursor: number | null,
  commands: AvailableCommand[], listed: ListedSession[]) {
  const projects = useApp((state) => projectsOf(state, session.node))
  const findFiles = useApp((state) => state.findFiles)
  const [paths, setPaths] = useState<string[]>([])
  const [filesError, setFilesError] = useState<string | null>(null)
  const trigger = cursor === null ? null : triggerAt(text, cursor)
  const query = trigger?.kind === "mention" ? trigger.query : null
  const cwd = session.cwd
  const tree = projects?.flatMap(browsable)
    .filter((tree) => cwd != null && within(tree.root, cwd))
    .toSorted((a, b) => b.root.length - a.root.length)[0]
  const { id, root, node } = tree ?? {}

  useEffect(() => {
    setPaths([])
    setFilesError(null)
    if (query === null || !id || !root || !cwd) return
    const prefix = cwd === root ? "" : `${cwd.slice(root.length + 1)}/`
    const abort = new AbortController()
    const timer = setTimeout(() => {
      void findFiles(id, query, abort.signal, node).then((found) => {
        if (!abort.signal.aborted) setPaths(found.filter((path) => path.startsWith(prefix)).map((path) => path.slice(prefix.length)))
      }).catch(() => {
        if (!abort.signal.aborted) setFilesError("File suggestions are unavailable. You can still type a path.")
      })
    }, SEARCH_DELAY_MS)
    return () => {
      clearTimeout(timer)
      abort.abort()
    }
  }, [id, root, node, cwd, query, findFiles])

  function suggestions(resources: Suggestion[] = []): Suggestion[] {
    if (!trigger) return []
    if (trigger.kind === "command") return commandSuggestions(commands, trigger.query)
    return [
      ...paths.map((path) => ({ id: path, label: path, detail: "File", insert: `@${path.includes(" ") ? JSON.stringify(path) : path}` })),
      ...resources,
      ...sessionSuggestions(listed, trigger.query, session.id)
    ]
  }

  return { trigger, suggestions, paths, filesError }
}
