import { useRouter } from "@tanstack/react-router"

import { usePhoneLayout } from "#web/hooks/use-mobile"
import { fleetSearch } from "#web/lib/layout"
import { openList, OVERVIEW, pageAddress, pageNamed, spaceAddress } from "#web/spaces/space-pages"
import { ALL_SPACES, type SpaceId, type SpacesView, type SpaceView } from "@/spaces/api"
import { ancestors, divided } from "@/spaces/model"
import { spaceLabel } from "@/spaces/text"
import { useApp } from "@/store"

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
