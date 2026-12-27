import { useRouter } from "@tanstack/react-router"

import { ALL_SPACES, type SpaceId, type SpacesView, type SpaceView } from "@/spaces/api"
import { ancestors, divided } from "@/spaces/model"
import { spaceLabel } from "@/spaces/text"
import { useApp } from "@/store"
import { openList, OVERVIEW, pageAddress, pageNamed, spaceAddress } from "#web/spaces/space-pages"

export const EVERY_SPACE = "All spaces"
const STEP = " / "

/** Where a space is in the tree: "Acme / Work". */
export const pathText = (view: SpacesView, space: SpaceView): string =>
  [...ancestors(view, space.id).filter(({ id }) => id !== ALL_SPACES), space].map(({ name }) => name).join(STEP)

/** What a row calls the space `id`, or null while there is only General. */
export const placeText = (view: SpacesView | null, id: SpaceId): string | null => (view !== null && divided(view) ? (spaceLabel(view, id) ?? null) : null)

/** Every space but All spaces, each before the ones in it. */
export function treeOrder(view: SpacesView, parent: SpaceId = ALL_SPACES): SpaceView[] {
  return view.spaces.filter((space) => space.parent === parent).flatMap((space) => [space, ...treeOrder(view, space.id)])
}

/** Shows `space`, or every space for null: in the lists of the sidebar and on the page that is open. An open chat stays. */
export function useSwitchSpace(): (space: SpaceId | null) => void {
  const router = useRouter()
  const pickSpace = useApp((state) => state.pickSpace)
  return (space) => {
    pickSpace(space)
    const at = spaceAddress(router.latestLocation.pathname)
    if (at?.page) void router.navigate({ to: pageAddress(at.page, space), search: openList(at, router.latestLocation.search) })
  }
}

export function useOpenOverview(): () => void {
  const router = useRouter()
  return () => void router.navigate({ to: OVERVIEW })
}

/** Opens the limits of `space`, the page a space starts with. */
export function useOpenSpace(): (space: SpaceId) => void {
  const router = useRouter()
  return (space) => void router.navigate({ to: pageAddress(pageNamed("limits"), space) })
}
