import { lazy, Suspense, useContext, useEffect, useRef, type ReactNode } from "react"
import { Link, Outlet, useRouterState } from "@tanstack/react-router"
import { cn } from "cn"
import { ArrowLeftIcon, SearchIcon, XIcon } from "lucide-react"

import { FLEET_PAGES, HUB, MANAGE, SettingsNavigation, THIS_BROWSER, WORKSPACE } from "#web/fleet/navigation"
import { hubName, useApp } from "@/store"
import { Button } from "#web/components/ui/button"
import { HelpButton, type HelpTopic } from "#web/docs/help-button"
import { DocsLinks } from "#web/docs/links"
import { useDocsNavigation } from "#web/docs/navigation"
import { useCloseFleetDocs, useFleetDocs, useLeaveFleet } from "#web/router"

const DocsPanel = lazy(() => import("#web/docs/panel"))

export { FLEET_PAGES, WORKSPACE, type FleetAddress } from "#web/fleet/navigation"
export const SERVER_PAGES = "Server"
export const DOCS = "Docs"
export const CLOSE_DOCS = "Close docs"
const PAGE_LINK =
  "flex min-h-9 shrink-0 items-center gap-2 rounded-md px-2.5 text-sm text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11 aria-[current=page]:bg-accent aria-[current=page]:font-medium aria-[current=page]:text-foreground"

/** The Docs panel beside a server page, over the page on a phone. Its links stay in the panel. */
function FleetDocs() {
  const close = useCloseFleetDocs()
  const { open } = useDocsNavigation()
  return (
    <DocsLinks.Provider value={open}>
      <aside aria-label={DOCS} className="flex min-h-0 flex-col border-l bg-background max-sm:fixed max-sm:inset-0 max-sm:z-40 max-sm:pt-[env(safe-area-inset-top)] sm:w-[min(28rem,40vw)] sm:shrink-0" data-testid="fleet-docs">
        <div className="flex min-h-11 shrink-0 items-center border-b pl-3">
          <h2 className="flex-1 text-sm font-medium">{DOCS}</h2>
          <Button variant="ghost" size="icon-sm" className="m-1 pointer-coarse:size-11" aria-label={CLOSE_DOCS} onClick={close}>
            <XIcon />
          </Button>
        </div>
        <Suspense fallback={<p className="p-6 text-sm text-muted-foreground">Loading docs…</p>}>
          <DocsPanel />
        </Suspense>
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
  const pathname = useRouterState({ select: (state) => state.location.pathname })
  const current = FLEET_PAGES.find(({ to }) => pathname === to || pathname.startsWith(`${to}/`))
  const owner = current?.group === THIS_BROWSER ? THIS_BROWSER : `${HUB}: ${hub}`
  const nav = useRef<HTMLElement>(null)
  useEffect(() => {
    nav.current?.querySelector('[aria-current="page"]')?.scrollIntoView({ block: "nearest", inline: "nearest" })
  }, [pathname])
  const docs = useFleetDocs()
  const wide = useRouterState({ select: (state) => state.matches.some((match) => match.staticData.wide === true) })
  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="fleet">
      <header className="flex min-h-11 shrink-0 items-center gap-1 border-b px-2">
        <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" onClick={leave} data-testid="leave-fleet">
          <ArrowLeftIcon />
          {WORKSPACE}
        </Button>
        <span className="min-w-0 flex-1 truncate px-2 text-sm text-muted-foreground" title={owner}>{owner}</span>
        <Button size="sm" variant="ghost" onClick={() => show("manage")} className="pointer-coarse:min-h-11">
          <SearchIcon />{MANAGE}
        </Button>
        <HelpButton topic="server-pages" label={SERVER_PAGES} className="pointer-coarse:size-11" />
      </header>
      <div className="flex min-h-0 flex-1 max-md:flex-col">
        <nav ref={nav} aria-label={SERVER_PAGES} className="flex shrink-0 gap-1 overflow-auto p-2 max-md:border-b md:w-52 md:flex-col md:border-r">
          {FLEET_PAGES.map(({ id, to, label, icon: Icon, group }, index) => (
            <div key={id} className="contents">
              {group !== FLEET_PAGES[index - 1]?.group && <h2 className="px-2.5 pt-2 text-xs font-medium text-muted-foreground max-md:hidden">{group}</h2>}
              <Link to={to} className={PAGE_LINK} data-testid={`fleet-page-${id}`}>
                <Icon aria-hidden className="size-4" />
                {label}
              </Link>
            </div>
          ))}
        </nav>
        <main className="min-h-0 min-w-0 flex-1 overflow-y-auto">
          <div className={cn("mx-auto flex flex-col gap-4 p-4 pb-[calc(1rem+env(safe-area-inset-bottom))]", wide ? "max-w-6xl" : "max-w-3xl")}>
            <Outlet />
          </div>
        </main>
        {docs && <FleetDocs />}
      </div>
    </div>
  )
}

/** A server page's title with its help, one line on what it holds, and any actions on the whole page.
 * The keyboard lands on the title when the page appears and at each address it goes on showing. */
export function PageHeader({ title, topic, description, actions }: { title: ReactNode; topic?: HelpTopic; description?: ReactNode; actions?: ReactNode }) {
  const pathname = useRouterState({ select: (state) => state.location.pathname })
  const heading = useRef<HTMLHeadingElement>(null)
  useEffect(() => {
    heading.current?.focus({ preventScroll: true })
  }, [pathname])
  return (
    <header className="flex flex-col gap-1">
      <div className="flex flex-wrap items-center gap-1">
        <h1 ref={heading} tabIndex={-1} className="min-w-0 text-lg font-semibold wrap-anywhere outline-none">{title}</h1>
        {topic && typeof title === "string" && <HelpButton topic={topic} label={title} />}
        {actions && <div className="ml-auto flex min-w-0 max-w-full flex-wrap items-center gap-2">{actions}</div>}
      </div>
      {description && <p className="text-sm text-muted-foreground">{description}</p>}
    </header>
  )
}
