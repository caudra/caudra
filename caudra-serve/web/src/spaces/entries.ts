import { useContext, useEffect, useMemo, useState } from "react"

import type { Entry, EntryList } from "#web/spaces/entry-field"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { Blockers, SetPart, SpaceActivity, SpaceId } from "@/spaces/api"
import { choicesFor, type ChoiceGroup } from "@/spaces/choices"
import { ACCESS_PARTS, covering } from "@/spaces/model"
import { IN_THIS_LIMIT, partTitle, sessionsText, spaceLabel } from "@/spaces/text"
import { StoreContext, useApp } from "@/store"

const USED_HERE = "Used here"
const NO_CHOICES: ChoiceGroup[] = []
const NO_NAMES: string[] = []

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

/** A limit can name anything used here, and has the names `first`. An agent's list only offers choices its machine has. */
function listsOf(part: SetPart | "commands", groups: ChoiceGroup[], activity: Activity, forAgent: boolean, first: string[]): EntryList[] {
  const catalog = new Map(groups.flatMap(({ group, names, labels }) => names.map((id) => [id, { group, label: labels?.[id] }] as const)))
  const used = new Map(part === "commands" ? (activity?.commands ?? []).map((id) => [id, undefined] as const)
    : (activity?.used ?? []).filter((thing) => thing.part === part && (!forAgent || catalog.has(thing.item))).map(({ item, sessions }) => [item, sessionsText(sessions)] as const))
  /** The groups that one name stands for, which hold for names the catalog lacks too. */
  const wide = groups.flatMap(({ group, whole }) => (whole === undefined || part === "commands" ? [] : [{ group, holds: covering(part, whole) }]))
  const titleOf = (group: string) => group || (forAgent && used.size === 0 ? "" : partTitle(part))
  const entry = (id: string): Entry => {
    const { group = wide.find(({ holds }) => holds(id))?.group, label } = catalog.get(id) ?? {}
    const known = { id, note: used.get(id), group: group === undefined ? undefined : titleOf(group) }
    if (part === "profiles" || part === "skills") return { ...known, detail: label }
    const isAccount = part === "provider_accounts" && (catalog.has(id) || used.has(id))
    return { ...known, name: isAccount ? id.slice(id.indexOf(":") + 1) : label }
  }
  const all = new Map([...first, ...used.keys(), ...catalog.keys()].map((id) => [id, entry(id)]))
  const left = new Map(all)
  /** The entries of `ids` that no list above has. */
  const next = (ids: Iterable<string>) => [...ids].flatMap((id) => { const entry = left.get(id); left.delete(id); return entry ?? [] })
  const lists: EntryList[] = [{ title: IN_THIS_LIMIT, entries: next(first) }, { title: USED_HERE, entries: next(used.keys()) }]
  for (const { group, names, whole } of groups) {
    const title = titleOf(group)
    const members = whole === undefined ? [...new Set(names)].map((id) => all.get(id)!) : [...all.values()].filter((entry) => entry.group === title && entry.id !== whole)
    lists.push({ title, entries: next(names), members, whole })
  }
  return lists.filter(({ entries, whole }) => entries.length > 0 || whole !== undefined)
}

/** Neither a slow catalog nor a slow activity read holds up the other list. */
export function useLists(part: SetPart | "commands", activity: Activity, { node, first = NO_NAMES }: { node?: NodeId | null; first?: string[] } = {}) {
  const store = useContext(StoreContext)!
  const [read, setRead] = useState<{ part: SetPart; node?: NodeId; groups: ChoiceGroup[] | null }>()
  useEffect(() => {
    if (part === "commands" || node === null) return
    let current = true
    void choicesFor(part, store.getState, node ?? SELF_NODE).catch(() => null).then((groups) => { if (current) setRead({ part, node, groups }) })
    return () => { current = false }
  }, [store, part, node])
  const groups = part === "commands" ? NO_CHOICES : node === null ? null : read?.part === part && read.node === node ? read.groups : undefined
  const lists = useMemo(() => listsOf(part, groups ?? [], activity, node !== undefined, first), [part, groups, activity, node, first])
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
