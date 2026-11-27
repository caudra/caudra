import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { BrowserProfile, BrowserStatus } from "@/browser/schema"
import { Refused } from "@/lib/api"
import { NEW_PROFILE, PROFILE_NAME, PROJECT_PROFILE, ProfilePicker } from "./profile-picker"

const WORK: BrowserProfile = { name: "work", createdMs: 1, running: false, projects: [] }
const CREATED = "testing"
const INVALID = "A profile name uses only lowercase letters, digits, - and _"
const STATUS = {} as BrowserStatus

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function mount(profile: string | null, createProfile = async (name: string) => ({ ...WORK, name })) {
  const client = {
    profiles: mock(async () => [WORK]),
    createProfile: mock(createProfile),
    useProfile: mock(async (_name: string | null) => STATUS),
  }
  const chosen = mock(() => undefined)
  const setError = mock((_error: string | null) => undefined)
  const host = document.createElement("div")
  document.body.append(host)
  const root = createRoot(host)
  mounted.push(root)
  await act(async () => root.render(<ProfilePicker profile={profile} client={client} chosen={chosen} setError={setError} />))
  await act(async () =>
    document.querySelector('[data-testid="browser-profile"]')!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 }))
  )
  return { client, chosen, setError }
}

function menuItem(name: string) {
  return [...document.querySelectorAll<HTMLElement>('[role="menuitemradio"], [role="menuitem"]')].find((node) => node.textContent === name)!
}

const select = (item: HTMLElement) =>
  act(async () => item.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" })))

async function createNamed(name: string) {
  await select(menuItem(NEW_PROFILE))
  const field = document.querySelector<HTMLInputElement>(`[aria-label="${PROFILE_NAME}"]`)!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, name)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => document.querySelector<HTMLFormElement>('[data-testid="browser-new-profile"]')!.requestSubmit())
}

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

  await createNamed(CREATED)

  expect(client.createProfile).toHaveBeenCalledWith(CREATED)
  expect(client.useProfile).toHaveBeenCalledWith(CREATED)
  expect(chosen).toHaveBeenCalledTimes(1)
  expect(document.querySelector('[data-testid="browser-new-profile"]')).toBeNull()
})

test("a name the server refuses stays in the dialog with its reason", async () => {
  const { client } = await mount(null, async () => {
    throw new Refused(INVALID, 400)
  })

  await createNamed(CREATED)

  expect(document.querySelector('[role="alert"]')?.textContent).toBe(INVALID)
  expect(client.useProfile).not.toHaveBeenCalled()
})
