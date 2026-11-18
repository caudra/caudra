import { useRef } from "react"
import { GaugeIcon, InboxIcon, KeyboardIcon, MonitorSmartphoneIcon, NetworkIcon, PlugIcon, ScrollTextIcon, SettingsIcon, WebhookIcon } from "lucide-react"

import { EFFECTS, setEffects, useEffects, type Effects } from "#web/components/effects"
import { useShell, type Shell } from "#web/components/shell"
import { setTheme, THEMES, useTheme, type Theme } from "#web/components/theme"
import { Button } from "#web/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuShortcut,
  DropdownMenuTrigger,
} from "#web/components/ui/dropdown-menu"
import { useSidebar } from "#web/components/ui/sidebar"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { releaseNotesPlace } from "@/docs/address"
import { useDocsNavigation } from "#web/docs/navigation"
import { SHELL_KEYS } from "#web/lib/keybindings"
import { serverVersion } from "#web/lib/server-status"
import type { PaletteAction } from "#web/palette/palette"
import { NotificationSetting } from "#web/push/settings-item"
import { useApp, webhooksOn } from "@/store"

export const SETTINGS = "Settings"
const RELEASE_NOTES = "Release notes"

/** What the settings menu does, for the palette. A server out of reach lists no devices or nodes,
 * and one without messaging no webhooks. */
export function settingsActions(shell: Shell, online: boolean, webhooks: boolean): PaletteAction[] {
  return [
    ...(online
      ? [
          { id: "devices", label: "Open Devices", run: shell.openDevices },
          { id: "accounts", label: "Open Accounts", run: shell.openAccounts },
          { id: "nodes", label: "Open Nodes", run: shell.openNodes },
          { id: "integrations", label: "Open Integrations", run: shell.openIntegrations },
          { id: "inbox", label: "Open Inbox", run: shell.openInbox },
          ...(webhooks ? [{ id: "webhooks", label: "Open Webhooks", run: shell.openWebhooks }] : []),
        ]
      : []),
    ...THEMES.map(([theme, label]) => ({ id: `theme-${theme}`, label: `Theme: ${label}`, run: () => setTheme(theme) })),
    ...EFFECTS.map(([effects, label]) => ({ id: `effects-${effects}`, label: `Effects: ${label}`, run: () => setEffects(effects) })),
  ]
}

/** The page's settings and the server's administration, behind one button. `iconOnly` is the
 * button of the collapsed sidebar. */
export function SettingsMenu({ iconOnly = false }: { iconOnly?: boolean }) {
  const { openHelp, openDevices, openAccounts, openNodes, openIntegrations, openWebhooks, openInbox } = useShell()
  const online = useApp((state) => state.connection === "online")
  const webhooks = useApp(webhooksOn)
  const version = useApp(serverVersion)
  const versionNumber = useApp((state) => state.info?.version ?? null)
  const docs = useDocsNavigation()
  const { isMobile, setOpenMobile } = useSidebar()
  const openReleaseNotes = () => {
    docs.open(releaseNotesPlace(versionNumber))
    if (isMobile) setOpenMobile(false)
  }
  const theme = useTheme()
  const effects = useEffects()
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
                <SettingsIcon />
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
            className="h-10 w-full justify-start rounded-none px-3 font-normal"
            data-testid="settings"
          >
            <SettingsIcon />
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
        <DropdownMenuLabel>Theme</DropdownMenuLabel>
        <DropdownMenuRadioGroup aria-label="Theme" value={theme} onValueChange={(value) => setTheme(value as Theme)}>
          {THEMES.map(([value, label]) => (
            <DropdownMenuRadioItem key={value} value={value}>
              {label}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
        <DropdownMenuSeparator />
        <DropdownMenuLabel>Effects</DropdownMenuLabel>
        <DropdownMenuRadioGroup aria-label="Effects" value={effects} onValueChange={(value) => setEffects(value as Effects)}>
          {EFFECTS.map(([value, label]) => (
            <DropdownMenuRadioItem key={value} value={value}>
              {label}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
        <DropdownMenuSeparator />
        <DropdownMenuItem onSelect={opens(openHelp)}>
          <KeyboardIcon />
          Keyboard shortcuts
          <DropdownMenuShortcut>{SHELL_KEYS.help}</DropdownMenuShortcut>
        </DropdownMenuItem>
        <NotificationSetting online={online} />
        <DropdownMenuItem disabled={!online} onSelect={opens(openDevices)} data-testid="open-devices">
          <MonitorSmartphoneIcon />
          Devices…
        </DropdownMenuItem>
        <DropdownMenuItem disabled={!online} onSelect={opens(openAccounts)} data-testid="open-accounts">
          <GaugeIcon />
          Accounts…
        </DropdownMenuItem>
        <DropdownMenuItem disabled={!online} onSelect={opens(openNodes)} data-testid="open-nodes">
          <NetworkIcon />
          Nodes…
        </DropdownMenuItem>
        <DropdownMenuItem disabled={!online} onSelect={opens(openIntegrations)} data-testid="open-integrations">
          <PlugIcon />
          Integrations…
        </DropdownMenuItem>
        <DropdownMenuItem disabled={!online} onSelect={opens(openInbox)} data-testid="open-inbox">
          <InboxIcon />
          Inbox…
        </DropdownMenuItem>
        {webhooks && (
          <DropdownMenuItem disabled={!online} onSelect={opens(openWebhooks)} data-testid="open-webhooks">
            <WebhookIcon />
            Webhooks…
          </DropdownMenuItem>
        )}
        <DropdownMenuSeparator />
        <DropdownMenuItem
          className="text-xs text-muted-foreground"
          title={RELEASE_NOTES}
          onSelect={openReleaseNotes}
          data-testid="server-version"
        >
          <ScrollTextIcon />
          {version}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
