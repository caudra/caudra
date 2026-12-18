import type { Href } from "expo-router"

import { PAIR_ROUTE } from "~/navigation/routes"
import { CHAT_SETTINGS_ROUTE, CHATS_TITLE, NOTIFICATION_SETTINGS_ROUTE, NOTIFICATIONS_TITLE, PLACES, QUIET_HOURS_TITLE, serverSettingsHref, SETTINGS_TITLE, TERMINAL_SETTINGS_ROUTE, TERMINAL_TITLE } from "~/settings/pages"

export const PAIR_ANOTHER = "Pair another server"
export const EXPORT_DIAGNOSTICS = "Export diagnostics"

export interface SettingsEntry { key: string; title: string; page: string; href: Href; words: string }

export interface CatalogOptions {
  /** The shown server, whose page and screens the search reaches. */
  server: { id: string; name: string } | null
  pushSupported: boolean
  /** Whether the phone offers a choice of push service and live progress cards, as Android does. */
  pushServices: boolean
  terminalKeys: boolean
}

type Row = [key: string, title: string, words: string, shown?: boolean]

function rows(page: string, href: Href, list: Row[]): SettingsEntry[] {
  return list.filter(([, , , shown = true]) => shown).map(([key, title, words]) => ({ key, title, words, page, href }))
}

/** Every setting this phone shows, each with the page that holds it and the words a search may use for it. */
export function settingsEntries({ server, pushSupported, pushServices, terminalKeys }: CatalogOptions): SettingsEntry[] {
  return [
    ...rows(NOTIFICATIONS_TITLE, NOTIFICATION_SETTINGS_ROUTE, [
      ["allow-notifications", "Allow notifications", "permission blocked system alerts push", pushSupported],
      ["push-service", "Push service", "unifiedpush ntfy google fcm firebase distributor", pushServices],
      ["live-progress", "Live progress", "ongoing card status bar chip todos follow counts only", pushServices],
    ]),
    ...rows(TERMINAL_TITLE, TERMINAL_SETTINGS_ROUTE, [
      ["terminal-full-screen", "Open terminals in full screen", "immersive system bars"],
      ["terminal-keep-awake", "Keep the screen on in terminals", "awake sleep display"],
      ["volume-keys", "Volume keys as Ctrl and Fn", "control function arrows keyboard", terminalKeys],
      ["back-escape", "Back sends Escape", "esc key", terminalKeys],
      ["haptics", "Haptic feedback", "vibrate vibration bell touch", terminalKeys],
      ["terminal-clipboard", "Terminal clipboard", "copy paste osc 52 tmux neovim", server !== null],
    ]),
    ...rows(CHATS_TITLE, CHAT_SETTINGS_ROUTE, [
      ["chat-full-screen", "Open chats in full screen", "immersive system bars"],
      ["chat-keep-awake", "Keep the screen on in chats", "awake sleep display"],
    ]),
    ...(server === null ? [] : [
      ...rows(server.name, serverSettingsHref(server.id), [
        ["server-notifications", `Notifications for ${server.name}`, "push alerts turn on off", pushSupported],
        ["notification-check", "Check notifications", "test troubleshoot push", pushSupported],
        ["quiet-hours", QUIET_HOURS_TITLE, "do not disturb dnd night mute completion", pushSupported],
        ["addresses", "Addresses", "lan tailscale connect relay url ip copy route reconnect"],
        ["rename-server", "Rename server", "name label"],
        ["sign-out", "Sign out", "forget unpair remove log out"],
      ]),
      ...PLACES.map(({ key, title, route, words }) => ({ key, title, words, page: server.name, href: route })),
    ]),
    ...rows(SETTINGS_TITLE, PAIR_ROUTE, [["pair", PAIR_ANOTHER, "add server sign in link qr scan"]]),
  ]
}

/** The entries whose title, page or words hold every word of `query`, ignoring case; none for an empty query. */
export function matchSettings(entries: readonly SettingsEntry[], query: string): SettingsEntry[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  if (words.length === 0) return []
  return entries.filter(({ title, page, words: extra }) => {
    const text = `${title} ${page} ${extra}`.toLowerCase()
    return words.every((word) => text.includes(word))
  })
}
