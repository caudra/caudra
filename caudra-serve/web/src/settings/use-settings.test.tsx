import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { useNodeSettings, type SettingsForm } from "@/headless/use-settings"
import { SELF_NODE } from "@/lib/node"
import { capabilitiesPath, schemaPath, settingsPath, type Envelope, type SettingField, type SettingsReply, type SettingsSchema } from "@/settings/api"
import { createAppStore, StoreContext } from "@/store"

const REVISION = "r1"
const SAVED_REVISION = "r2"
const PROJECT = "/srv/project"
const OUTSIDE = "The project's .caudra/caudra.toml leads outside the folders this node shares"
const AGENT = "web.user_agent"
const THEME = "ui.theme"

function field(key: string): SettingField {
  return {
    key, name: key, kind: "text", default: null, default_text: null, min: null, max: null, choices: [], env: null, env_overrides: true,
    description: "", secret: false, scope: "both", applies: "now",
  }
}

const SCHEMA: SettingsSchema = { version: 1, sections: [{ id: "web", title: "Web", tables: [{ path: [], docs: "", fields: [field(AGENT), field(THEME)] }] }] }
const envelope = (source: Envelope["source"]): Envelope => ({ stored: null, effective: null, source, locked_by: null, revision: REVISION, applies: "now", env_invalid: false })
const reply = (project: string | null): SettingsReply => ({
  revision: REVISION,
  project,
  settings: { [AGENT]: envelope("default"), [THEME]: envelope(project === null ? "default" : "project") },
})

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

/** The settings form of the server's own node, whose write waits for `written` to resolve, and whose project at
 * `PROJECT` answers `project`. */
async function mount({ written = Promise.resolve(), project = 200, patches = [] as string[] } = {}) {
  const current: { form: SettingsForm | null } = { form: null }
  const store = createAppStore({
    fetch: async (requested, init) => {
      if (requested === capabilitiesPath(SELF_NODE)) return Response.json({ version: 1, operations: ["settings.read", "settings.write"] })
      if (requested === schemaPath(SELF_NODE)) return Response.json(SCHEMA)
      if (requested === settingsPath(SELF_NODE, PROJECT)) {
        return project === 200 ? Response.json(reply(PROJECT)) : Response.json({ error: OUTSIDE, kind: "outside_roots" }, { status: project })
      }
      if (requested !== settingsPath(SELF_NODE)) return new Promise<Response>(() => undefined)
      if (init?.method !== "PATCH") return Response.json(reply(null))
      patches.push(String(init.body))
      await written
      return Response.json({ revision: SAVED_REVISION, changed: [{ key: AGENT, applies: "now" }] })
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  function Probe() {
    current.form = useNodeSettings(SELF_NODE, [])
    return null
  }
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<StoreContext.Provider value={store}><Probe /></StoreContext.Provider>))
  await settled()
  return () => current.form!
}

test("a save keeps every edit made while it was on its way", async () => {
  let respond = () => {}
  const form = await mount({ written: new Promise<void>((resolve) => { respond = resolve }) })
  act(() => form().edit(AGENT, { op: "set", input: "sent/1" }))

  let saving: Promise<void> = Promise.resolve()
  act(() => { saving = form().save() })
  act(() => form().edit(THEME, { op: "set", input: "light" }))
  await act(async () => {
    respond()
    await saving
  })

  expect(form().drafts).toEqual({ [THEME]: { op: "set", input: "light" } })
})

test("a draft changed again while its save was on its way stays", async () => {
  let respond = () => {}
  const form = await mount({ written: new Promise<void>((resolve) => { respond = resolve }) })
  act(() => form().edit(AGENT, { op: "set", input: "sent/1" }))

  let saving: Promise<void> = Promise.resolve()
  act(() => { saving = form().save() })
  act(() => form().edit(AGENT, { op: "set", input: "typed/2" }))
  await act(async () => {
    respond()
    await saving
  })

  expect(form().drafts).toEqual({ [AGENT]: { op: "set", input: "typed/2" } })
})

test("a chosen project shows where its file sets a value, and a refusal keeps the page", async () => {
  const form = await mount()

  act(() => form().chooseProject(PROJECT))
  await settled()

  const chosen = form().project
  expect(chosen?.state === "ready" && chosen.reply.settings[THEME]?.source).toBe("project")
  expect(form().view.state).toBe("ready")
})

test("a project the node will not read says why, and the global settings stay", async () => {
  const form = await mount({ project: 403 })

  act(() => form().chooseProject(PROJECT))
  await settled()

  expect(form().project).toEqual({ root: PROJECT, state: "failed", message: OUTSIDE })
  expect(form().view.state).toBe("ready")
})

test("a key edited back to the value the page read leaves no change to save", async () => {
  const patches: string[] = []
  const form = await mount({ patches })

  act(() => form().edit(AGENT, { op: "set", input: "typed" }))
  act(() => form().edit(AGENT, { op: "set", input: "" }))
  await act(() => form().save())

  expect(form().drafts).toEqual({})
  expect(patches).toEqual([])
})
