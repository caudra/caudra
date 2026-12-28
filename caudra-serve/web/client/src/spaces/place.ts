import { useShallow } from "zustand/react/shallow"

import { nodeOf, type NodeId } from "@/lib/node"
import { checkoutAt, groupProject, placeLabel } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import type { Candidate } from "@/sessions/send-to"
import { ALL_SPACES, GENERAL, type SpaceId, type SpacesView } from "@/spaces/api"
import { divided } from "@/spaces/model"
import { askedSpace, sessionSpace } from "@/spaces/scope"
import { PICKED_SPACE, placeInSpace, spaceBefore, spaceLabel } from "@/spaces/text"
import { machineLabel, projectNode, projectsOf, useApp, type AppState } from "@/store"

const ITS_SPACE = "its space"
const SPACE_BEFORE_NAME = /\b(spc_\w+)\//g

/** A place, as {@link placeLabel} names it, and what stands before it, as {@link spaceBefore} has it. */
export interface PlaceInSpace {
  space: string | null
  place: string
}

/** The space a list leaves unnamed: the picked one, else the home of the picked project. A list of every space names
 * them all. */
export function pickedHome(state: Pick<AppState, "group" | "space" | "spaces" | "projectTree" | "nodeProjects">): SpaceId {
  const { group, space, spaces } = state
  if (spaces === null || !divided(spaces)) return GENERAL
  if (space !== null) return space
  if (group === null) return ALL_SPACES
  return groupProject(group, projectsOf(state, nodeOf(group)) ?? [])?.spaces?.[0] ?? GENERAL
}

/** The home of the project at `cwd` on `node`, as far as the page knows. */
export function homeAt(state: AppState, node: NodeId, cwd: string): SpaceId | undefined {
  return checkoutAt(cwd, projectsOf(state, node) ?? [])?.project.spaces?.[0]
}

/** The space a new chat in `cwd` on `node` opens in, as far as the page knows: the one it asks for, else the home of the
 * project there. */
export function openingSpace(state: AppState, node: NodeId, cwd: string): SpaceId | undefined {
  return askedSpace(state, node, cwd) ?? homeAt(state, node, cwd)
}

type Placed = Pick<ListedSession, "id" | "cwd" | "node" | "space">

function placeIn(state: Pick<AppState, "spaces" | "projectTree" | "nodeProjects">, session: Placed, space: SpaceId | null, unnamed?: SpaceId): PlaceInSpace {
  return { space: spaceBefore(state.spaces, space, unnamed), place: placeLabel(session.cwd, projectsOf(state, nodeOf(session)) ?? []) }
}

/** Where `session` works. */
export function sessionPlace(state: AppState, session: Placed): PlaceInSpace {
  return placeIn(state, session, sessionSpace(state, session))
}

/** Where `session` works, in a list that leaves out the space {@link pickedHome} answers. Many rows ask, so each looks
 * through the spaces and the projects only as it draws, not on every change of the store. */
export function useListedPlace(session: Placed): PlaceInSpace {
  const itsSpace = useApp((state) => sessionSpace(state, session))
  const names = useApp(useShallow(({ group, space, spaces, projectTree, nodeProjects }) => ({ group, space, spaces, projectTree, nodeProjects })))
  return placeIn(names, session, itsSpace, pickedHome(names))
}

/** Where a candidate works and on which machine, which is null on a server that links none. */
export function candidatePlace(state: AppState, candidate: Candidate): PlaceInSpace & { machine: string | null } {
  const node = projectNode(state, candidate.node)
  return { ...sessionPlace(state, { ...candidate, node }), machine: machineLabel(state, node) }
}

/** How a label names the space whose sessions share what the session `id` keeps for them all, or null while every session
 * shares it, or none does as nobody put `id` in a space. */
export function sharingSpace({ spaces, statuses, known }: Pick<AppState, "spaces" | "statuses" | "known">, id: string): string | null {
  const session = statuses[id] ?? known[id]
  if (spaces === null || !divided(spaces) || session?.space === null) return null
  return (session && spaceLabel(spaces, session.space ?? GENERAL)) ?? ITS_SPACE
}

/** What the picked space is called, or null while none is picked. */
export function pickedName({ space, spaces }: Pick<AppState, "space" | "spaces">): string | null {
  return space && ((spaces && spaceLabel(spaces, space)) ?? PICKED_SPACE)
}

/** `text` with the space of each scoped name in it by its label, as {@link placeInSpace} puts it. A space without one
 * keeps its ID, which tells its names from the same ones elsewhere. */
export function readNames(spaces: SpacesView | null, text: string): string {
  return text.replace(SPACE_BEFORE_NAME, (scope, space: SpaceId) => placeInSpace(spaces, space, "") || scope)
}
