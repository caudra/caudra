import { expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen, within } from "@testing-library/react-native"

import { createStore } from "zustand"
import type { MediaAccess } from "~/servers/connection"
import { NoApp, type AppDetail, type AppsApi, type AppSummary } from "@/apps/api"
import { APP, DAILY, detail, run, summary } from "@/apps/fixture"
import { HEALTH, reasonText, shortDigest } from "@/apps/text"
import { StoreContext, type AppState } from "@/store"
import { noApp, PAUSE_ALL, READ_ONLY, RESUME_ALL, WEBHOOK, WRITES } from "~/apps/app-sheet"
import { Apps, CLEAR_SEARCH, countText, NO_APPS, NO_MATCHES, SEARCH_APPS } from "~/apps/apps"
import { quietStore } from "~/test/quiet-store"

const BROKEN = "inbox_sync"
const IDLE = "weekly_digest"
const LISTING_FAILED = "Caudra could not list the apps."
const HOOK_SECRET = "HOOK_SECRET"
const UNBOUND = { kind: "unbound", role: "tracker", service: "github" } as const
const FAILING: AppSummary = summary({ name: BROKEN, description: "Copies new issues into the inbox.", health: "needs_setup", reasons: [UNBOUND], tools: [{ name: "sync_issues", description: "", read_only: false, destructive: false }] })
const PAUSED: AppSummary = summary({ name: IDLE, description: "Mails a digest on Fridays.", health: "paused" })
const HEALTHY: AppSummary = summary({ ui: true })

jest.mock("expo-router", () => ({ useIsFocused: () => true }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))

function fakeApi(found: AppDetail | null): AppsApi {
  return {
    detail: jest.fn<AppsApi["detail"]>(async () => {
      if (found === null) throw new NoApp(APP)
      return found
    }),
    runs: jest.fn<AppsApi["runs"]>(async () => ({ items: [run()], next: null })),
    setPaused: jest.fn<AppsApi["setPaused"]>(async () => {}),
  } as Partial<AppsApi> as AppsApi
}

async function show({ apps = [HEALTHY, PAUSED, FAILING], error = null, found = detail() }: { apps?: AppSummary[] | null; error?: string | null; found?: AppDetail | null } = {}) {
  const store = quietStore()
  const api = fakeApi(found)
  const refreshApps = jest.fn<AppState["refreshApps"]>(async () => store.setState({ appsListing: apps, appsError: error }))
  store.setState({ appsApi: api, refreshApps })
  await render(<StoreContext value={store}><Apps media={createStore<MediaAccess | null>(() => null)} /></StoreContext>)
  return { api, refreshApps }
}

test("lists the server's apps least healthy first, with each one's health and how many need attention", async () => {
  const { refreshApps } = await show()
  expect(refreshApps).toHaveBeenCalled()
  expect(screen.getByTestId("apps-count")).toHaveTextContent(countText(3, 1))
  const order = screen.getAllByTestId(/^app-health-/).map((pill) => pill.props.testID)
  expect(order).toEqual([`app-health-${BROKEN}`, `app-health-${IDLE}`, `app-health-${APP}`])
  expect(screen.getByTestId(`app-health-${BROKEN}`)).toHaveTextContent(HEALTH.needs_setup.label)
})

test("search matches names, descriptions and tool names, and says when nothing matches", async () => {
  await show()
  const search = screen.getByLabelText(SEARCH_APPS)
  await fireEvent.changeText(search, "SYNC_iss")
  expect(screen.getByTestId(`app-${BROKEN}`)).toBeOnTheScreen()
  expect(screen.queryByTestId(`app-${APP}`)).toBeNull()
  await fireEvent.changeText(search, "fridays")
  expect(screen.getByTestId(`app-${IDLE}`)).toBeOnTheScreen()
  await fireEvent.changeText(search, "nothing like it")
  expect(screen.getByText(NO_MATCHES)).toBeOnTheScreen()
  await fireEvent.press(screen.getByLabelText(CLEAR_SEARCH))
  expect(screen.getAllByTestId(/^app-health-/)).toHaveLength(3)
})

test("a server with no apps says how to get one, with no search", async () => {
  await show({ apps: [] })
  expect(screen.getByText(NO_APPS)).toBeOnTheScreen()
  expect(screen.queryByLabelText(SEARCH_APPS)).toBeNull()
})

test("a listing that failed says why, and Retry lists again", async () => {
  const { refreshApps } = await show({ apps: null, error: LISTING_FAILED })
  expect(within(screen.getByTestId("apps-error")).getByText(LISTING_FAILED)).toBeOnTheScreen()
  const before = refreshApps.mock.calls.length
  await fireEvent.press(screen.getByTestId("apps-retry"))
  expect(refreshApps).toHaveBeenCalledTimes(before + 1)
})

test("an app without an interface opens its tools without loading management", async () => {
  const { api } = await show({ apps: [summary({ ui: false })] })
  await fireEvent.press(screen.getByTestId(`app-${APP}`))
  expect(screen.getByTestId("app-tool-notes")).toBeOnTheScreen()
  expect(screen.queryByTestId("app-detail-health")).toBeNull()
  expect(api.runs).not.toHaveBeenCalled()
})

test("an app's details show its health reasons, tools, triggers, runs and revision, without a webhook's secret", async () => {
  const found = detail({ health: "needs_setup", reasons: [UNBOUND] })
  const { api } = await show({ found })
  await fireEvent.press(screen.getByTestId(`app-settings-${APP}`))
  const sheet = within(screen.getByTestId("app-sheet"))
  expect(api.detail).toHaveBeenCalledWith(APP, expect.anything())
  expect(sheet.getByTestId("app-detail-health")).toHaveTextContent(HEALTH.needs_setup.label)
  expect(sheet.getByText(reasonText(UNBOUND).title)).toBeOnTheScreen()
  expect(sheet.getByText(reasonText(UNBOUND).advice)).toBeOnTheScreen()
  expect(within(sheet.getByTestId("app-tool-notes")).getByText(READ_ONLY)).toBeOnTheScreen()
  expect(within(sheet.getByTestId("app-tool-post")).getByText(WRITES)).toBeOnTheScreen()
  expect(sheet.getByText(WEBHOOK)).toBeOnTheScreen()
  expect(sheet.queryByText(new RegExp(HOOK_SECRET))).toBeNull()
  expect(sheet.getByTestId(`app-run-${run().run}`)).toBeOnTheScreen()
  expect(sheet.getByText(shortDigest(found.revision))).toBeOnTheScreen()
})

test("Pause all pauses every trigger, and a trigger's switch pauses that one", async () => {
  const { api } = await show()
  await fireEvent.press(screen.getByTestId(`app-settings-${APP}`))
  await fireEvent.press(screen.getByText(PAUSE_ALL))
  expect(api.setPaused).toHaveBeenCalledWith(APP, true, undefined)
  await fireEvent(screen.getByTestId(`app-trigger-switch-${DAILY}`), "valueChange", false)
  expect(api.setPaused).toHaveBeenCalledWith(APP, true, DAILY)
})

test("a paused app offers Resume all", async () => {
  const paused = detail()
  await show({ found: { ...paused, triggers: paused.triggers.map((trigger) => ({ ...trigger, paused_at: 1 })) } })
  await fireEvent.press(screen.getByTestId(`app-settings-${APP}`))
  expect(screen.getByText(RESUME_ALL)).toBeOnTheScreen()
})

test("an app removed since the list was read says so", async () => {
  await show({ found: null })
  await fireEvent.press(screen.getByTestId(`app-settings-${APP}`))
  expect(screen.getByTestId("app-missing")).toHaveTextContent(noApp(APP))
})
