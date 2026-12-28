import { useNavigate } from "@tanstack/react-router"
import { cn } from "cn"
import { AppWindowIcon, BlocksIcon, RefreshCwIcon, SlidersHorizontalIcon } from "lucide-react"
import { useRef } from "react"

import type { AppHealth, AppSummary } from "@/apps/api"
import { byHealth, needsAttention } from "@/apps/attention"
import { HEALTH } from "@/apps/text"
import type { PillTone } from "@/lib/state-tone"
import { useApp } from "@/store"
import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuSeparator, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { useSidebar } from "#web/components/ui/sidebar"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { useShowCenterTab } from "#web/computers/address"
import { useInPicked } from "#web/spaces/page-scope"
import { usePageAddress } from "#web/spaces/space-pages"

export const APPS = "Apps"
export const MANAGE_APPS = "Manage apps"
export const NO_UI_APPS = "No app has a UI yet"
export const RETRY = "Retry"
const OFFLINE = "Offline"
const NO_APPS: AppSummary[] = []
const LISTING_FAILED = "could not list them"
const DOT_TONES: Record<PillTone, string> = {
  muted: "bg-muted-foreground",
  busy: "bg-primary",
  ok: "bg-emerald-500",
  warn: "bg-amber-500",
  error: "bg-destructive",
}

export function HealthDot({ health, className, testId = "app-health" }: { health: AppHealth; className?: string; testId?: string }) {
  const { label, tone } = HEALTH[health]
  return <span aria-hidden title={label} className={cn("size-2 shrink-0 rounded-full", DOT_TONES[tone], className)} data-testid={testId} data-health={health} />
}

/** Opens an app's UI in a tab, focused, beside `group` when given, or its page when it has none. The tab takes the place
 * of a page of a space. */
export function useOpenApp(): (app: AppSummary, group?: string) => void {
  const navigate = useNavigate()
  const openCenterTab = useApp((state) => state.openCenterTab)
  const show = useShowCenterTab()
  return (app, group) => {
    if (!app.ui) return void navigate({ to: "/hub/apps/$name", params: { name: app.name } })
    openCenterTab({ kind: "app", app: app.name }, { group, focus: true })
    show()
  }
}

function launcherLabel(attention: number, failed: boolean): string {
  if (failed) return `${APPS}, ${LISTING_FAILED}`
  return attention === 0 ? APPS : `${APPS}, ${attention} ${attention === 1 ? "needs" : "need"} attention`
}

/** The apps of the picked space that have a UI or need the user, behind one icon that takes no height of its own.
 * Nothing while the server runs no app and listing them did not fail. */
export function AppsLauncher() {
  const listing = useApp((state) => state.appsListing) ?? NO_APPS
  const inPicked = useInPicked("app")
  const page = usePageAddress("apps")
  const error = useApp((state) => state.appsError)
  const online = useApp((state) => state.connection === "online")
  const refresh = useApp((state) => state.refreshApps)
  const navigate = useNavigate()
  const openApp = useOpenApp()
  const { isMobile, setOpenMobile } = useSidebar()
  const moving = useRef(false)
  const apps = byHealth(listing.filter(({ name }) => inPicked(name)))
  const shown = apps.filter((app) => app.ui || needsAttention(app))
  const attention = apps.filter(needsAttention)
  const alarm = error !== null ? "failing" : attention[0]?.health
  if (listing.length === 0 && error === null) return null
  const leave = (go: () => void) => () => {
    moving.current = true
    go()
    if (isMobile) setOpenMobile(false)
  }
  return (
    <DropdownMenu>
      <Tooltip>
        <TooltipTrigger asChild>
          <DropdownMenuTrigger asChild>
            <Button variant="ghost" size="icon" className="relative size-10 shrink-0 rounded-none" aria-label={launcherLabel(attention.length, error !== null)} data-testid="apps-launcher">
              <BlocksIcon />
              {alarm !== undefined && <HealthDot health={alarm} className="absolute top-2 right-2" testId="apps-launcher-health" />}
            </Button>
          </DropdownMenuTrigger>
        </TooltipTrigger>
        <TooltipContent side="top">{APPS}</TooltipContent>
      </Tooltip>
      <DropdownMenuContent
        side="top"
        align="end"
        className="max-h-(--radix-dropdown-menu-content-available-height) w-64 overflow-y-auto"
        data-testid="apps-list"
        onCloseAutoFocus={(event) => {
          if (moving.current) event.preventDefault()
          moving.current = false
        }}
      >
        <DropdownMenuLabel>{APPS}</DropdownMenuLabel>
        {error !== null && (
          <>
            <p role="alert" className="px-1.5 py-1 text-xs text-destructive" data-testid="apps-list-error">{error}</p>
            <DropdownMenuItem disabled={!online} onSelect={(event) => {
              event.preventDefault()
              void refresh()
            }} data-testid="apps-list-retry">
              <RefreshCwIcon />{RETRY}
            </DropdownMenuItem>
          </>
        )}
        {shown.length === 0 && error === null && <p className="px-1.5 py-1 text-xs text-muted-foreground" data-testid="apps-list-empty">{NO_UI_APPS}</p>}
        {shown.map((app) => (
          <DropdownMenuItem key={app.name} disabled={!online} title={app.description} className="pointer-coarse:min-h-11" onSelect={leave(() => needsAttention(app) ? void navigate({ to: "/hub/apps/$name", params: { name: app.name } }) : openApp(app))} data-testid="apps-list-item" data-app={app.name}>
            <AppWindowIcon />
            <span className="min-w-0 flex-1 truncate">{app.name}</span>
            {needsAttention(app) && (
              <span className="flex shrink-0 items-center gap-1 text-xs text-muted-foreground">
                <HealthDot health={app.health} />
                {HEALTH[app.health].label}
              </span>
            )}
          </DropdownMenuItem>
        ))}
        <DropdownMenuSeparator />
        <DropdownMenuItem disabled={!online} className="pointer-coarse:min-h-11" onSelect={leave(() => void navigate({ to: page }))} data-testid="apps-list-manage">
          <SlidersHorizontalIcon />
          <span className="flex-1">{MANAGE_APPS}</span>
          {!online && <span className="text-xs text-muted-foreground">{OFFLINE}</span>}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
