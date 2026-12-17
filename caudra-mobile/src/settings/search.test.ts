import { expect, test } from "bun:test"

import { PAIR_ROUTE, TERMINALS_ROUTE } from "~/navigation/routes"
import { NOTIFICATION_SETTINGS_ROUTE, QUIET_HOURS_TITLE, serverSettingsHref, TERMINAL_SETTINGS_ROUTE } from "~/settings/pages"
import { matchSettings, settingsEntries, type CatalogOptions } from "~/settings/search"

const SERVER = { id: "server-1", name: "Bench" }
const ANDROID: CatalogOptions = { server: SERVER, pushSupported: true, pushServices: true, terminalKeys: true }
const IOS: CatalogOptions = { server: SERVER, pushSupported: true, pushServices: false, terminalKeys: false }

const find = (options: CatalogOptions, query: string) => matchSettings(settingsEntries(options), query).map(({ title, href }) => ({ title, href }))

test("an empty query finds nothing, so the index shows instead", () => {
  expect(matchSettings(settingsEntries(ANDROID), "  ")).toEqual([])
})

test("a word the title never says still finds the setting, and leads to the page that holds it", () => {
  expect(find(ANDROID, "vibrate")).toEqual([{ title: "Haptic feedback", href: TERMINAL_SETTINGS_ROUTE }])
  expect(find(ANDROID, "ntfy")).toEqual([{ title: "Push service", href: NOTIFICATION_SETTINGS_ROUTE }])
  expect(find(ANDROID, "DND")).toEqual([{ title: QUIET_HOURS_TITLE, href: serverSettingsHref(SERVER.id) }])
})

test("every word must match, in any case and order", () => {
  expect(find(ANDROID, "Screen TERMINALS keep")).toEqual([{ title: "Keep the screen on in terminals", href: TERMINAL_SETTINGS_ROUTE }])
})

test("the shown server's page and screens are found by its name", () => {
  const titles = find(ANDROID, "bench").map(({ title }) => title)
  expect(titles).toContain("Rename server")
  expect(find(ANDROID, "shell")).toEqual([{ title: "Terminals", href: TERMINALS_ROUTE }])
})

test("settings the platform lacks are never found", () => {
  expect(find(IOS, "volume")).toEqual([])
  expect(find(IOS, "push service")).toEqual([])
  expect(find({ ...IOS, pushSupported: false }, "quiet")).toEqual([])
})

test("with no server shown, only the phone's settings and pairing are found", () => {
  expect(find({ ...ANDROID, server: null }, "sign")).toEqual([{ title: "Pair another server", href: PAIR_ROUTE }])
  expect(find({ ...ANDROID, server: null }, "clipboard")).toEqual([])
})
