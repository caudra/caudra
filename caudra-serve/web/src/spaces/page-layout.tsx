import { useContext, useEffect, useState } from "react"
import { Outlet, useRouter, useRouterState } from "@tanstack/react-router"
import { cn } from "cn"

import { AppMenu, DrawerToggle } from "#web/components/shell"
import { useSidebar } from "#web/components/ui/sidebar"
import { PageHeader } from "#web/fleet/layout"
import { AskToDelete, DeleteSpaceDialog } from "#web/spaces/delete-space-dialog"
import { nextSearch, spacesSearch } from "#web/spaces/search"
import { usePageSpace, useSpaceAddress } from "#web/spaces/space-pages"
import { UnknownSpace } from "#web/spaces/space-shown"
import { useOpenSpace, useSwitchSpace } from "#web/spaces/switch"
import { SpaceSwitcher } from "#web/spaces/switcher"
import { UndoDialog } from "#web/spaces/undo-dialog"
import type { SpaceView } from "@/spaces/api"
import { spaceOf } from "@/spaces/model"
import { StoreContext, useApp } from "@/store"

/** A page of a space in the place of the chat, with the sidebar beside it. A page that lists things picks the space its
 * address names, so the sidebar follows a link. While that space is not known, this says so in place of the page. */
export function SpacePageLayout() {
  const router = useRouter()
  const store = useContext(StoreContext)!
  const { isMobile, setOpenMobile } = useSidebar()
  const pathname = useRouterState({ select: (state) => state.location.pathname })
  const undo = useRouterState({ select: (state) => spacesSearch(state.location.search).undo })
  const wide = useRouterState({ select: (state) => state.matches.some((match) => match.staticData.wide === true) })
  const address = useSpaceAddress()
  const pickSpace = useApp((state) => state.pickSpace)
  const switchTo = useSwitchSpace()
  const openSpace = useOpenSpace()
  const view = useApp((state) => state.spaces)
  const [deleting, setDeleting] = useState<SpaceView | null>(null)
  const space = address?.space ?? null
  // A space that is being deleted here can be gone before the answer says where its things went.
  const known = space === null || deleting !== null || (view !== null && spaceOf(view, space) !== undefined)
  const follows = known && address !== null && address.page !== null && address.list
  const shown = usePageSpace()?.id ?? null
  useEffect(() => { if (follows) pickSpace(shown) }, [follows, shown, pickSpace])
  // Picking a project outside the picked space lets go of the space, and so does the page.
  useEffect(() => (follows ? store.subscribe(({ group, space }, before) => {
    if (group !== null && group !== before.group && space !== before.space) switchTo(space)
  }) : undefined), [follows, store, switchTo])
  useEffect(() => setOpenMobile(false), [pathname, setOpenMobile])
  const closeUndo = () => void router.navigate({ to: ".", search: (previous: Record<string, unknown>) => nextSearch(previous, { undo: undefined }), replace: true })
  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col" data-testid="space-page">
      {isMobile && (
        <div className="flex min-h-11 shrink-0 items-center border-b pl-1">
          <DrawerToggle />
          <div className="flex min-w-0 flex-1"><SpaceSwitcher look="page" /></div>
          <AppMenu />
        </div>
      )}
      <div className="min-h-0 flex-1 overflow-y-auto" data-testid="space-page-scroller">
        <div tabIndex={-1} className={cn("mx-auto flex flex-col gap-4 p-4 pb-8 outline-none", wide ? "max-w-6xl" : "max-w-3xl")}>
          {known ? <AskToDelete.Provider value={setDeleting}><Outlet /></AskToDelete.Provider> : (
            <>
              <PageHeader title={address?.page?.label} />
              <UnknownSpace key={space} />
            </>
          )}
        </div>
      </div>
      {view && undo !== undefined && <UndoDialog key={undo} change={undo} close={closeUndo} />}
      {view && deleting && (
        <DeleteSpaceDialog
          view={view}
          space={spaceOf(view, deleting.id) ?? deleting}
          close={() => setDeleting(null)}
          deleted={(into) => {
            setDeleting(null)
            openSpace(into, true)
          }}
        />
      )}
    </div>
  )
}
