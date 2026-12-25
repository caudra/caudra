import { SELF_NODE, type NodeId } from "@/lib/node"
import { checkoutAt, type Project } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import { GENERAL, type SpaceId } from "@/spaces/api"
import { spaceOf, startSpace, within } from "@/spaces/model"
import type { AppState } from "@/store"

type Picked = Pick<AppState, "space" | "spaces">

/** The space `session` works in, as its status tells it, else its row. Null while nobody decided it. */
export function sessionSpace({ statuses }: Pick<AppState, "statuses">, { id, space }: Pick<ListedSession, "id" | "space">): SpaceId | null {
  const told = Object.hasOwn(statuses, id) ? statuses[id]!.space : space
  return told === undefined ? GENERAL : told
}

/** The picked space and the spaces in it, or null while none is picked. */
export function pickedSpaces({ space, spaces }: Picked): ReadonlySet<SpaceId> | null {
  return space === null ? null : spaces === null ? new Set([space]) : within(spaces, space)
}

/** Whether the picked space, or one in it, holds `session`, as is so of every session while none is picked. */
export function inPickedSpace(state: Picked & Pick<AppState, "statuses">, session: Pick<ListedSession, "id" | "space">): boolean {
  const picked = pickedSpaces(state)
  const space = sessionSpace(state, session)
  return picked === null || (space !== null && picked.has(space))
}

/** Whether `project` belongs to the picked space or one in it, or is shared with one of them, as is so of every project
 * while none is picked. */
export function projectInPickedSpace(state: Picked, { spaces = [GENERAL] }: Project): boolean {
  const picked = pickedSpaces(state)
  return picked === null || spaces.some((space) => picked.has(space))
}

/** The space a new chat in `cwd` on `node` asks for, which is the picked one where the project of that folder may be
 * used there or where the folder has no project. Null leaves the space to the server, as it does while the projects are
 * not listed. */
export function askedSpace({ space, projectTree, nodeProjects }: Pick<AppState, "space" | "projectTree" | "nodeProjects">, node: NodeId, cwd: string): SpaceId | null {
  const projects = node === SELF_NODE ? projectTree : nodeProjects[node]
  if (!projects) return null
  const project = checkoutAt(cwd, projects)?.project
  return startSpace(space, project?.spaces === undefined ? null : project)
}

/** The name of the picked space, or null while none is picked or the spaces are not read yet. */
export function pickedName({ space, spaces }: Picked): string | null {
  return (space !== null && spaces !== null && spaceOf(spaces, space)?.name) || null
}
