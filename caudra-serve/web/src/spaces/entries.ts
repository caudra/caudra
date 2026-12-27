import { useContext, useEffect, useState } from "react"

import type { Entry, EntryList, Lists } from "#web/spaces/entry-field"
import type { SetPart, SpaceActivity, SpaceId, SpacesView } from "@/spaces/api"
import { choicesFor, type ChoiceGroup } from "@/spaces/choices"
import { ancestors, partOf, spaceOf, type Part } from "@/spaces/model"
import { sessionsText } from "@/spaces/text"
import { StoreContext, type AppState } from "@/store"

export const USED_HERE = "Used here"
const NO_ACTIVITY: SpaceActivity = { used: [], blocked: [], commands: [], nodes: [], offer: null }

/** What people call the thing `id` of `part`, where the limits write something else. */
function nameOf(part: Part, id: string, { modelCatalog }: AppState): string | undefined {
  if (part === "models.chat") return modelCatalog?.models.find((model) => model.id === id)?.name
  if (part === "provider_accounts") return id.slice(id.indexOf(":") + 1)
}

/** What was used in a space first, then what else there is, without the things that stand above already. */
function listsOf(part: Part, groups: ChoiceGroup[], { used, commands }: SpaceActivity, state: AppState): EntryList[] {
  const entry = (id: string, note?: string): Entry => ({ id, name: nameOf(part, id, state), note })
  const usedHere = part === "blocked" ? commands.map((command) => ({ id: command })) : used.filter((thing) => thing.part === part).map(({ item, sessions }) => entry(item, sessionsText(sessions)))
  const known = new Set(usedHere.map(({ id }) => id))
  const others = part === "blocked" ? [] : groups.map(({ group, names }) => ({ title: group || (usedHere.length > 0 ? "Others" : ""), entries: names.filter((name) => !known.has(name)).map((name) => entry(name)) }))
  return [{ title: USED_HERE, entries: usedHere }, ...others].filter(({ entries }) => entries.length > 0)
}

/** What a field for `part` lists in `space`. */
export function useLists(part: Part, space: SpaceId): Lists {
  const store = useContext(StoreContext)!
  const [lists, setLists] = useState<Lists>("reading")
  useEffect(() => {
    let current = true
    const { spacesClient } = store.getState()
    Promise.all([choicesFor(part, store.getState), spacesClient.activity(space).catch(() => NO_ACTIVITY)]).then(
      ([groups, activity]) => { if (current) setLists(listsOf(part, groups, activity, store.getState())) },
      () => { if (current) setLists("failed") },
    )
    return () => { current = false }
  }, [store, part, space])
  return lists
}

/** Finds the space whose limits keep a thing of `part` from the work in `space`, by the exact names in them. The server
 * decides that by its own rules. */
export function blockersOf(view: SpacesView | null, space: SpaceId, part: SetPart): (id: string) => string | undefined {
  const levels = view ? [...ancestors(view, space), ...[spaceOf(view, space)].filter((own) => own !== undefined)] : []
  return (id) => levels.find(({ limits }) => {
    const set = partOf(limits, part)
    return set !== undefined && ("only" in set ? !set.only.includes(id) : set.except.includes(id))
  })?.name
}

export const entriesIn = (lists: Lists): Entry[] => (Array.isArray(lists) ? lists.flatMap(({ entries }) => entries) : [])
