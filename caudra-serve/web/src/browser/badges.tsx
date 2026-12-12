import { GaugeIcon, RouteIcon, XIcon } from "lucide-react"

import { StatusPill } from "#web/components/surfaces/status-pill"
import { Popover, PopoverBody, PopoverContent, PopoverDescription, PopoverHeader, PopoverTitle, PopoverTrigger } from "#web/components/ui/popover"
import type { ClientMessage, Tab } from "@/browser/schema"
import { Control } from "./control"
import { emulationLabel, routesLabel } from "./model"

export const EMULATING = "Emulated by the agent"
export const EMULATING_KEPT = "The agent changes this tab's network, CPU or cache. That stops when you take the tab over or clear it."
export const CLEAR_EMULATION = "Clear emulation"
export const ROUTES = "Routes"
export const ROUTES_KEPT = "The agent blocks, answers or delays these requests of this tab, oldest first. They stay until the agent or you remove them."
export const REMOVE_ROUTES = "Remove all routes"
const ANY_METHOD = "Any method"

type Send = (message: ClientMessage) => void

/** The pill that says what the agent emulates on `tab`, which clears it. */
export function EmulationBadge({ tab, emulating, send, unavailable }: { tab: string; emulating: NonNullable<Tab["emulating"]>; send: Send; unavailable: string | null }) {
  const label = emulationLabel(emulating)
  return (
    <Popover>
      <PopoverTrigger className="browser-button browser-owner" aria-label={`${EMULATING}: ${label}`} title={EMULATING} data-testid="browser-emulating">
        <StatusPill size="sm" tone="warn" icon={GaugeIcon} label={label} />
      </PopoverTrigger>
      <PopoverContent align="end" className="w-80 max-w-[calc(100vw-1rem)]" showCloseButton>
        <PopoverHeader>
          <PopoverTitle>{EMULATING}</PopoverTitle>
          <PopoverDescription className="text-xs">{EMULATING_KEPT}</PopoverDescription>
        </PopoverHeader>
        <PopoverBody className="flex flex-col items-start gap-2">
          <p className="text-sm">{label}</p>
          <Control unavailable={unavailable} onClick={() => send({ type: "clearEmulation", id: tab })} data-testid="browser-clear-emulation">
            <XIcon />
            {CLEAR_EMULATION}
          </Control>
        </PopoverBody>
      </PopoverContent>
    </Popover>
  )
}

/** The pill with the count of the agent's routes on `tab`, which lists and removes them. */
export function RoutesBadge({ tab, routes, send, unavailable }: { tab: string; routes: Tab["routes"]; send: Send; unavailable: string | null }) {
  const label = routesLabel(routes.length)
  return (
    <Popover>
      <PopoverTrigger className="browser-button browser-owner" aria-label={label} title={ROUTES} data-testid="browser-routes">
        <StatusPill size="sm" tone="warn" icon={RouteIcon} label={label} />
      </PopoverTrigger>
      <PopoverContent align="end" className="w-96 max-w-[calc(100vw-1rem)]" showCloseButton>
        <PopoverHeader>
          <PopoverTitle>{ROUTES}</PopoverTitle>
          <PopoverDescription className="text-xs">{ROUTES_KEPT}</PopoverDescription>
        </PopoverHeader>
        <PopoverBody className="flex max-h-80 flex-col items-start gap-2">
          <ul className="flex w-full flex-col gap-1.5">
            {routes.map((route) => (
              <li key={route.id} className="min-w-0" data-testid="browser-route">
                <div className="truncate font-mono text-xs" title={route.url}>{route.url}</div>
                <div className="truncate text-xs text-muted-foreground">
                  {route.action} · {route.method ?? ANY_METHOD}
                  {route.remaining !== null && ` · ${route.remaining} left`}
                </div>
              </li>
            ))}
          </ul>
          <Control unavailable={unavailable} onClick={() => send({ type: "clearRoutes", id: tab })} data-testid="browser-clear-routes">
            <XIcon />
            {REMOVE_ROUTES}
          </Control>
        </PopoverBody>
      </PopoverContent>
    </Popover>
  )
}
