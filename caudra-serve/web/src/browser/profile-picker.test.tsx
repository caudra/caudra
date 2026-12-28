import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"

import { changeElsewhere, choose, mount as mountOn, saidOfNewHome, shows, testId, unmount } from "#web/test/spaces"
import type { BrowserExtension, BrowserProfile, BrowserStatus, CookieReport, DomainCookies } from "@/browser/schema"
import { inSpace } from "@/env/text"
import { Refused } from "@/lib/api"
import { SELF_NODE } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import type { SpaceId } from "@/spaces/api"
import { SPACE_GONE } from "@/spaces/text"
import { CLIENT, ONLY_GENERAL, RELEASE, spacesHub, TEST_SPACES, testMachine, WITHOUT_CLIENT } from "@/test/spaces"
import {
  FILTER_LIST_SOURCE, FILTER_LISTS, NEW_PROFILE, NO_FILTER_LISTS, PROFILE_NAME, PROJECT_PROFILE, ProfilePicker,
} from "./profile-picker"
import { EXTENSION_DIRECTORY, EXTENSIONS, NO_EXTENSIONS } from "./profile-extensions"
import { COOKIE_COUNTS, COOKIE_DOMAINS, COOKIE_SOURCE, IMPORT, IMPORT_COOKIES, PREVIEW } from "./profile-cookies"

const WORK: BrowserProfile = { name: "work", createdMs: 1, running: false, projects: [], filterLists: [], extensions: [] }
const CREATED = "testing"
const INVALID = "A profile name uses only lowercase letters, digits, - and _"
const LIST_URL = "https://lists.example/ads.txt"
const FTP_LIST = "ftp://lists.example/ads.txt"
const LIST_INVALID = "A filter list is easylist, easyprivacy, an http(s) URL, or an absolute path"
const STATUS = {} as BrowserStatus
const MARKER_DIR = "/home/ada/extensions/marker"
const GONE_DIR = "/home/ada/extensions/gone"
const MARKER: BrowserExtension = { path: MARKER_DIR, name: "Marker", version: "1.2", error: null }
const GONE: BrowserExtension = { path: GONE_DIR, name: null, version: null, error: `no extension directory ${GONE_DIR}` }
const OLD_MANIFEST = `${MARKER_DIR} is a Manifest V2 extension; the browser runs only Manifest V3`
const CHROME_DIR = "/home/ada/.config/google-chrome/Default"
const KEPT = "example.com"
const EMPTY = "example.org"
const DROPPED = "example.net"
const NO_KEY = "Skipped 3 encrypted cookies: the Secret Service gave no key"
const NOT_A_STORE = `${CHROME_DIR} is not a cookie store, a cookies.txt or a JSON export`
const counts = (domain: string, cookies: number): DomainCookies =>
  ({ domain, cookies, expired: 0, undecryptable: 0, unsupported: 0, refused: 0 })
const PREVIEWED: CookieReport = {
  format: "chrome",
  domains: [{ ...counts(KEPT, 12), expired: 2, undecryptable: 3 }, counts(EMPTY, 0), counts(DROPPED, 4)],
  notes: [NO_KEY],
}
const IMPORTED: CookieReport = { format: "chrome", domains: [{ ...counts(KEPT, 11), refused: 1 }], notes: [] }
const FOLLOWS = testMachine([], { spaces: { confirmed: TEST_SPACES.revision, blocked: null } })
const APART = testMachine([], { spaces: { confirmed: null, blocked: "gpu has spaces of its own." } })

afterEach(unmount)

async function mount(
  profile: string | null,
  createProfile = async (name: string, _space?: SpaceId) => ({ ...WORK, name }),
  {
    filterLists = [] as string[],
    setFilterLists = async (name: string, lists: string[]) => ({ ...WORK, name, filterLists: lists }),
    extensions = [] as BrowserExtension[],
    setExtensions = async (name: string, directories: string[]) =>
      ({ ...WORK, name, extensions: directories.map((path) => (path === MARKER_DIR ? MARKER : { ...GONE, path })) }),
    previewCookies = async (_from: string, _domains: string[]) => PREVIEWED,
    view = ONLY_GENERAL,
    picked = null as SpaceId | null,
    machine = null as LinkedNode | null,
  } = {},
) {
  const client = {
    profiles: mock(async () => [WORK]),
    createProfile: mock(createProfile),
    useProfile: mock(async (_name: string | null) => STATUS),
    setFilterLists: mock(setFilterLists),
    setExtensions: mock(setExtensions),
    previewCookies: mock(previewCookies),
    importCookies: mock(async (_from: string, _domains: string[], _declined: string[]) => IMPORTED),
  }
  const chosen = mock(() => undefined)
  const setError = mock((_error: string | null) => undefined)
  const hub = spacesHub({ view })
  const { store } = await mountOn(
    hub,
    <ProfilePicker node={machine?.id ?? SELF_NODE} profile={profile} filterLists={filterLists} extensions={extensions} client={client} chosen={chosen} setError={setError} />,
    { nodes: machine ? [machine] : [] },
  )
  await act(async () => store.getState().pickSpace(picked))
  await act(async () =>
    document.querySelector('[data-testid="browser-profile"]')!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 }))
  )
  return { client, chosen, setError, hub, store }
}

function menuItem(name: string) {
  return [...document.querySelectorAll<HTMLElement>('[role="menuitemradio"], [role="menuitem"]')].find((node) => node.textContent === name)!
}

const select = (item: HTMLElement) =>
  act(async () => item.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" })))

/** Opens the form of a new profile, names it `name` and picks `space` for it. */
async function nameNew(name: string, space: string | null = null) {
  await select(menuItem(`${NEW_PROFILE}…`))
  await type(PROFILE_NAME, name)
  if (space !== null) await choose(testId("new-thing-space"), space)
}

const create = () => act(async () => (testId("browser-new-profile") as HTMLFormElement).requestSubmit())

function button(name: string) {
  return [...document.querySelectorAll<HTMLButtonElement>("button")].find(
    (node) => node.textContent === name || node.getAttribute("aria-label") === name
  )
}

const press = (name: string) => act(async () => button(name)!.click())

const openFilterLists = () => select(menuItem(`${FILTER_LISTS}…`))

async function addSource(source: string) {
  const field = document.querySelector<HTMLInputElement>(`[aria-label="${FILTER_LIST_SOURCE}"]`)!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, source)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => document.querySelector<HTMLFormElement>('[data-testid="browser-filter-lists"]')!.requestSubmit())
}

const shownLists = () =>
  [...document.querySelectorAll(`[aria-label="${FILTER_LISTS}"] li`)].map((item) => item.textContent)

test("a named profile adds a preset and a URL, then removes the preset", async () => {
  const { client } = await mount(WORK.name)
  await openFilterLists()

  expect(document.querySelector('[data-testid="browser-filter-lists"]')?.textContent).toContain(NO_FILTER_LISTS)
  await press("EasyList")
  await addSource(LIST_URL)
  await press("Remove EasyList")

  expect(client.setFilterLists.mock.calls).toEqual([
    [WORK.name, ["easylist"]],
    [WORK.name, ["easylist", LIST_URL]],
    [WORK.name, [LIST_URL]],
  ])
  expect(shownLists()).toEqual([LIST_URL])
  expect(button("EasyList")).toBeDefined()
})

test("a list the server refuses stays in the field with its reason", async () => {
  await mount(WORK.name, undefined, {
    setFilterLists: async () => {
      throw new Refused(LIST_INVALID, 422)
    },
  })
  await openFilterLists()

  await addSource(FTP_LIST)

  expect(document.querySelector('[role="alert"]')?.textContent).toBe(LIST_INVALID)
  expect(document.querySelector<HTMLInputElement>(`[aria-label="${FILTER_LIST_SOURCE}"]`)?.value).toBe(FTP_LIST)
})

test("the project's own profile shows the configured lists without changing them", async () => {
  const { client } = await mount(null, undefined, { filterLists: ["easyprivacy", LIST_URL] })
  await openFilterLists()

  expect(shownLists()).toEqual(["EasyPrivacy", LIST_URL])
  expect(document.querySelector(`[aria-label="${FILTER_LIST_SOURCE}"]`)).toBeNull()
  expect(button("Remove EasyPrivacy")).toBeUndefined()
  expect(client.setFilterLists).not.toHaveBeenCalled()
})

const openExtensions = () => select(menuItem(`${EXTENSIONS}…`))

async function addDirectory(directory: string) {
  const field = document.querySelector<HTMLInputElement>(`[aria-label="${EXTENSION_DIRECTORY}"]`)!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, directory)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => document.querySelector<HTMLFormElement>('[data-testid="browser-extensions"]')!.requestSubmit())
}

const shownExtensions = () =>
  [...document.querySelectorAll(`[aria-label="${EXTENSIONS}"] li`)].map((item) => item.textContent)

test("a named profile adds an extension directory, shows its manifest, then removes it", async () => {
  const { client } = await mount(WORK.name)
  await openExtensions()

  expect(document.querySelector('[data-testid="browser-extensions"]')?.textContent).toContain(NO_EXTENSIONS)
  await addDirectory(MARKER_DIR)
  expect(shownExtensions()).toEqual([`Marker 1.2${MARKER_DIR}`])
  await press("Remove Marker")

  expect(client.setExtensions.mock.calls).toEqual([
    [WORK.name, [MARKER_DIR]],
    [WORK.name, []],
  ])
  expect(shownExtensions()).toEqual([])
})

test("a directory the server refuses stays in the field with its reason", async () => {
  await mount(WORK.name, undefined, {
    setExtensions: async () => {
      throw new Refused(OLD_MANIFEST, 422)
    },
  })
  await openExtensions()

  await addDirectory(MARKER_DIR)

  expect(document.querySelector('[role="alert"]')?.textContent).toBe(OLD_MANIFEST)
  expect(document.querySelector<HTMLInputElement>(`[aria-label="${EXTENSION_DIRECTORY}"]`)?.value).toBe(MARKER_DIR)
})

test("the project's own profile shows the configured extensions and why one no longer loads, without changing them", async () => {
  const { client } = await mount(null, undefined, { extensions: [MARKER, GONE] })
  await openExtensions()

  expect(shownExtensions()).toEqual([`Marker 1.2${MARKER_DIR}`, `${GONE_DIR}${GONE_DIR}${GONE.error}`])
  expect(document.querySelector(`[aria-label="${EXTENSION_DIRECTORY}"]`)).toBeNull()
  expect(button("Remove Marker")).toBeUndefined()
  expect(client.setExtensions).not.toHaveBeenCalled()
})

async function type(label: string, text: string) {
  const field = document.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`)!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, text)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

async function previewCookies() {
  await select(menuItem(`${IMPORT_COOKIES}…`))
  await type(COOKIE_SOURCE, CHROME_DIR)
  await type(COOKIE_DOMAINS, `${KEPT}, ${EMPTY} ${DROPPED}`)
  await press(PREVIEW)
}

const domainBox = (domain: string) =>
  [...document.querySelectorAll<HTMLLabelElement>(`[aria-label="${COOKIE_COUNTS}"] label`)]
    .find((label) => label.textContent?.startsWith(`${domain}:`))!.querySelector("input")!

const shownCookies = () =>
  [...document.querySelectorAll(`[aria-label="${COOKIE_COUNTS}"] li`)].map((item) => item.textContent)

test("a cookie import previews the counts, then imports only the domains left ticked", async () => {
  const { client } = await mount(WORK.name)

  await previewCookies()
  expect(shownCookies()).toEqual([
    `${KEPT}: 12 cookies to import (skipped 2 expired, 3 undecryptable)`,
    `${EMPTY}: 0 cookies to import`,
    `${DROPPED}: 4 cookies to import`,
  ])
  expect(document.querySelector('[data-testid="browser-cookies"]')?.textContent).toContain(NO_KEY)
  expect(domainBox(EMPTY).disabled).toBe(true)
  expect(client.importCookies).not.toHaveBeenCalled()
  await act(async () => domainBox(DROPPED).click())
  await press(IMPORT)

  expect(client.previewCookies.mock.calls).toEqual([[CHROME_DIR, [KEPT, EMPTY, DROPPED]]])
  expect(client.importCookies.mock.calls).toEqual([[CHROME_DIR, [KEPT], [EMPTY, DROPPED]]])
  expect(shownCookies()).toEqual([`${KEPT}: 11 cookies imported (skipped 1 refused by the browser)`])
})

test("changing the source after a preview asks for a new one before importing", async () => {
  const { client } = await mount(null)

  await previewCookies()
  await type(COOKIE_SOURCE, `${CHROME_DIR}/Cookies`)

  expect(shownCookies()).toEqual([])
  expect(button(PREVIEW)).toBeDefined()
  expect(button(IMPORT)).toBeUndefined()
  expect(client.importCookies).not.toHaveBeenCalled()
})

test("a source the server refuses stays in the dialog with its reason", async () => {
  const { client } = await mount(WORK.name, undefined, {
    previewCookies: async () => {
      throw new Refused(NOT_A_STORE, 422)
    },
  })

  await previewCookies()

  expect(document.querySelector('[role="alert"]')?.textContent).toBe(NOT_A_STORE)
  expect(document.querySelector<HTMLInputElement>(`[aria-label="${COOKIE_SOURCE}"]`)?.value).toBe(CHROME_DIR)
  expect(client.importCookies).not.toHaveBeenCalled()
})

test("the menu lists the named profiles and checks the one the project uses", async () => {
  await mount(WORK.name)

  expect(menuItem(PROJECT_PROFILE).getAttribute("aria-checked")).toBe("false")
  expect(menuItem(WORK.name).getAttribute("aria-checked")).toBe("true")
})

test.each([
  [null, WORK.name, WORK.name],
  [WORK.name, PROJECT_PROFILE, null],
])("a project on %p switches to %p", async (profile, label, expected) => {
  const { client, chosen } = await mount(profile)

  await select(menuItem(label))

  expect(client.useProfile).toHaveBeenCalledWith(expected)
  expect(chosen).toHaveBeenCalledTimes(1)
})

test("choosing the profile in use changes nothing", async () => {
  const { client, chosen } = await mount(WORK.name)

  await select(menuItem(WORK.name))

  expect(client.useProfile).not.toHaveBeenCalled()
  expect(chosen).not.toHaveBeenCalled()
})

test("a new profile is made and then used", async () => {
  const { client, chosen } = await mount(null)

  await nameNew(CREATED)
  await create()

  expect(client.createProfile).toHaveBeenCalledWith(CREATED, undefined)
  expect(client.useProfile).toHaveBeenCalledWith(CREATED)
  expect(chosen).toHaveBeenCalledTimes(1)
  expect(document.querySelector('[data-testid="browser-new-profile"]')).toBeNull()
})

test("a name the server refuses stays in the dialog with its reason", async () => {
  const { client } = await mount(null, async () => {
    throw new Refused(INVALID, 400)
  })

  await nameNew(CREATED)
  await create()

  expect(document.querySelector('[role="alert"]')?.textContent).toBe(INVALID)
  expect(client.useProfile).not.toHaveBeenCalled()
})

test.each<[string, Parameters<typeof mount>[2], string | null, string | null, SpaceId | undefined]>([
  ["asks for its space while the sidebar shows every space", { view: TEST_SPACES }, null, "Client", CLIENT],
  ["goes to the space that the sidebar shows", { view: TEST_SPACES, picked: RELEASE }, "Caudra / Release", null, RELEASE],
  ["asks for a space on a linked machine that follows the spaces of the hub", { view: TEST_SPACES, machine: FOLLOWS }, null, "Client", CLIENT],
  ["goes to General on a machine with spaces of its own", { view: TEST_SPACES, picked: RELEASE, machine: APART }, "General", null, undefined],
  ["names no space while there is only General", {}, null, null, undefined],
])("a new profile %s", async (_, spaces, named, picks, space) => {
  const { client } = await mount(null, undefined, spaces)

  await nameNew(CREATED, picks)
  expect([document.querySelector("[role=dialog] h2")?.textContent, shows("new-thing-space")]).toEqual([inSpace(NEW_PROFILE, named), picks !== null])
  await create()

  expect(client.createProfile.mock.calls).toEqual([[CREATED, space]])
})

test("no profile is made in a space that is deleted while the form has it", async () => {
  const { hub, store } = await mount(null, undefined, { view: TEST_SPACES })
  await nameNew(CREATED, "Client")
  await changeElsewhere(hub, store, WITHOUT_CLIENT)

  expect(saidOfNewHome(document.querySelector('[data-testid="browser-new-profile"] [type="submit"]'))).toEqual([SPACE_GONE, true])
})
