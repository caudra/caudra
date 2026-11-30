import type { ReactNode } from "react"
import { Link, Outlet } from "@tanstack/react-router"
import { ArrowLeftIcon, MonitorSmartphoneIcon, NetworkIcon, PlugIcon, RadioTowerIcon, type LucideIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { HelpButton, type HelpTopic } from "#web/docs/help-button"
import { CONNECT_INTERFACE } from "@/lib/pair-interface"
import { useLeaveFleet } from "#web/router"

export const WORKSPACE = "Workspace"
export const SERVER_PAGES = "Server"
const PAGES: { id: string; to: "/nodes" | "/hub/devices" | "/hub/integrations" | "/hub/connect"; label: string; icon: LucideIcon }[] = [
  { id: "nodes", to: "/nodes", label: "Nodes", icon: NetworkIcon },
  { id: "devices", to: "/hub/devices", label: "Devices", icon: MonitorSmartphoneIcon },
  { id: "integrations", to: "/hub/integrations", label: "Integrations", icon: PlugIcon },
  { id: "connect", to: "/hub/connect", label: CONNECT_INTERFACE, icon: RadioTowerIcon },
]
const PAGE_LINK =
  "flex min-h-9 shrink-0 items-center gap-2 rounded-md px-2.5 text-sm text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11 aria-[current=page]:bg-accent aria-[current=page]:font-medium aria-[current=page]:text-foreground"

/** The server's pages, the nodes and the hub's own, in place of the workspace, which waits behind them as it was. */
export function FleetLayout() {
  const leave = useLeaveFleet()
  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="fleet">
      <header className="flex min-h-11 shrink-0 items-center border-b px-2">
        <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" onClick={leave} data-testid="leave-fleet">
          <ArrowLeftIcon />
          {WORKSPACE}
        </Button>
      </header>
      <div className="flex min-h-0 flex-1 max-sm:flex-col">
        <nav aria-label={SERVER_PAGES} className="flex shrink-0 gap-1 overflow-x-auto p-2 max-sm:border-b sm:w-52 sm:flex-col sm:border-r">
          {PAGES.map(({ id, to, label, icon: Icon }) => (
            <Link key={id} to={to} className={PAGE_LINK} data-testid={`fleet-page-${id}`}>
              <Icon aria-hidden className="size-4" />
              {label}
            </Link>
          ))}
        </nav>
        <main className="min-h-0 min-w-0 flex-1 overflow-y-auto">
          <div className="mx-auto flex max-w-3xl flex-col gap-4 p-4 pb-[calc(1rem+env(safe-area-inset-bottom))]">
            <Outlet />
          </div>
        </main>
      </div>
    </div>
  )
}

/** A server page's title with its help, one line on what it holds, and any actions on the whole page. */
export function PageHeader({ title, topic, description, actions }: { title: ReactNode; topic?: HelpTopic; description?: ReactNode; actions?: ReactNode }) {
  return (
    <header className="flex flex-col gap-1">
      <div className="flex flex-wrap items-center gap-1">
        <h1 className="text-lg font-semibold">{title}</h1>
        {topic && typeof title === "string" && <HelpButton topic={topic} label={title} />}
        {actions && <div className="ml-auto flex items-center gap-2">{actions}</div>}
      </div>
      {description && <p className="text-sm text-muted-foreground">{description}</p>}
    </header>
  )
}
