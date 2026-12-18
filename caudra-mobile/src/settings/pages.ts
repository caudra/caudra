import { ARCHIVED_ROUTE, DEVICES_ROUTE, TERMINALS_ROUTE, USAGE_ROUTE } from "~/navigation/routes"

export const SETTINGS_TITLE = "Settings"
export const NOTIFICATIONS_TITLE = "Notifications"
export const TERMINAL_TITLE = "Terminal"
export const CHATS_TITLE = "Chats"
export const QUIET_HOURS_TITLE = "Quiet hours and finished turns"

export const NOTIFICATION_SETTINGS_ROUTE = "/settings/notifications"
export const TERMINAL_SETTINGS_ROUTE = "/settings/terminal"
export const CHAT_SETTINGS_ROUTE = "/settings/chats"
const SERVER_SETTINGS_ROUTE = "/settings/server/[id]" as const

/** The settings page of paired server `id`. */
export function serverSettingsHref(id: string) {
  return { pathname: SERVER_SETTINGS_ROUTE, params: { id } }
}

/** The shown server's other screens, which Settings lists under it. */
export const PLACES = [
  { key: "usage", title: "Usage", summary: "Provider quotas and session costs", route: USAGE_ROUTE, words: "quota limits provider accounts cost tokens" },
  { key: "terminals", title: "Terminals", summary: "Open or end this server's terminals", route: TERMINALS_ROUTE, words: "shell end project" },
  { key: "archived", title: "Archived sessions", summary: "Restore or delete sessions", route: ARCHIVED_ROUTE, words: "unarchive restore delete" },
  { key: "devices", title: "Devices", summary: "Signed-in devices and linked machines", route: DEVICES_ROUTE, words: "phones browsers linked machines sign out hub rename" },
] as const

export type Place = (typeof PLACES)[number]["key"]
