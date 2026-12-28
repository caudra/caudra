import { useRouter } from "@tanstack/react-router"

import { usePhoneLayout } from "#web/hooks/use-mobile"
import { fleetSearch } from "#web/lib/layout"
import { openList, OVERVIEW, pageAddress, pageNamed, spaceAddress } from "#web/spaces/space-pages"
import type { ListedSession } from "@/sessions/api"
import { ALL_SPACES, GENERAL, type SpaceId, type SpacesView, type SpaceView } from "@/spaces/api"
import { ancestors, divided } from "@/spaces/model"
import { sessionSpace } from "@/spaces/scope"
import { spaceLabel } from "@/spaces/text"
import { useApp, type AppState } from "@/store"

export const EVERY_SPACE = "All spaces"
const STEP = " / "

/** Where a space is in the tree: "Acme / Work". */
export const pathText = (view: SpacesView, space: SpaceView): string =>
  [...ancestors(view, space.id).filter(({ id }) => id !== ALL_SPACES), space].map(({ name }) => name).join(STEP)

/** What a row calls the space `id`, or null for no space and while there is only General. */
export const placeText = (view: SpacesView | null, id: SpaceId | null): string | null => (view !== null && id !== null && divided(view) ? (spaceLabel(view, id) ?? null) : null)

/** What a row calls the space of `session`, as {@link placeText} has it. */
export function usePlaceText(session: Pick<ListedSession, "id" | "space">): string | null {
  const view = useApp((state) => state.spaces)
  const space = useApp((state) => sessionSpace(state, session))
  return placeText(view, space)
}

/** What a row calls the home of the app `name`, as {@link placeText} has it, or null until it is read what the spaces hold.
 * An app that is not in there is new, and so in General. */
export const appPlace = ({ spaces, spaceItems }: Pick<AppState, "spaces" | "spaceItems">, name: string): string | null =>
  placeText(spaces, spaceItems && (spaceItems.items.find(({ kind, item }) => kind === "app" && item === name)?.home ?? GENERAL))

/** Every space but All spaces, each before the ones in it. */
export function treeOrder(view: SpacesView, parent: SpaceId = ALL_SPACES): SpaceView[] {
  return view.spaces.filter((space) => space.parent === parent).flatMap((space) => [space, ...treeOrder(view, space.id)])
}

/** Keeps the docs open beside the page as another space shows. On a phone they would cover it. */
function useKeptDocs(): (shown: Record<string, unknown>) => Record<string, unknown> {
  const phone = usePhoneLayout()
  return (shown) => (phone ? {} : { ...fleetSearch(shown) })
}

/** Shows `space`, or every space for null: in the lists of the sidebar and on the page that is open. An open chat stays. */
export function useSwitchSpace(): (space: SpaceId | null) => void {
  const router = useRouter()
  const pickSpace = useApp((state) => state.pickSpace)
  const keptDocs = useKeptDocs()
  return (space) => {
    pickSpace(space)
    const { pathname, search } = router.latestLocation
    const at = spaceAddress(pathname)
    if (at?.page) void router.navigate({ to: pageAddress(at.page, space), search: { ...keptDocs({ ...search }), ...openList(at, search) } })
  }
}

export function useOpenOverview(): () => void {
  const router = useRouter()
  return () => void router.navigate({ to: OVERVIEW })
}

/** Opens the limits of `space`, the page a space starts with. With `replace` Back does not lead to the page left for it. */
export function useOpenSpace(): (space: SpaceId, replace?: boolean) => void {
  const router = useRouter()
  const search = useKeptDocs()
  return (space, replace = false) => void router.navigate({ to: pageAddress(pageNamed("limits"), space), search, replace })
}
