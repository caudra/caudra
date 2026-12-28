import { useContext, useEffect, useMemo, useState } from "react"

import type { Entry, EntryList } from "#web/spaces/entry-field"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { Blockers, SetPart, SpaceActivity, SpaceId } from "@/spaces/api"
import { choicesFor, type ChoiceGroup } from "@/spaces/choices"
import { ACCESS_PARTS } from "@/spaces/model"
import { partTitle, sessionsText, spaceLabel } from "@/spaces/text"
import { StoreContext, useApp } from "@/store"

const USED_HERE = "Used here"
const NO_CHOICES: ChoiceGroup[] = []

type Activity = SpaceActivity | null | undefined

/** The activity of the open space, shared by the fields of a form. */
export function useActivity(space: SpaceId): Activity {
  const client = useApp((state) => state.spacesClient)
  const [read, setRead] = useState<{ space: SpaceId; activity: Activity }>()
  useEffect(() => {
    let current = true
    void client.activity(space).catch(() => null).then((activity) => { if (current) setRead({ space, activity }) })
    return () => { current = false }
  }, [client, space])
  return read?.space === space ? read.activity : undefined
}

/** A limit can name anything used here. An agent's list only offers choices its machine has. */
function listsOf(part: SetPart | "commands", groups: ChoiceGroup[], activity: Activity, forAgent: boolean): EntryList[] {
  const catalog = new Map(groups.flatMap(({ group, names, labels }) => names.map((id) => [id, { group, label: labels?.[id] }] as const)))
  const entry = (id: string, note?: string): Entry => {
    const { group, label } = catalog.get(id) ?? {}
    if (part === "profiles" || part === "skills") return { id, detail: label, note }
    return { id, name: part === "provider_accounts" ? id.slice(id.indexOf(":") + 1) : label, note, group }
  }
  const used = part === "commands" ? (activity?.commands ?? []).map((id) => entry(id))
    : (activity?.used ?? []).filter((thing) => thing.part === part && (!forAgent || catalog.has(thing.item))).map(({ item, sessions }) => entry(item, sessionsText(sessions)))
  const seen = new Set(used.map(({ id }) => id))
  const lists: EntryList[] = [{ title: USED_HERE, entries: used }]
  for (const { group, names, whole } of groups) {
    const members = [...new Set(names)].map((id) => entry(id))
    lists.push({ title: group || (forAgent && used.length === 0 ? "" : partTitle(part)), entries: members.filter(({ id }) => !seen.has(id)), members, whole })
    for (const id of names) seen.add(id)
  }
  return lists.filter(({ entries, whole }) => entries.length > 0 || whole !== undefined)
}

/** Neither a slow catalog nor a slow activity read holds up the other list. */
export function useLists(part: SetPart | "commands", activity: Activity, node?: NodeId | null) {
  const store = useContext(StoreContext)!
  const [read, setRead] = useState<{ part: SetPart; node?: NodeId; groups: ChoiceGroup[] | null }>()
  useEffect(() => {
    if (part === "commands" || node === null) return
    let current = true
    void choicesFor(part, store.getState, node ?? SELF_NODE).catch(() => null).then((groups) => { if (current) setRead({ part, node, groups }) })
    return () => { current = false }
  }, [store, part, node])
  const groups = part === "commands" ? NO_CHOICES : node === null ? null : read?.part === part && read.node === node ? read.groups : undefined
  const lists = useMemo(() => listsOf(part, groups ?? [], activity, node !== undefined), [part, groups, activity, node])
  const status = groups === null || activity === null ? "failed" : groups === undefined || activity === undefined ? "reading" : undefined
  return { lists, status } as const
}

/** The server checks every level. An old answer never marks the choices of a new request. */
export function useBlockers(part: SetPart, space: SpaceId | null, items: string[]) {
  const client = useApp((state) => state.spacesClient)
  const view = useApp((state) => state.spaces)
  const revision = view?.revision
  const [read, setRead] = useState<{ items: string[]; space: SpaceId; revision?: number; blocked: Blockers }>()
  useEffect(() => {
    if (space === null || items.length === 0) return
    let current = true
    client.blockers(ACCESS_PARTS[part]!, items).then((blocked) => {
      if (current) setRead({ items, space, revision, blocked })
    }, () => {})
    return () => { current = false }
  }, [client, part, space, items, revision])
  return (id: string) => {
    if (space === null || !view || read?.items !== items || read.space !== space || read.revision !== revision) return
    const blocker = read.blocked[id]?.[space]
    return blocker && spaceLabel(view, blocker)
  }
}

export const entriesIn = (lists: EntryList[]) => lists.flatMap(({ entries }) => entries)
