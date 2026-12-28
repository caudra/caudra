import { useContext, useRef, useState } from "react"
import { useRouter } from "@tanstack/react-router"
import { BellIcon, GaugeIcon, InboxIcon, KeyboardIcon, LayersIcon, PaletteIcon, RotateCwIcon, ScrollTextIcon, SettingsIcon, SlidersHorizontalIcon, WebhookIcon, type LucideIcon } from "lucide-react"
import { toast } from "sonner"

import { EFFECTS, setEffects, useEffects } from "#web/components/effects"
import { useShell, type Shell } from "#web/components/shell"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Sticky } from "#web/components/surfaces/sticky"
import { setTheme, THEMES, useTheme } from "#web/components/theme"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuSeparator, DropdownMenuShortcut, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { Input } from "#web/components/ui/input"
import { useSidebar } from "#web/components/ui/sidebar"
import { Switch } from "#web/components/ui/switch"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { releaseNotesPlace } from "@/docs/address"
import { useDocsNavigation } from "#web/docs/navigation"
import { AttentionMark } from "#web/attention/context"
import { FLEET, FLEET_PAGES, HUB, isSpacePage, MANAGE, NOTIFICATIONS, PREFERENCES, SettingsNavigation, shownFleetPages, THIS_BROWSER, WORKSPACE, type FleetAddress, type SettingsPanel } from "#web/fleet/navigation"
import { SHELL_KEYS } from "#web/lib/keybindings"
import { serverVersion } from "#web/lib/server-status"
import { useArtifactsAutoOpen } from "#web/media/auto-open-setting"
import { matchesAction } from "#web/palette/match"
import type { PaletteAction } from "#web/palette/palette"
import { OVERVIEW_NAME, pageAddress, SPACE_PAGES, usePickedSpace, type SpacePage, type SpacePageId } from "#web/spaces/space-pages"
import { useOpenOverview } from "#web/spaces/switch"
import { SELF_NODE } from "@/lib/node"
import { hubName, sessionHostsOn, useApp, webhooksOn } from "@/store"
import { MigrationRequired } from "@/store/shell"

export { NOTIFICATIONS }
export const SETTINGS = "Settings"
export const SERVER_SETTINGS = "Server settings"
export const OPEN_ARTIFACTS = "Open finished artifacts beside the chat"
export const RESTART_SERVER = "Restart server…"
export const RESTARTING = "Restarting the server. This page reconnects once it is back."
const RESTART_DETAIL = "Sessions stop and resume when it is back. Terminals keep running."
export const MIGRATE_TITLE = "Migrate the database?"
const MIGRATE_AND_RESTART = "Stop hosts and migrate"
const MIGRATE_DETAIL = "Caudra saves and stops every session host, migrates the database, then restarts the server and the hosts."
const RELEASE_NOTES = "Release notes"
const SEARCH = "Search settings"
const SERVER = "Server node"

/** What else the search finds the pages of a space by. */
const SPACE_PAGE_ALIASES: Record<SpacePageId, string> = {
  memory: "collections notes", agents: "messaging messages mail", computers: "microvms sandboxes virtual machines desktops", apps: "applications",
  secrets: "passwords tokens keys", limits: "websites commands tools models spending", activity: "history changes",
}

type Destination = PaletteAction & { group: string; icon: LucideIcon }
type DestinationPath = FleetAddress | "/nodes/$node/models"

/** What the server offers beyond every server's pages: webhooks, and session hosts. */
export interface Offered {
  webhooks: boolean
  hosts: boolean
}

export function destinations(shell: Shell, { webhooks, hosts }: Offered, navigate: (to: DestinationPath) => void, openPage: (page: SpacePage) => void): Destination[] {
  const open: Partial<Record<typeof FLEET_PAGES[number]["id"], () => void>> = {
    nodes: shell.openNodes, devices: shell.openDevices, integrations: shell.openIntegrations,
    connect: shell.openConnect, push: shell.openPush,
  }
  return [
    { id: "server-settings", label: SERVER_SETTINGS, group: SERVER, icon: SlidersHorizontalIcon, aliases: "global caudra.toml config node settings", run: shell.openSettings },
    { id: "models", label: "Models", group: SERVER, icon: GaugeIcon, aliases: "node models", run: () => navigate("/nodes/$node/models") },
    ...shownFleetPages(hosts).filter((page) => page.id === "spaces" || !isSpacePage(page)).map(({ id, to, label, icon, group, aliases }) => ({
      id, label, icon, group, aliases, run: open[id] ?? (() => navigate(to)),
    })),
    { id: "provider-accounts", label: "Provider accounts", group: FLEET, icon: GaugeIcon, aliases: "quotas limits", run: shell.openProviderAccounts },
    ...(webhooks ? [{ id: "webhooks", label: "Webhooks", group: HUB, icon: WebhookIcon, aliases: "tokens", run: shell.openWebhooks }] : []),
    { id: "restart-server", label: RESTART_SERVER, group: HUB, icon: RotateCwIcon, run: shell.askRestart },
    ...SPACE_PAGES.map((page) => ({ id: `page-${page.id}`, label: page.label, group: WORKSPACE, icon: page.icon, aliases: SPACE_PAGE_ALIASES[page.id], run: () => openPage(page) })),
  ]
}

export function useDestinations() {
  const shell = useShell()
  const webhooks = useApp(webhooksOn)
  const hosts = useApp(sessionHostsOn)
  const space = usePickedSpace()
  const router = useRouter()
  return destinations(shell, { webhooks, hosts }, (to) => {
    if (to === "/nodes/$node/models") void router.navigate({ to, params: { node: SELF_NODE } })
    else void router.navigate({ to })
  }, (page) => void router.navigate({ to: pageAddress(page, space) }))
}

export function settingsActions(shell: Shell, online: boolean, pages: Destination[], show: (panel: SettingsPanel) => void): PaletteAction[] {
  return [
    { id: "preferences", label: `Open ${PREFERENCES}`, aliases: "settings browser appearance theme effects artifacts", run: () => show("preferences") },
    ...(online ? [
      { id: "manage", label: MANAGE, aliases: "settings hub nodes administration", run: () => show("manage") },
      { id: "inbox", label: "Open Inbox", aliases: WORKSPACE, run: shell.openInbox },
      ...pages.map(({ id, label, group, aliases, run }) => ({
        id, label: id === "restart-server" ? label : `Open ${label}`, aliases: `${group} ${aliases ?? ""}`, run,
      })),
    ] : []),
    ...THEMES.map(([theme, label]) => ({ id: `theme-${theme}`, label: `Theme: ${label}`, aliases: "appearance", run: () => setTheme(theme) })),
    ...EFFECTS.map(([effects, label]) => ({ id: `effects-${effects}`, label: `Effects: ${label}`, aliases: "appearance motion", run: () => setEffects(effects) })),
  ]
}

function Choices<T extends string>({ title, choices, value, set }: { title: string; choices: readonly (readonly [T, string])[]; value: T; set: (choice: T) => void }) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 py-3">
      <span>{title}</span>
      <ToggleGroup aria-label={title} type="single" variant="outline" value={value} onValueChange={(next) => {
        const selected = choices.find(([key]) => key === next)
        if (selected) set(selected[0])
      }}>
        {choices.map(([key, label]) => <ToggleGroupItem key={key} value={key} className="data-[state=on]:bg-primary data-[state=on]:text-primary-foreground pointer-coarse:min-h-11">{label}</ToggleGroupItem>)}
      </ToggleGroup>
    </div>
  )
}

function Preferences({ close }: { close: () => void }) {
  const [artifactsOpen, setArtifactsOpen] = useArtifactsAutoOpen()
  const online = useApp((state) => state.connection === "online")
  const shell = useShell()
  return (
    <DialogBody className="divide-y">
      <Choices title="Theme" choices={THEMES} value={useTheme()} set={setTheme} />
      <Choices title="Effects" choices={EFFECTS} value={useEffects()} set={setEffects} />
      <label className="flex items-center justify-between gap-3 py-4">
        {OPEN_ARTIFACTS}
        <Switch checked={artifactsOpen} onCheckedChange={setArtifactsOpen} />
      </label>
      <div className="pt-3">
        <Button variant="outline" disabled={!online} onClick={() => { close(); shell.openPush() }} data-testid="open-push">
          <BellIcon />{NOTIFICATIONS}
        </Button>
      </div>
    </DialogBody>
  )
}

function Manage({ close }: { close: () => void }) {
  const show = useContext(SettingsNavigation)!
  const [query, setQuery] = useState("")
  const online = useApp((state) => state.connection === "online")
  const groups = [SERVER, FLEET, HUB, THIS_BROWSER, WORKSPACE]
  const pages = [
    ...useDestinations(),
    { id: "preferences", label: PREFERENCES, group: THIS_BROWSER, icon: PaletteIcon, aliases: "appearance theme effects artifacts", run: () => show("preferences") },
  ].filter((page) => matchesAction({ label: page.label, aliases: `${page.group} ${page.aliases ?? ""}` }, query))
  const results = useRef<HTMLDivElement>(null)
  const search = useRef<HTMLInputElement>(null)
  return (
    <>
      <Input ref={search} type="search" aria-label={SEARCH} placeholder={SEARCH} value={query} onChange={(event) => setQuery(event.target.value)} onKeyDown={(event) => {
        if (event.nativeEvent.isComposing) return
        const first = results.current?.querySelector<HTMLButtonElement>("button:not([disabled])")
        if (event.key === "ArrowDown" && first) {
          event.preventDefault()
          first.focus()
        }
        if (event.key === "Enter" && pages.length === 1) first?.click()
      }} />
      <DialogBody>
        <div ref={results} className="flex flex-col gap-3" onKeyDown={(event) => {
          if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return
          const buttons = [...event.currentTarget.querySelectorAll<HTMLButtonElement>("button:not([disabled])")]
          const current = buttons.findIndex((button) => button === event.target)
          if (current < 0) return
          event.preventDefault()
          const next = buttons[current + (event.key === "ArrowDown" ? 1 : -1)] ?? search.current
          next?.focus()
        }}>
          {!online && <p role="status">Server offline</p>}
          {pages.length === 0 && <p role="status">No matching settings.</p>}
          {groups.map((group) => {
            const matches = pages.filter((page) => page.group === group)
            if (!matches.length) return null
            return (
              <section key={group}>
                <Sticky className="-mx-4 -mt-0.5 -mb-px px-4 pt-0.5">
                  <h3 className="px-2 text-xs font-medium text-muted-foreground">{group} <AttentionMark path={`group:${group}`} /></h3>
                </Sticky>
                <div className="mt-1 grid grid-cols-1 sm:grid-cols-2">
                  {matches.map(({ id, label, icon: Icon, run }) => (
                    <Button key={id} variant="ghost" disabled={!online && id !== "preferences"} className="justify-start font-normal pointer-coarse:min-h-11" data-testid={id === "restart-server" ? id : `open-${id}`} onClick={() => {
                      if (id !== "preferences") close()
                      run()
                    }}>
                      <Icon /><span className="truncate">{label}</span><AttentionMark path={id} />
                    </Button>
                  ))}
                </div>
              </section>
            )
          })}
        </div>
      </DialogBody>
    </>
  )
}

export function SettingsDialog({ panel, close, onCloseAutoFocus }: { panel: SettingsPanel; close: () => void; onCloseAutoFocus: (event: Event) => void }) {
  const hub = useApp(hubName)
  const local = panel === "preferences"
  const navigating = useRef(false)
  const leave = () => {
    navigating.current = true
    close()
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open) close() }}>
      <DialogContent className="sm:max-w-lg" onCloseAutoFocus={(event) => {
        if (navigating.current) event.preventDefault()
        else onCloseAutoFocus(event)
      }}>
        <DialogHeader>
          <DialogTitle>{local ? PREFERENCES : MANAGE}</DialogTitle>
          <DialogDescription className="break-words">{local ? "Changes apply immediately in this browser only." : `Hub: ${hub}`}</DialogDescription>
        </DialogHeader>
        {local ? <Preferences close={leave} /> : <Manage close={leave} />}
      </DialogContent>
    </Dialog>
  )
}

export function SettingsMenu({ iconOnly = false }: { iconOnly?: boolean }) {
  const { openHelp, openInbox } = useShell()
  const show = useContext(SettingsNavigation)!
  const openOverview = useOpenOverview()
  const online = useApp((state) => state.connection === "online")
  const version = useApp(serverVersion)
  const versionNumber = useApp((state) => state.info?.version ?? null)
  const docs = useDocsNavigation()
  const { isMobile, setOpenMobile } = useSidebar()
  const opening = useRef(false)
  const opens = (dialog: () => void) => () => {
    opening.current = true
    dialog()
  }
  return (
    <DropdownMenu>
      {iconOnly ? (
        <Tooltip>
          <TooltipTrigger asChild>
            <DropdownMenuTrigger asChild>
              <Button variant="ghost" size="icon-sm" aria-label={SETTINGS} data-testid="settings">
                <SettingsIcon /><AttentionMark path="settings" compact />
              </Button>
            </DropdownMenuTrigger>
          </TooltipTrigger>
          <TooltipContent side="right">{SETTINGS}</TooltipContent>
        </Tooltip>
      ) : (
        <DropdownMenuTrigger asChild>
          <Button
            variant="ghost"
            aria-label={SETTINGS}
            className="h-10 min-w-0 flex-1 justify-start rounded-none px-3 font-normal pointer-coarse:min-h-11"
            data-testid="settings"
          >
            <SettingsIcon /><AttentionMark path="settings" compact />
            {SETTINGS}
          </Button>
        </DropdownMenuTrigger>
      )}
      <DropdownMenuContent
        side={iconOnly ? "right" : "top"}
        align={iconOnly ? "end" : "start"}
        className="w-(--radix-dropdown-menu-trigger-width) min-w-56"
        onCloseAutoFocus={(event) => {
          // The dialog an item opened has the keyboard, and returns it to the trigger when it closes.
          if (opening.current) event.preventDefault()
          opening.current = false
        }}
      >
        <DropdownMenuLabel>{WORKSPACE}</DropdownMenuLabel>
        <DropdownMenuItem disabled={!online} onSelect={opens(openInbox)} data-testid="open-inbox">
          <InboxIcon />Inbox…<AttentionMark path="inbox" />
        </DropdownMenuItem>
        <DropdownMenuItem disabled={!online} onSelect={opens(() => {
          openOverview()
          setOpenMobile(false)
        })} data-testid="open-spaces">
          <LayersIcon />{OVERVIEW_NAME}
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem onSelect={opens(() => show("preferences"))} data-testid="open-preferences">
          <PaletteIcon />{PREFERENCES}<DropdownMenuShortcut>{THIS_BROWSER}</DropdownMenuShortcut>
        </DropdownMenuItem>
        <DropdownMenuItem disabled={!online} onSelect={opens(() => show("manage"))} data-testid="open-manage">
          <SlidersHorizontalIcon />{MANAGE}<AttentionMark path="manage" /><DropdownMenuShortcut className="truncate">{online ? "Hub & nodes" : "Offline"}</DropdownMenuShortcut>
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem onSelect={opens(openHelp)}>
          <KeyboardIcon />Keyboard shortcuts<DropdownMenuShortcut>{SHELL_KEYS.help}</DropdownMenuShortcut>
        </DropdownMenuItem>
        <DropdownMenuItem className="text-xs text-muted-foreground" title={RELEASE_NOTES} onSelect={() => {
          docs.open(releaseNotesPlace(versionNumber))
          if (isMobile) setOpenMobile(false)
        }} data-testid="server-version">
          <ScrollTextIcon />{version}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** Asks before the server restarts, and says what it answered. A restart
 * that needs a database migration asks again before it stops the idle
 * session hosts. */
export function RestartServerDialog({ open, onOpenChange, onCloseAutoFocus }: { open: boolean; onOpenChange: (open: boolean) => void; onCloseAutoFocus?: (event: Event) => void }) {
  const restartServer = useApp((state) => state.restartServer)
  const [migration, setMigration] = useState<string | null>(null)
  const restart = async (migrate: boolean) => {
    try {
      await restartServer(migrate)
      toast.success(RESTARTING)
    } catch (error) {
      if (error instanceof MigrationRequired) setMigration(error.message)
      else toast.error(error instanceof Error ? error.message : String(error))
    }
  }
  return (
    <>
      <ConfirmAction
        open={open}
        onOpenChange={onOpenChange}
        onCloseAutoFocus={onCloseAutoFocus}
        title="Restart the server?"
        detail={RESTART_DETAIL}
        confirm="Restart"
        destructive={false}
        onConfirm={() => void restart(false)}
        testId="confirm-restart-server"
      />
      <ConfirmAction
        open={migration !== null}
        onOpenChange={(opened) => { if (!opened) setMigration(null) }}
        title={MIGRATE_TITLE}
        detail={<><span className="block whitespace-pre-wrap">{migration}</span><span className="mt-2 block">{MIGRATE_DETAIL}</span></>}
        confirm={MIGRATE_AND_RESTART}
        onConfirm={() => void restart(true)}
        testId="confirm-migrate-restart"
      />
    </>
  )
}
