import { useEffect, useState } from "react"
import { useShallow } from "zustand/react/shallow"

import { useAppSessionUsers } from "@/headless/use-apps"
import { useKept } from "@/lib/use-kept"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { SessionMatch } from "@/sessions/api"
import {
  foundCandidates,
  INDEXING,
  matchingCandidates,
  NO_MATCHES,
  SEARCHING,
  TARGET_GROUPS,
  targetCandidates,
  type Candidate,
  type Signals,
} from "@/sessions/send-to"
import type { Source } from "@/sessions/source"
import { NOT_LISTED, useActiveOutside } from "@/sessions/use-organized"
import { linkedMachines, useApp } from "@/store"

export const SEARCH_DELAY_MS = 250
const NOTHING_FOUND: Candidate[] = []

type Answer = { node: NodeId; archived: boolean; matches: SessionMatch[]; indexing: boolean }

/** The sessions `source` can add to, as {@link targetCandidates} ranks them, with the sessions that
 * wait or work outside the list and, for an app, those that used it learned first. */
export function useCandidates(source: Source, signals: Omit<Signals, "now">): Candidate[] {
  const [now] = useState(Date.now)
  useActiveOutside(NOT_LISTED)
  useAppSessionUsers(source.kind === "app" ? source.app : null)
  return useApp(useKept((state) => targetCandidates(state, source, { ...signals, now })))
}

/** What the server of each linked machine finds for `query` beyond `shown` and `except`, older and archived
 * sessions alike, asked once the typing pauses and again while an index catches up. */
function useFoundSessions(query: string, shown: readonly Candidate[], except?: string): { found: Candidate[]; searching: boolean; indexing: boolean } {
  const nodes = useApp(useShallow((state) => [SELF_NODE, ...linkedMachines(state).map((machine) => machine.id)]))
  const findSessions = useApp((state) => state.findSessions)
  const [answers, setAnswers] = useState<Answer[]>([])
  const [searching, setSearching] = useState(false)
  const words = query.trim()
  useEffect(() => {
    setAnswers([])
    setSearching(words !== "")
    if (words === "") return
    let disposed = false
    const ask = async (node: NodeId, archived: boolean) => {
      for (let indexing = true; indexing && !disposed; ) {
        const answer = await findSessions(node, words, archived)
        if (disposed) return
        indexing = answer.indexing
        setAnswers((previous) => [...previous.filter((other) => other.node !== node || other.archived !== archived), { node, archived, ...answer }])
      }
    }
    const timer = setTimeout(() => {
      const asked = nodes.flatMap((node) => [false, true].map((archived) => ask(node, archived).catch((error: unknown) => console.debug("Caudra did not search a machine's sessions", error))))
      void Promise.all(asked).then(() => {
        if (!disposed) setSearching(false)
      })
    }, SEARCH_DELAY_MS)
    return () => {
      disposed = true
      clearTimeout(timer)
    }
  }, [words, nodes, findSessions])
  if (words === "") return { found: NOTHING_FOUND, searching: false, indexing: false }
  const seen = new Set(shown.map((candidate) => candidate.id))
  if (except !== undefined) seen.add(except)
  const found = [false, true].flatMap((archived) =>
    answers.filter((answer) => answer.archived === archived).flatMap((answer) => {
      const added = foundCandidates(answer.matches, archived, seen)
      for (const candidate of added) seen.add(candidate.id)
      return added
    })
  )
  return { found, searching, indexing: answers.some((answer) => answer.indexing) }
}

/** What a picker lists for `query`, by group: the `candidates` that match it, then what servers find
 * beyond them and `except`, and what it says under them while it searches or finds nothing. */
export function usePickerRows(query: string, candidates: readonly Candidate[], except?: string): { rows: Candidate[]; status: string | null } {
  const local = matchingCandidates(candidates, query)
  const { found, searching, indexing } = useFoundSessions(query, candidates, except)
  const rows = TARGET_GROUPS.flatMap((group) => [...local, ...found].filter((candidate) => candidate.group === group))
  const status = searching ? SEARCHING : indexing ? INDEXING : rows.length === 0 && query.trim() !== "" ? NO_MATCHES : null
  return { rows, status }
}
