import { lazy, Suspense, useContext, useEffect, useRef, type ReactNode } from "react"
import { Link, Outlet, useRouterState } from "@tanstack/react-router"
import { cn } from "cn"
import { ArrowLeftIcon, LayersIcon, SearchIcon, XIcon } from "lucide-react"
import { useDefaultLayout } from "react-resizable-panels"

import { FLEET_PAGES, HUB, isSpacePage, MANAGE, SettingsNavigation, shownFleetPages, THIS_BROWSER, WORKSPACE } from "#web/fleet/navigation"
import { hubName, sessionHostsOn, useApp } from "@/store"
import { Region } from "#web/components/region"
import { Button } from "#web/components/ui/button"
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "#web/components/ui/resizable"
import { Sheet, SheetContent, SheetTitle } from "#web/components/ui/sheet"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { HelpButton, type HelpTopic } from "#web/docs/help-button"
import { DocsLinks } from "#web/docs/links"
import { useDocsNavigation } from "#web/docs/navigation"
import { AttentionMark } from "#web/attention/context"
import { OverviewButton } from "#web/attention/sidebar"
import { MachineMark } from "#web/nodes/machine-mark"
import { SELF_NODE } from "@/lib/node"
import { useAddress, useCloseFleetDocs, useFleetDocs, useLeaveFleet, useSpacePageShown } from "#web/router"
import { OVERVIEW, useSpaceAddress } from "#web/spaces/space-pages"
import { EVERY_SPACE, pathText } from "#web/spaces/switch"
import type { SpaceId } from "@/spaces/api"
import { divided, spaceOf } from "@/spaces/model"

const DocsPanel = lazy(() => import("#web/docs/panel"))

export { FLEET_PAGES, WORKSPACE, type FleetAddress } from "#web/fleet/navigation"
export const SERVER_PAGES = "Server"
export const DOCS = "Docs"
export const CLOSE_DOCS = "Close docs"
const CLOSE_PAGE = "Close page"
const BACK_TO_CHAT = "Back to the chat"
const PAGE_ONLY = ["manage"]
const WITH_DOCS = [...PAGE_ONLY, "docs"]
const pageAt = (pathname: string) => FLEET_PAGES.find(({ to }) => pathname === to || pathname.startsWith(`${to}/`))
const PAGE_LINK =
  "flex min-h-9 shrink-0 items-center gap-2 rounded-md px-2.5 text-sm text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11 aria-[current=page]:bg-accent aria-[current=page]:font-medium aria-[current=page]:text-foreground"

/** The Docs panel beside a server page, over the page on a phone. Its links stay in the panel. */
function FleetDocs() {
  const close = useCloseFleetDocs()
  const { open } = useDocsNavigation()
  const address = useAddress()
  return (
    <DocsLinks.Provider value={open}>
      <aside aria-label={DOCS} className="flex min-h-0 flex-1 flex-col bg-background" data-testid="fleet-docs">
        <div className="flex min-h-11 shrink-0 items-center border-b pl-3">
          <h2 className="flex-1 text-sm font-medium">{DOCS}</h2>
          <Button variant="ghost" size="icon-sm" className="m-1 pointer-coarse:size-11" aria-label={CLOSE_DOCS} onClick={close}>
            <XIcon />
          </Button>
        </div>
        <Region part="This panel" resetKey={address}>
          <Suspense fallback={<p className="p-6 text-sm text-muted-foreground">Loading docs…</p>}>
            <DocsPanel />
          </Suspense>
        </Region>
      </aside>
    </DocsLinks.Provider>
  )
}

/** The server's pages, the nodes and the hub's own, in place of the workspace, which waits behind them as it was. A help
 * button opens the Docs panel beside the page, which keeps whatever it holds. */
export function FleetLayout() {
  const show = useContext(SettingsNavigation)!
  const leave = useLeaveFleet()
  const hub = useApp(hubName)
  const pages = shownFleetPages(useApp(sessionHostsOn)).filter((page) => !isSpacePage(page))
  const pathname = useRouterState({ select: (state) => state.location.pathname })
  const current = pageAt(pathname)
  const owner = current?.group === THIS_BROWSER ? THIS_BROWSER : `${HUB}: ${hub}`
  const nav = useRef<HTMLElement>(null)
  useEffect(() => {
    nav.current?.querySelector('[aria-current="page"]')?.scrollIntoView({ block: "nearest", inline: "nearest" })
  }, [pathname])
  const docs = useFleetDocs()
  const closeDocs = useCloseFleetDocs()
  const overlay = usePhoneLayout()
  const returnFocus = useFocusReturn(docs && overlay)
  const split = docs && !overlay
  const layout = useDefaultLayout({ id: "caudra-manage-docs", panelIds: split ? WITH_DOCS : PAGE_ONLY, onlySaveAfterUserInteractions: true })
  const wide = useRouterState({ select: (state) => state.matches.some((match) => match.staticData.wide === true) })
  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="fleet">
      <header className="flex min-h-11 shrink-0 items-center gap-1 border-b px-2">
        <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" onClick={leave} data-testid="leave-fleet">
          <ArrowLeftIcon />
          {WORKSPACE}
        </Button>
        <span className="flex min-w-0 flex-1 items-center gap-1.5 px-2 text-sm text-muted-foreground" title={owner}>
          {current?.group !== THIS_BROWSER && <MachineMark node={SELF_NODE} />}
          <span className="truncate">{owner}</span>
        </span>
        <OverviewButton />
        <Button size="sm" variant="ghost" onClick={() => show("manage")} className="pointer-coarse:min-h-11">
          <SearchIcon />{MANAGE}<AttentionMark path="manage" compact />
        </Button>
        <HelpButton topic="server-pages" label={SERVER_PAGES} className="pointer-coarse:size-11" />
      </header>
      <div className="flex min-h-0 flex-1 max-md:flex-col">
        <nav ref={nav} aria-label={SERVER_PAGES} className="flex shrink-0 gap-1 overflow-auto p-2 max-md:border-b md:w-52 md:flex-col md:border-r">
          {pages.map(({ id, to, label, icon: Icon, group }, index) => (
            <div key={id} className="contents">
              {group !== pages[index - 1]?.group && <h2 className="px-2.5 pt-2 text-xs font-medium text-muted-foreground max-md:hidden">{group} <AttentionMark path={`group:${group}`} compact /></h2>}
              <Link to={to} className={PAGE_LINK} data-testid={`fleet-page-${id}`}>
                <Icon aria-hidden className="size-4 shrink-0" />
                {label}<AttentionMark path={id} />
              </Link>
            </div>
          ))}
        </nav>
        <ResizablePanelGroup orientation="horizontal" className="min-h-0 min-w-0 flex-1" defaultLayout={layout.defaultLayout} onLayoutChanged={layout.onLayoutChanged}>
          <ResizablePanel id="manage" minSize={split ? "24rem" : 0} className="flex min-h-0 flex-col">
            <main className="min-h-0 min-w-0 flex-1 overflow-y-auto">
              <div className={cn("mx-auto flex flex-col gap-4 p-4 pb-[calc(1rem+env(safe-area-inset-bottom))]", wide ? "max-w-6xl" : "max-w-3xl")}>
                <Outlet />
              </div>
            </main>
          </ResizablePanel>
          {split && <>
            <ResizableHandle withHandle aria-label="Resize docs" className="hover:bg-ring focus-visible:bg-ring" />
            <ResizablePanel id="docs" defaultSize="36%" minSize="18rem" className="flex min-h-0 flex-col">
              <FleetDocs />
            </ResizablePanel>
          </>}
        </ResizablePanelGroup>
        {docs && overlay && (
          <Sheet open onOpenChange={open => { if (!open) closeDocs() }}>
            <SheetContent showCloseButton={false} aria-describedby={undefined} onCloseAutoFocus={returnFocus} className="gap-0 pt-[env(safe-area-inset-top)] data-[side=right]:w-full data-[side=right]:sm:max-w-none">
              <SheetTitle className="sr-only">{DOCS}</SheetTitle>
              <FleetDocs />
            </SheetContent>
          </Sheet>
        )}
      </div>
    </div>
  )
}

/** Which space a page of the sidebar shows, as its switcher can be folded away, null for every space. A phone has the
 * switcher above the page. */
function ShownSpace({ space }: { space: SpaceId | null }) {
  const name = useApp(({ spaces }) => {
    if (spaces === null || !divided(spaces)) return null
    if (space === null) return EVERY_SPACE
    const shown = spaceOf(spaces, space)
    return shown ? pathText(spaces, shown) : null
  })
  return name && <span className="min-w-0 truncate text-sm text-muted-foreground max-md:hidden" data-testid="shown-space">{name}</span>
}

/** Leads from a page of a space back to the chat behind it. On a phone the bar at the bottom does. */
function ClosePage() {
  const leave = useLeaveFleet()
  return (
    <Tooltip>
      <TooltipTrigger asChild><Button variant="ghost" size="icon-sm" className="max-md:hidden pointer-coarse:size-11" aria-label={CLOSE_PAGE} onClick={leave} data-testid="close-page"><XIcon /></Button></TooltipTrigger>
      <TooltipContent>{BACK_TO_CHAT}</TooltipContent>
    </Tooltip>
  )
}

/** A server page's title with its help, one line on what it holds, and any actions on the whole page.
 * The keyboard lands on the title when the page appears and at each address it goes on showing. */
export function PageHeader({ title, topic, description, actions }: { title: ReactNode; topic?: HelpTopic; description?: ReactNode; actions?: ReactNode }) {
  const pathname = useRouterState({ select: (state) => state.location.pathname })
  const heading = useRef<HTMLHeadingElement>(null)
  const spacePage = useSpacePageShown()
  const address = useSpaceAddress()
  const Icon = pathname === OVERVIEW ? LayersIcon : (address?.page ?? pageAt(pathname))?.icon
  useEffect(() => {
    heading.current?.focus({ preventScroll: true })
  }, [pathname])
  return (
    <header className="flex flex-col gap-1">
      <div className="flex flex-wrap items-center gap-1">
        {Icon && <Icon aria-hidden className="mr-1 size-5 shrink-0 text-muted-foreground" />}
        <h1 ref={heading} tabIndex={-1} className="min-w-0 text-lg font-semibold wrap-anywhere outline-none">{title}</h1>
        {topic && typeof title === "string" && <HelpButton topic={topic} label={title} />}
        {spacePage && address?.page && address.list && <ShownSpace space={address.space} />}
        {(actions || spacePage) && <div className="ml-auto flex min-w-0 max-w-full flex-wrap items-center gap-2">{actions}{spacePage && <ClosePage />}</div>}
      </div>
      {description && <p className="text-sm text-muted-foreground">{description}</p>}
    </header>
  )
}
