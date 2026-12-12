import { useRef, useState } from "react"
import { BellIcon, BlocksIcon, ChevronLeftIcon, ChevronRightIcon, GaugeIcon, InboxIcon, KeyboardIcon, MessagesSquareIcon, MonitorSmartphoneIcon, NetworkIcon, PaletteIcon, PlugIcon, RadioTowerIcon, RotateCwIcon, ScrollTextIcon, SettingsIcon, SlidersHorizontalIcon, WebhookIcon } from "lucide-react"
import { toast } from "sonner"

import { EFFECTS, setEffects, useEffects, type Effects } from "#web/components/effects"
import { useShell, type Shell } from "#web/components/shell"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { setTheme, THEMES, useTheme, type Theme } from "#web/components/theme"
import { Button } from "#web/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuShortcut,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "#web/components/ui/dropdown-menu"
import { useSidebar } from "#web/components/ui/sidebar"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { releaseNotesPlace } from "@/docs/address"
import { useDocsNavigation } from "#web/docs/navigation"
import { SHELL_KEYS } from "#web/lib/keybindings"
import { serverVersion } from "#web/lib/server-status"
import type { PaletteAction } from "#web/palette/palette"
import { useArtifactsAutoOpen } from "#web/media/auto-open-setting"
import { MESSAGING } from "#web/messaging/search"
import { CONNECT_INTERFACE } from "@/lib/pair-interface"
import { useApp, webhooksOn } from "@/store"

export const SETTINGS = "Settings"
export const APPEARANCE = "Appearance"
export const NOTIFICATIONS = "Notifications"
/** The server's own settings, the global caudra.toml its terminal UI's /settings edits. */
export const SERVER_SETTINGS = "Server settings"
export const OPEN_ARTIFACTS = "Open new artifacts beside the chat"
export const RESTART_SERVER = "Restart server…"
export const RESTARTING = "Restarting the server. This page reconnects once it is back."
const RESTART_DETAIL = "Sessions stop and resume when it is back. Terminals keep running."
const RELEASE_NOTES = "Release notes"

function choiceLabel<Value extends string>(choices: readonly (readonly [Value, string])[], value: Value): string {
  return choices.find(([choice]) => choice === value)?.[1] ?? value
}

/** The theme and effects to pick from, in the Appearance submenu, or in place of the menu on a phone. */
function AppearanceChoices() {
  const theme = useTheme()
  const effects = useEffects()
  return (
    <>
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
    </>
  )
}

/** What the settings menu does, for the palette. A server out of reach lists no devices or nodes,
 * and one without messaging no webhooks. */
export function settingsActions(shell: Shell, online: boolean, webhooks: boolean): PaletteAction[] {
  return [
    ...(online
      ? [
          { id: "devices", label: "Open Devices", run: shell.openDevices },
          { id: "provider-accounts", label: "Open Provider accounts", run: shell.openProviderAccounts },
          { id: "nodes", label: "Open Nodes", run: shell.openNodes },
          { id: "server-settings", label: `Open ${SERVER_SETTINGS}`, run: shell.openSettings },
          { id: "integrations", label: "Open Integrations", run: shell.openIntegrations },
          { id: "apps", label: "Open Apps", run: shell.openApps },
          { id: "connect", label: `Open ${CONNECT_INTERFACE}`, run: shell.openConnect },
          { id: "push", label: `Open ${NOTIFICATIONS}`, run: shell.openPush },
          { id: "inbox", label: "Open Inbox", run: shell.openInbox },
          { id: "messaging", label: `Open ${MESSAGING}`, run: () => shell.openMessaging() },
          ...(webhooks ? [{ id: "webhooks", label: "Open Webhooks", run: shell.openWebhooks }] : []),
          { id: "restart-server", label: RESTART_SERVER, run: shell.askRestart },
        ]
      : []),
    ...THEMES.map(([theme, label]) => ({ id: `theme-${theme}`, label: `Theme: ${label}`, run: () => setTheme(theme) })),
    ...EFFECTS.map(([effects, label]) => ({ id: `effects-${effects}`, label: `Effects: ${label}`, run: () => setEffects(effects) })),
  ]
}

/** The page's settings and the server's administration, behind one button. `iconOnly` is the
 * button of the collapsed sidebar. */
export function SettingsMenu({ iconOnly = false }: { iconOnly?: boolean }) {
  const { openHelp, openDevices, openProviderAccounts, openNodes, openSettings, openIntegrations, openApps, openConnect, openPush, openMessaging, openWebhooks, openInbox, askRestart } = useShell()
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
  const themeHint = <span className="flex-1 pl-3 text-right text-xs text-muted-foreground">{choiceLabel(THEMES, useTheme())}</span>
  const opening = useRef(false)
  const [appearance, setAppearance] = useState(false)
  const [artifactsOpen, setArtifactsOpen] = useArtifactsAutoOpen()
  const opens = (dialog: () => void) => () => {
    opening.current = true
    dialog()
  }
  return (
    <DropdownMenu onOpenChange={(open) => { if (!open) setAppearance(false) }}>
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
        {appearance ? (
          <>
            <DropdownMenuItem onSelect={(event) => { event.preventDefault(); setAppearance(false) }} data-testid="appearance-back">
              <ChevronLeftIcon />
              {APPEARANCE}
            </DropdownMenuItem>
            <DropdownMenuSeparator />
            <AppearanceChoices />
          </>
        ) : (
          <>
            <DropdownMenuItem disabled={!online} onSelect={opens(openDevices)} data-testid="open-devices">
              <MonitorSmartphoneIcon />
              Devices
            </DropdownMenuItem>
            <DropdownMenuItem disabled={!online} onSelect={opens(openInbox)} data-testid="open-inbox">
              <InboxIcon />
              Inbox…
            </DropdownMenuItem>
            <DropdownMenuItem disabled={!online} onSelect={opens(() => openMessaging())} data-testid="open-messaging">
              <MessagesSquareIcon />
              {MESSAGING}
            </DropdownMenuItem>
            <DropdownMenuItem disabled={!online} onSelect={opens(openNodes)} data-testid="open-nodes">
              <NetworkIcon />
              Nodes
            </DropdownMenuItem>
            <DropdownMenuItem disabled={!online} onSelect={opens(openSettings)} data-testid="open-server-settings">
              <SlidersHorizontalIcon />
              {SERVER_SETTINGS}
            </DropdownMenuItem>
            <DropdownMenuItem disabled={!online} onSelect={opens(openIntegrations)} data-testid="open-integrations">
              <PlugIcon />
              Integrations
            </DropdownMenuItem>
            <DropdownMenuItem disabled={!online} onSelect={opens(openApps)} data-testid="open-apps">
              <BlocksIcon />
              Apps
            </DropdownMenuItem>
            <DropdownMenuItem disabled={!online} onSelect={opens(openConnect)} data-testid="open-connect">
              <RadioTowerIcon />
              {CONNECT_INTERFACE}
            </DropdownMenuItem>
            <DropdownMenuItem disabled={!online} onSelect={opens(openPush)} data-testid="open-push">
              <BellIcon />
              {NOTIFICATIONS}
            </DropdownMenuItem>
            <DropdownMenuItem disabled={!online} onSelect={opens(openProviderAccounts)} data-testid="open-provider-accounts">
              <GaugeIcon />
              Provider accounts…
            </DropdownMenuItem>
            {webhooks && (
              <DropdownMenuItem disabled={!online} onSelect={opens(openWebhooks)} data-testid="open-webhooks">
                <WebhookIcon />
                Webhooks…
              </DropdownMenuItem>
            )}
            <DropdownMenuSeparator />
            {isMobile ? (
              <DropdownMenuItem onSelect={(event) => { event.preventDefault(); setAppearance(true) }} data-testid="appearance">
                <PaletteIcon />
                {APPEARANCE}
                {themeHint}
                <ChevronRightIcon />
              </DropdownMenuItem>
            ) : (
              <DropdownMenuSub>
                <DropdownMenuSubTrigger data-testid="appearance">
                  <PaletteIcon />
                  {APPEARANCE}
                  {themeHint}
                </DropdownMenuSubTrigger>
                <DropdownMenuSubContent className="min-w-44">
                  <AppearanceChoices />
                </DropdownMenuSubContent>
              </DropdownMenuSub>
            )}
            <DropdownMenuCheckboxItem checked={artifactsOpen} onCheckedChange={setArtifactsOpen} onSelect={(event) => event.preventDefault()}>
              {OPEN_ARTIFACTS}
            </DropdownMenuCheckboxItem>
            <DropdownMenuItem onSelect={opens(openHelp)}>
              <KeyboardIcon />
              Keyboard shortcuts
              <DropdownMenuShortcut>{SHELL_KEYS.help}</DropdownMenuShortcut>
            </DropdownMenuItem>
            <DropdownMenuSeparator />
            <DropdownMenuItem disabled={!online} onSelect={opens(askRestart)} data-testid="restart-server">
              <RotateCwIcon />
              {RESTART_SERVER}
            </DropdownMenuItem>
            <DropdownMenuItem
              className="text-xs text-muted-foreground"
              title={RELEASE_NOTES}
              onSelect={openReleaseNotes}
              data-testid="server-version"
            >
              <ScrollTextIcon />
              {version}
            </DropdownMenuItem>
          </>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** Asks before the server restarts, and says what it answered. */
export function RestartServerDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  const restartServer = useApp((state) => state.restartServer)
  const restart = async () => {
    try {
      await restartServer()
      toast.success(RESTARTING)
    } catch (error) {
      toast.error(error instanceof Error ? error.message : String(error))
    }
  }
  return (
    <ConfirmAction
      open={open}
      onOpenChange={onOpenChange}
      title="Restart the server?"
      detail={RESTART_DETAIL}
      confirm="Restart"
      destructive={false}
      onConfirm={() => void restart()}
      testId="confirm-restart-server"
    />
  )
}
