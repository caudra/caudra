import { expect, test } from "bun:test"

import {
  PRELOAD_ERROR,
  RELOAD_COOLDOWN_MS,
  RELOADED_KEY,
  recoverStaleBuild,
  reloadIfStale,
  servedBuild,
  type StaleBuildDeps,
} from "#web/lib/stale-build"

const PAGE_BUILD = "a".repeat(64)
const NEW_BUILD = "b".repeat(64)
const NOW = 1_000_000
const NOT_FOUND = 404
/** Enough turns of the event loop for a reload to settle. */
const TURNS = 10

function page(build: string): string {
  return `<head><meta property="csp-nonce" nonce="n" />\n    <meta name="caudra-web-ui" content="${build}" /></head>`
}

function staleBuild(answer: () => Promise<Response>, overrides: Partial<StaleBuildDeps> = {}) {
  const stored = new Map<string, string>()
  const reloads: number[] = []
  const deps: StaleBuildDeps = {
    target: new EventTarget(),
    fetch: answer,
    storage: { getItem: (key) => stored.get(key) ?? null, setItem: (key, value) => void stored.set(key, value) },
    now: () => NOW,
    reload: () => void reloads.push(NOW),
    pageBuild: PAGE_BUILD,
    ...overrides,
  }
  return { deps, stored, reloads }
}

const turn = () => new Promise((resolve) => setTimeout(resolve, 0))
const serving = (build: string) => async () => new Response(page(build))

test.each<[string, string, string | null]>([
  ["a build", page(NEW_BUILD), NEW_BUILD],
  ["no meta", "<head></head>", null],
  ["the placeholder", page("__CAUDRA_WEB_UI_BUILD__"), null],
  ["an empty build", page(""), null],
])("a page with %s names its build", (_, html, build) => {
  expect(servedBuild(html)).toBe(build)
})

test("a page the server now serves from another build reloads once, and marks when", async () => {
  const { deps, stored, reloads } = staleBuild(serving(NEW_BUILD))

  expect(await reloadIfStale(deps)).toBe(true)
  expect(reloads).toEqual([NOW])
  expect(stored.get(RELOADED_KEY)).toBe(String(NOW))
})

test.each<[string, () => Promise<Response>, Partial<StaleBuildDeps>]>([
  ["the server serves the page's own build", serving(PAGE_BUILD), {}],
  ["the server is unreachable", () => Promise.reject(new TypeError("Failed to fetch")), {}],
  ["the server answers an error", async () => new Response(page(NEW_BUILD), { status: NOT_FOUND }), {}],
  ["the served page names no build", async () => new Response("<head></head>"), {}],
  ["the page names no build", serving(NEW_BUILD), { pageBuild: null }],
])("a page stays when %s", async (_, answer, overrides) => {
  const { deps, reloads } = staleBuild(answer, overrides)

  expect(await reloadIfStale(deps)).toBe(false)
  expect(reloads).toEqual([])
})

test.each<[string, number, boolean]>([
  ["within the cooldown", NOW - RELOAD_COOLDOWN_MS + 1, false],
  ["after the cooldown", NOW - RELOAD_COOLDOWN_MS, true],
])("a page that reloaded for a stale build %s reloads again: %p", async (_, reloadedAt, reloads) => {
  const { deps, stored } = staleBuild(serving(NEW_BUILD))
  stored.set(RELOADED_KEY, String(reloadedAt))

  expect(await reloadIfStale(deps)).toBe(reloads)
})

test("a failed lazy import checks the served build", async () => {
  const { deps, reloads } = staleBuild(serving(NEW_BUILD))
  recoverStaleBuild(deps)

  ;(deps.target as EventTarget).dispatchEvent(new Event(PRELOAD_ERROR))
  for (let turns = 0; turns < TURNS && reloads.length === 0; turns++) await turn()

  expect(reloads).toEqual([NOW])
})
