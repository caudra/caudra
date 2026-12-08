import { useEffect, useRef, useState } from "react"
import { useShallow } from "zustand/react/shallow"
import { shallow } from "zustand/shallow"

import { useAppSessionUsers } from "@/headless/use-apps"
import { shared } from "@/lib/share"
import { SELF_NODE, nodeIdSchema, type NodeId } from "@/lib/node"
import type { SessionMatch } from "@/sessions/api"
import {
  foundCandidates,
  INDEXING,
  matchingCandidates,
  NO_MATCHES,
  rankState,
  rankTargets,
  SEARCHING,
  TARGET_GROUPS,
  type Candidate,
  type Ranked,
  type RankState,
  type Signals,
} from "@/sessions/send-to"
import { sourceKey, type Source } from "@/sessions/source"
import { NOT_LISTED, useActiveOutside } from "@/sessions/use-organized"
import { linkedMachines, useApp } from "@/store"

export const SEARCH_DELAY_MS = 250
const NOTHING_FOUND: Candidate[] = []

type Searched = { node: NodeId; instance?: string }
type Answer = Searched & { archived: boolean; matches: SessionMatch[]; indexing: boolean }

type Ranking = { key: string; inputs: RankState; signals: Signals; ranked: Ranked }

/** The sessions `source` can add to, as {@link rankTargets} ranks them, and for an app with the
 * sessions that used it learned first. It ranks them again only as what ranks them changes, and an
 * answer equal to the last keeps its identity. */
export function useCandidates(source: Source, { routed, visits, linked, except, mentions }: Omit<Signals, "now">): Ranked {
  const [now] = useState(Date.now)
  const last = useRef<Ranking | null>(null)
  useAppSessionUsers(source.kind === "app" ? source.app : null)
  return useApp((state) => {
    const key = sourceKey(source)
    const inputs = rankState(state, source)
    const signals: Signals = { routed, visits, linked, except, mentions, now }
    const previous = last.current
    if (previous !== null && previous.key === key && shallow(previous.inputs, inputs) && shallow(previous.signals, signals)) return previous.ranked
    const ranked = shared(previous?.ranked, rankTargets(inputs, source, signals))
    last.current = { key, inputs, signals, ranked }
    return ranked
  })
}

function searchedKey({ node, instance }: Searched): string {
  return instance === undefined ? node : `${node}\n${instance}`
}

function searchedOf(key: string): Searched {
  const [node, instance] = key.split("\n")
  return { node: nodeIdSchema.parse(node), ...(instance === undefined ? {} : { instance }) }
}

/** What the server finds for `query` beyond `shown` and `except`, and each process of every linked
 * machine, older and archived sessions alike, asked once the typing pauses and again while an index
 * catches up. */
function useFoundSessions(query: string, shown: readonly Candidate[], except?: string): { found: Candidate[]; searching: boolean; indexing: boolean } {
  const searched = useApp(
    useShallow((state) => [SELF_NODE, ...linkedMachines(state).flatMap((machine) =>
      machine.instances.length === 0 ? [machine.id] : machine.instances.map(({ instance }) => searchedKey({ node: machine.id, instance })))])
  )
  const findSessions = useApp((state) => state.findSessions)
  const [answers, setAnswers] = useState<Answer[]>([])
  const [searching, setSearching] = useState(false)
  const words = query.trim()
  useEffect(() => {
    setAnswers([])
    setSearching(words !== "")
    if (words === "") return
    let disposed = false
    const ask = async (key: string, archived: boolean) => {
      const where = searchedOf(key)
      for (let indexing = true; indexing && !disposed; ) {
        const answer = await findSessions(where.node, where.instance, words, archived)
        if (disposed) return
        indexing = answer.indexing
        setAnswers((previous) => [...previous.filter((other) => searchedKey(other) !== key || other.archived !== archived), { ...where, archived, ...answer }])
      }
    }
    const timer = setTimeout(() => {
      const asked = searched.flatMap((key) => [false, true].map((archived) => ask(key, archived).catch((error: unknown) => console.debug("Caudra did not search a machine's sessions", error))))
      void Promise.all(asked).then(() => {
        if (!disposed) setSearching(false)
      })
    }, SEARCH_DELAY_MS)
    return () => {
      disposed = true
      clearTimeout(timer)
    }
  }, [words, searched, findSessions])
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
 * beyond them and `except`, such as a session that matches only by what was said in it, which lists
 * as its candidate where it is one, and what it says under them while it searches or finds nothing.
 * The sessions that wait or work outside the page's lists are learned while it shows. */
export function usePickerRows(query: string, candidates: readonly Candidate[], except?: string): { rows: Candidate[]; status: string | null } {
  useActiveOutside(NOT_LISTED)
  const local = matchingCandidates(candidates, query)
  const { found, searching, indexing } = useFoundSessions(query, local, except)
  const byId = new Map(candidates.map((candidate) => [candidate.id, candidate]))
  const listed = [...local, ...found.map((candidate) => byId.get(candidate.id) ?? candidate)]
  const rows = TARGET_GROUPS.flatMap((group) => listed.filter((candidate) => candidate.group === group))
  const status = searching ? SEARCHING : indexing ? INDEXING : rows.length === 0 && query.trim() !== "" ? NO_MATCHES : null
  return { rows, status }
}
