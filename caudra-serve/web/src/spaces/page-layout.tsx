import { useEffect } from "react"
import { Outlet, useRouter, useRouterState } from "@tanstack/react-router"
import { cn } from "cn"

import { AppMenu, DrawerToggle } from "#web/components/shell"
import { useSidebar } from "#web/components/ui/sidebar"
import { nextSearch, spacesSearch } from "#web/spaces/search"
import { useSpaceAddress } from "#web/spaces/space-pages"
import { SpaceSwitcher } from "#web/spaces/switcher"
import { UndoDialog } from "#web/spaces/undo-dialog"
import { useApp } from "@/store"

/** A page of a space in the place of the chat, with the sidebar beside it. A page that lists things picks the space its
 * address names, so the sidebar follows a link. */
export function SpacePageLayout() {
  const router = useRouter()
  const { isMobile, setOpenMobile } = useSidebar()
  const pathname = useRouterState({ select: (state) => state.location.pathname })
  const undo = useRouterState({ select: (state) => spacesSearch(state.location.search).undo })
  const wide = useRouterState({ select: (state) => state.matches.some((match) => match.staticData.wide === true) })
  const address = useSpaceAddress()
  const pickSpace = useApp((state) => state.pickSpace)
  const known = useApp((state) => state.spaces !== null)
  const shows = address?.page && address.list ? address.space : undefined
  useEffect(() => { if (shows !== undefined) pickSpace(shows) }, [shows, pickSpace])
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
        <div className={cn("mx-auto flex flex-col gap-4 p-4 pb-8", wide ? "max-w-6xl" : "max-w-3xl")}><Outlet /></div>
      </div>
      {undo !== undefined && known && <UndoDialog key={undo} change={undo} close={closeUndo} />}
    </div>
  )
}
