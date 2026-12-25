import { nodeOf } from "@/lib/node"
import { placeLabel } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import { GENERAL, type SpaceId, type SpacesView } from "@/spaces/api"
import { divided, spaceOf } from "@/spaces/model"
import { sessionSpace } from "@/spaces/scope"
import { placeInSpace } from "@/spaces/text"
import { projectsOf, type AppState } from "@/store"

const ITS_SPACE = "its space"
const SPACE_BEFORE_NAME = /\b(spc_\w+)\//g

/** Where `session` works, as {@link placeLabel} names it, after the name of its space. */
export function sessionPlace(state: AppState, session: ListedSession): string {
  return placeInSpace(state.spaces, sessionSpace(state, session), placeLabel(session.cwd, projectsOf(state, nodeOf(session)) ?? []))
}

/** How a label names the space whose sessions share what the session `id` keeps for them all, or null while every session
 * shares it, or none does as nobody put `id` in a space. */
export function sharingSpace({ spaces, statuses, known }: Pick<AppState, "spaces" | "statuses" | "known">, id: string): string | null {
  const session = statuses[id] ?? known[id]
  if (spaces === null || !divided(spaces) || session?.space === null) return null
  return (session && spaceOf(spaces, session.space ?? GENERAL)?.name) ?? ITS_SPACE
}

/** `text` with the space of each scoped name in it by its name, as {@link placeInSpace} puts it. */
export function readNames(spaces: SpacesView | null, text: string): string {
  return text.replace(SPACE_BEFORE_NAME, (_, space: SpaceId) => placeInSpace(spaces, space, ""))
}
