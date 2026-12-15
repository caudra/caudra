import { lazy, Suspense, useEffect, useRef, type ReactNode } from "react"
import { Link, Outlet, useRouterState } from "@tanstack/react-router"
import { cn } from "cn"
import { ArrowLeftIcon, BellIcon, BlocksIcon, BrainIcon, ChartColumnIcon, FolderGitIcon, KeyRoundIcon, LibraryBigIcon, MessagesSquareIcon, MonitorIcon, MonitorSmartphoneIcon, NetworkIcon, PlugIcon, RadioTowerIcon, ServerCogIcon, VariableIcon, XIcon, type LucideIcon } from "lucide-react"

import { NOTIFICATIONS } from "#web/components/settings-menu"
import { Button } from "#web/components/ui/button"
import { HelpButton, type HelpTopic } from "#web/docs/help-button"
import { DocsLinks } from "#web/docs/links"
import { useDocsNavigation } from "#web/docs/navigation"
import { ENV_TITLE } from "@/env/text"
import { PROJECTS_TITLE } from "@/hub-projects/text"
import { LIBRARY_TITLE } from "@/library/text"
import { MCP_SERVERS } from "@/mcp-servers/text"
import { MEMORY_TITLE } from "@/memory/text"
import { CONNECT_INTERFACE } from "@/lib/pair-interface"
import { PROVIDERS } from "@/providers/text"
import { MESSAGING } from "#web/messaging/search"
import { COMPUTERS_TITLE } from "@/computers/text"
import { useCloseFleetDocs, useFleetDocs, useLeaveFleet } from "#web/router"

const DocsPanel = lazy(() => import("#web/docs/panel"))

export const WORKSPACE = "Workspace"
export const SERVER_PAGES = "Server"
export const DOCS = "Docs"
export const CLOSE_DOCS = "Close docs"
export type FleetAddress = "/nodes" | "/usage" | "/hub/messaging" | "/hub/providers" | "/hub/mcp" | "/hub/env" | "/hub/library" | "/hub/memory" | "/hub/projects" | "/hub/devices" | "/hub/integrations" | "/hub/apps" | "/hub/computers" | "/hub/connect" | "/hub/push"
export const FLEET_PAGES: { id: string; to: FleetAddress; label: string; icon: LucideIcon }[] = [
  { id: "nodes", to: "/nodes", label: "Nodes", icon: NetworkIcon },
  { id: "usage", to: "/usage", label: "Usage", icon: ChartColumnIcon },
  { id: "messaging", to: "/hub/messaging", label: MESSAGING, icon: MessagesSquareIcon },
  { id: "providers", to: "/hub/providers", label: PROVIDERS, icon: KeyRoundIcon },
  { id: "mcp", to: "/hub/mcp", label: MCP_SERVERS, icon: ServerCogIcon },
  { id: "env", to: "/hub/env", label: ENV_TITLE, icon: VariableIcon },
  { id: "library", to: "/hub/library", label: LIBRARY_TITLE, icon: LibraryBigIcon },
  { id: "memory", to: "/hub/memory", label: MEMORY_TITLE, icon: BrainIcon },
  { id: "projects", to: "/hub/projects", label: PROJECTS_TITLE, icon: FolderGitIcon },
  { id: "devices", to: "/hub/devices", label: "Devices", icon: MonitorSmartphoneIcon },
  { id: "integrations", to: "/hub/integrations", label: "Integrations", icon: PlugIcon },
  { id: "apps", to: "/hub/apps", label: "Apps", icon: BlocksIcon },
  { id: "computers", to: "/hub/computers", label: COMPUTERS_TITLE, icon: MonitorIcon },
  { id: "connect", to: "/hub/connect", label: CONNECT_INTERFACE, icon: RadioTowerIcon },
  { id: "push", to: "/hub/push", label: NOTIFICATIONS, icon: BellIcon },
]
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
  const leave = useLeaveFleet()
  const docs = useFleetDocs()
  const wide = useRouterState({ select: (state) => state.matches.some((match) => match.staticData.wide === true) })
  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="fleet">
      <header className="flex min-h-11 shrink-0 items-center gap-1 border-b px-2">
        <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" onClick={leave} data-testid="leave-fleet">
          <ArrowLeftIcon />
          {WORKSPACE}
        </Button>
        <HelpButton topic="server-pages" label={SERVER_PAGES} className="ml-auto pointer-coarse:size-11" />
      </header>
      <div className="flex min-h-0 flex-1 max-sm:flex-col">
        <nav aria-label={SERVER_PAGES} className="flex shrink-0 gap-1 overflow-x-auto p-2 max-sm:border-b sm:w-52 sm:flex-col sm:border-r">
          {FLEET_PAGES.map(({ id, to, label, icon: Icon }) => (
            <Link key={id} to={to} className={PAGE_LINK} data-testid={`fleet-page-${id}`}>
              <Icon aria-hidden className="size-4" />
              {label}
            </Link>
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
        <h1 ref={heading} tabIndex={-1} className="text-lg font-semibold outline-none">{title}</h1>
        {topic && typeof title === "string" && <HelpButton topic={topic} label={title} />}
        {actions && <div className="ml-auto flex items-center gap-2">{actions}</div>}
      </div>
      {description && <p className="text-sm text-muted-foreground">{description}</p>}
    </header>
  )
}
