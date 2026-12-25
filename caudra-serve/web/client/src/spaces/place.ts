import { nodeOf } from "@/lib/node"
import { placeLabel } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import type { Candidate } from "@/sessions/send-to"
import { GENERAL, type SpaceId, type SpacesView } from "@/spaces/api"
import { divided } from "@/spaces/model"
import { sessionSpace } from "@/spaces/scope"
import { placeInSpace, spaceBefore, spaceLabel } from "@/spaces/text"
import { machineLabel, projectNode, projectsOf, type AppState } from "@/store"

const ITS_SPACE = "its space"
const SPACE_BEFORE_NAME = /\b(spc_\w+)\//g

/** A place, as {@link placeLabel} names it, and what stands before it, as {@link spaceBefore} has it. */
export interface PlaceInSpace {
  space: string | null
  place: string
}

/** Where `session` works. */
export function sessionPlace(state: AppState, session: Pick<ListedSession, "id" | "cwd" | "node" | "space">): PlaceInSpace {
  return { space: spaceBefore(state.spaces, sessionSpace(state, session)), place: placeLabel(session.cwd, projectsOf(state, nodeOf(session)) ?? []) }
}

/** Where a candidate works and on which machine, which is null on a server that links none. */
export function candidatePlace(state: AppState, { id, cwd, node }: Candidate): PlaceInSpace & { machine: string | null } {
  const on = projectNode(state, node)
  return { ...sessionPlace(state, { id, cwd, node: on, space: state.known[id]?.space }), machine: machineLabel(state, on) }
}

/** How a label names the space whose sessions share what the session `id` keeps for them all, or null while every session
 * shares it, or none does as nobody put `id` in a space. */
export function sharingSpace({ spaces, statuses, known }: Pick<AppState, "spaces" | "statuses" | "known">, id: string): string | null {
  const session = statuses[id] ?? known[id]
  if (spaces === null || !divided(spaces) || session?.space === null) return null
  return (session && spaceLabel(spaces, session.space ?? GENERAL)) ?? ITS_SPACE
}

/** What the picked space is called, or null while none is picked or the spaces are not read yet. */
export function pickedName({ space, spaces }: Pick<AppState, "space" | "spaces">): string | null {
  return (space !== null && spaces !== null && spaceLabel(spaces, space)) || null
}

/** `text` with the space of each scoped name in it by its label, as {@link placeInSpace} puts it. */
export function readNames(spaces: SpacesView | null, text: string): string {
  return text.replace(SPACE_BEFORE_NAME, (_, space: SpaceId) => placeInSpace(spaces, space, ""))
}
