import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"

import { SecretsPage } from "#web/spaces/secrets-page"
import { pageAddress, pageNamed } from "#web/spaces/space-pages"
import { buttonNamed, changeElsewhere, choose, click, flush, menuOf, mount, pickFromMenu, shows, testId, testIds, type, unmount } from "#web/test/spaces"
import type { BrowserProfile } from "@/browser/schema"
import { ENV_READ_OPERATION, ENV_WRITE_OPERATION, envPath, type EnvReply, type SecretScope } from "@/env/api"
import { ACTIONS_FOR, ADD_SECRET, ALL_SESSIONS, DELETE, deleteSecretTitle, inSpace, LOADING_PROFILES, NO_PROFILES, PROFILES_FAILED, REPLACE, REPLACE_SECRET } from "@/env/text"
import { nodePrefix, SELF_NODE } from "@/lib/node"
import { capabilitiesPath } from "@/settings/api"
import { GENERAL, type SpaceId, type SpacesView } from "@/spaces/api"
import { scopedName } from "@/spaces/names"
import { alsoInside, countIn, fromSpace, moreElsewhere, SHARE_ITEM, TRY_AGAIN } from "@/spaces/text"
import { CAUDRA, CLIENT, NEW_SPACE, ONLY_GENERAL, RELEASE, spacesHub, TEST_SPACES, testItem, testStatus, TWO_RELEASES, unknownSpace, WITHOUT_CLIENT, type SpacesHub } from "@/test/spaces"

const TOKEN = "DEPLOY_TOKEN"
const VALUE = "rotated"
const ENV_PATH = envPath(SELF_NODE)
const SECRETS_PATH = `${ENV_PATH}/secrets`
const PROFILES_PATH = `${nodePrefix(SELF_NODE)}/browser/profiles`
const REVISION = "7"
const NEXT_REVISION = "8"
const SERVER_ERROR = 500
const EXPIRES_AT = Date.UTC(2100, 0, 1)
/** A space this browser does not know. */
const AWAY = "spc_01kd0000000000000000000009"
/** What the spaces hold once Client has a browser profile. */
const WORK_PROFILE = { revision: TEST_SPACES.revision, items: [testItem("browser_profile", "work", "work", { home: CLIENT })] }
const NO_SECRETS: EnvReply = { revision: REVISION, set: [], pass: [], host: [], remembered: [], space_secrets: [], session_secrets: [], lent: [] }

const sessionSecret = (name: string, session: string): EnvReply["session_secrets"][number] => ({ name, session_id: session, title: session, expires_at_ms: EXPIRES_AT, expired: false })
const profile = (name: string): BrowserProfile => ({ name, createdMs: 0, running: false, projects: [], filterLists: [], extensions: [] })

afterEach(() => {
  unmount()
  mock.restore()
})

/** Opens the page of the space `page`, or the one of every space for null, of a hub with the secrets `env` and the browser profiles that `profiles` answers. */
async function open(page: SpaceId | null, { env, profiles = () => Response.json([]), ...start }: Partial<SpacesHub> & { env?: Partial<EnvReply>; profiles?: () => Response | Promise<Response> } = {}) {
  spyOn(globalThis, "fetch").mockImplementation((async (path: string) => (path === PROFILES_PATH ? profiles() : new Promise<Response>(() => undefined))) as unknown as typeof globalThis.fetch)
  const hub = spacesHub({
    answers: { [capabilitiesPath(SELF_NODE)]: { version: 1, operations: [ENV_READ_OPERATION, ENV_WRITE_OPERATION] }, [ENV_PATH]: { ...NO_SECRETS, ...env } },
    write: () => Response.json({ revision: NEXT_REVISION }),
    ...start,
  })
  const { store } = await mount(hub, <SecretsPage />, { at: pageAddress(pageNamed("secrets"), page) })
  await act(async () => store.getState().refreshSpaceItems())
  await flush()
  return { hub, store }
}

/** What each row calls its secret, and what it says of the sessions that get it. */
const secrets = () => testIds("env-secret").map((row) => [row.dataset.name, (testId("item-place", row) ?? testId("env-secret-scope", row))?.textContent ?? ""])
const profiles = () => testIds("browser-profile").map((row) => [row.dataset.name, testId("item-place", row)?.textContent ?? ""])
const menu = (row: number) => testIds("env-secret-menu")[row]!
const dialogTitle = () => document.querySelector("[role=dialog] h2, [role=alertdialog] h2")?.textContent

test("a secret that several spaces saved under one name has a row for each, which replaces and deletes that one", async () => {
  /** Where React reports rows that share a key. */
  const errors = spyOn(console, "error")
  const { hub } = await open(null, {
    view: TWO_RELEASES,
    env: { remembered: [{ name: TOKEN }], space_secrets: [{ name: TOKEN, space: AWAY, path: "Away" }, { name: TOKEN, space: RELEASE, path: "Old/Release" }, { name: TOKEN, space: NEW_SPACE, path: "Old/Release" }] },
  })
  expect(secrets()).toEqual([[TOKEN, "General"], [TOKEN, inSpace(ALL_SESSIONS, "Away")], [TOKEN, "Caudra/Release"], [TOKEN, "Client/Release"]])
  expect(testIds("env-secret-menu").map((each) => each.getAttribute("aria-label"))).toEqual(["General", "Away", "Caudra/Release", "Client/Release"].map((space) => inSpace(ACTIONS_FOR(TOKEN), space)))

  await pickFromMenu(menu(3), REPLACE)
  expect(dialogTitle()).toBe(inSpace(REPLACE_SECRET, "Client/Release"))
  await type(testId("env-secret-value"), VALUE)
  await click(testId("env-secret-save"))
  await pickFromMenu(menu(2), DELETE)
  expect(dialogTitle()).toBe(deleteSecretTitle(TOKEN, "Caudra/Release"))
  await click(testId("env-secret-delete-confirm"))

  expect(hub.sent.map(({ method, path, body }) => [method, path, body])).toEqual([
    ["POST", SECRETS_PATH, { name: TOKEN, value: VALUE, scope: { space: NEW_SPACE }, replace: false }],
    ["DELETE", SECRETS_PATH, { name: TOKEN, scope: { space: RELEASE } }],
  ])
  expect(await menuOf(menu(2))).toEqual([REPLACE, SHARE_ITEM, DELETE])
  expect(errors.mock.calls.filter(([said]) => String(said).includes("same key"))).toEqual([])
})

test("a space has its secrets and browser profiles, those shared with it, and the secrets of its sessions", async () => {
  const shared = { home: CLIENT, shared: [{ space: CAUDRA, access: "use" as const }] }
  const { store } = await open(CAUDRA, {
    env: {
      remembered: [{ name: "GENERAL_KEY" }],
      space_secrets: [{ name: "CLIENT_KEY", space: CLIENT, path: "Client" }, { name: "RELEASE_KEY", space: RELEASE, path: "Caudra/Release" }, { name: "CAUDRA_KEY", space: CAUDRA, path: "Caudra" }],
      session_secrets: [sessionSecret("SHIP_KEY", "s-release"), sessionSecret("PLAN_KEY", "s-caudra"), sessionSecret("LOST_KEY", "s-unknown")],
    },
    profiles: () => Response.json(["general", "client", "release", "caudra"].map(profile)),
    items: { revision: TEST_SPACES.revision, items: [
      testItem("secret", scopedName(CLIENT, "CLIENT_KEY"), "CLIENT_KEY", shared), testItem("browser_profile", "client", "client", shared),
      testItem("browser_profile", "release", "release", { home: RELEASE }), testItem("browser_profile", "caudra", "caudra", { home: CAUDRA }),
    ] },
  })
  await act(async () => store.setState({ statuses: { "s-release": testStatus("s-release", "idle", RELEASE), "s-caudra": testStatus("s-caudra", "idle", CAUDRA) } }))

  expect(secrets()).toEqual([["CAUDRA_KEY", ""], ["CLIENT_KEY", fromSpace("Client", "use")], ["PLAN_KEY", "s-caudra"]])
  expect(profiles()).toEqual([["caudra", ""], ["client", fromSpace("Client", "use")]])
  expect(testId("page-foot")?.textContent).toBe(`${alsoInside("Caudra")} ${countIn(3, "Release")}${moreElsewhere(3)}`)

  await click(testId("page-foot-inside")!.querySelector("a"))
  expect([secrets(), profiles()]).toEqual([[["RELEASE_KEY", ""], ["SHIP_KEY", "s-release"]], [["release", ""]]])
})

test("secrets that could not be read are read again when asked", async () => {
  const { hub } = await open(CLIENT, { down: [ENV_PATH], env: { space_secrets: [{ name: TOKEN, space: CLIENT, path: "Client" }] } })
  expect([shows("env-unreadable"), secrets()]).toEqual([true, []])

  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  expect([shows("env-unreadable"), secrets()]).toEqual([false, [[TOKEN, ""]]])
})

test("browser profiles say that they load and that this failed, and are read again when asked", async () => {
  const slow = Promise.withResolvers<void>()
  let answer = () => slow.promise.then(() => new Response("down", { status: SERVER_ERROR }))
  await open(CLIENT, { env: { space_secrets: [{ name: TOKEN, space: CLIENT, path: "Client" }] }, profiles: () => answer(), items: WORK_PROFILE })
  expect([testId("browser-profiles")!.textContent!.includes(LOADING_PROFILES), secrets().length]).toEqual([true, 1])

  await act(async () => slow.resolve())
  await flush()
  expect(testId("browser-profiles-failed")?.textContent).toContain(PROFILES_FAILED)
  answer = async () => Response.json([profile("work")])
  await click(buttonNamed(TRY_AGAIN))
  expect([shows("browser-profiles-failed"), profiles()]).toEqual([false, [["work", ""]]])
})

test("a browser profile made elsewhere joins the list", async () => {
  const names: string[] = []
  const { hub, store } = await open(CLIENT, { profiles: () => Response.json(names.map(profile)) })
  expect(testId("browser-profiles")?.textContent).toContain(NO_PROFILES)

  names.push("work")
  hub.items = WORK_PROFILE
  await act(async () => store.getState().refreshSpaceItems())
  await flush()
  expect(profiles()).toEqual([["work", ""]])
})

test("the secrets of a space that is deleted elsewhere are listed where they went", async () => {
  const { hub, store } = await open(null, { env: { space_secrets: [{ name: TOKEN, space: CLIENT, path: "Client" }] } })
  expect(secrets()).toEqual([[TOKEN, "Client"]])

  hub.answers[ENV_PATH] = { ...NO_SECRETS, remembered: [{ name: TOKEN }] }
  await changeElsewhere(hub, store, WITHOUT_CLIENT)
  expect(secrets()).toEqual([[TOKEN, "General"]])
})

test.each<[string, SpacesView, SpaceId | null, string | null, SecretScope, string | null]>([
  ["General while it is the only space", ONLY_GENERAL, null, null, "remembered", null],
  ["General from the page of every space", TEST_SPACES, null, null, "remembered", null],
  ["the space picked on the page of every space", TEST_SPACES, null, "Client", { space: CLIENT }, null],
  ["General from its own page", TEST_SPACES, GENERAL, null, "remembered", "General"],
  ["the space whose page is open", TEST_SPACES, CLIENT, null, { space: CLIENT }, "Client"],
])("a new secret goes to %s", async (_, view, page, picked, scope, named) => {
  const { hub } = await open(page, { view })
  await click(testId("env-secret-add"))
  expect([dialogTitle(), shows("new-thing-space")]).toEqual([inSpace(ADD_SECRET, named), page === null && view !== ONLY_GENERAL])

  if (picked) await choose(testId("new-thing-space"), picked)
  await type(testId("env-secret-name"), TOKEN)
  await type(testId("env-secret-value"), VALUE)
  await click(testId("env-secret-save"))
  expect(hub.sent.map(({ body }) => body)).toEqual([{ name: TOKEN, value: VALUE, scope, replace: false }])
})

test("a secret that the server refuses for its space says why in the form, which stays open", async () => {
  await open(CLIENT, { write: () => unknownSpace(CLIENT) })
  await click(testId("env-secret-add"))
  await type(testId("env-secret-name"), TOKEN)
  await type(testId("env-secret-value"), VALUE)
  await click(testId("env-secret-save"))

  expect(testId("env-secret-failed")?.textContent).toBe(((await unknownSpace(CLIENT).json()) as { error: string }).error)
})

test("a change that follows another before the page read them again goes against what the first one answered", async () => {
  const { hub } = await open(null, { env: { remembered: [{ name: TOKEN }] } })
  hub.answers = {}
  for (let change = 0; change < 2; change++) {
    await pickFromMenu(menu(0), DELETE)
    await click(testId("env-secret-delete-confirm"))
  }

  expect(hub.sent.map(({ revision }) => revision)).toEqual([REVISION, NEXT_REVISION].map((revision) => `"${revision}"`))
})
