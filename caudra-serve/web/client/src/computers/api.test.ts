import { expect, test } from "bun:test"

import { ADMIN_PROTOCOL, computerRefusal, computersApi, computersPath, INITIAL_HOME_PROTOCOL, LAUNCH_PROTOCOL, OUTDATED } from "@/computers/api"
import type { TokenStorage } from "@/store/shell"
import { testNodeId } from "@/test/ids"

const LINKED = testNodeId("linked")
const STORAGE: TokenStorage = { getItem: () => null, setItem: () => {}, removeItem: () => {} }
const IMAGE = {
  id: "desktop-ubuntu", ref: "ghcr.io/caudra/computer-desktop-ubuntu:latest", digest: null, title: "Ubuntu desktop",
  description: "Ubuntu 24.04 with XFCE, Chromium, a terminal and a text editor, shared over VNC", desktop: true, arch: ["amd64"], size_bytes: 1071830139,
}
const COMPUTER = {
  name: "dev", id: "cmp_dev", image: IMAGE.ref, image_id: IMAGE.id, image_digest: null, state: "running",
  cpus: 2, memory_mib: 4096, disk_gib: 16, network: "public", project: null, created_by: "user", created_ms: 1, used_ms: 2,
  capabilities: { desktop: true, a11y: true, user: "ubuntu" }, desktop: { state: "ready" },
} as const
const DOWNLOAD = "https://example.test/kernel"
const MISSING = { status: 404 }

function node(body: unknown) {
  return computersApi(async () => Response.json(body), STORAGE, LINKED)
}

test("an older node lists computers and returns their details without size support", async () => {
  const expected = { ...COMPUTER, next_start: null, revision: 0, capabilities: { ...COMPUTER.capabilities, resize: false } }
  expect(await node([COMPUTER]).list()).toEqual([expected])
  expect(await node(COMPUTER).start(COMPUTER.name)).toEqual(expected)
  const current = { ...COMPUTER, next_start: null, revision: 0 }
  expect(await node([current]).list()).toEqual([current])
})

test("a catalog without availability never promises a local image", async () => {
  expect(await node([IMAGE]).images()).toEqual([{ ...IMAGE, availability: "download" }])
})

test("an older node reports kernel status without failed creates or byte counts", async () => {
  const installed = { installed: true, install: { state: "idle" } } as const
  expect(await node(installed).runtime()).toEqual({ ...installed, failed: [] })
  const downloading = { installed: false, download: DOWNLOAD, install: { state: "downloading" } }
  expect(await node(downloading).install()).toEqual({
    ...downloading, failed: [], install: { state: "downloading", progress: { phase: "downloading", done_bytes: 0, total_bytes: null, bytes_per_second: null, seconds_left: null } },
  })
})

test("a failure is dismissed by its own id, and an older node's failures name none", async () => {
  const sent: string[] = []
  const api = computersApi(async (input, init) => {
    sent.push(`${init?.method} ${String(input)}`)
    return new Response(null, { status: 204 })
  }, STORAGE, LINKED)
  await api.dismissFailed("pc_failed")
  expect(sent).toEqual([`DELETE ${computersPath(LINKED)}/runtime/failed/pc_failed`])
  const failure = { name: COMPUTER.name, image: IMAGE.id, error: "it failed", downloaded: false }
  expect((await node({ installed: true, install: { state: "idle" }, failed: [failure] }).runtime()).failed).toEqual([failure])
})

test("missing size and archive routes mean an outdated node, not a missing computer", async () => {
  const old = computersApi(async () => new Response(null, MISSING), STORAGE, LINKED)
  const plan = await old.planSize(COMPUTER.name, COMPUTER.id, { cpus: 4 }).catch(computerRefusal)
  const archive = await old.inspect("/tmp/image.tar").catch(computerRefusal)
  expect(plan).toMatchObject({ reason: OUTDATED })
  expect(archive).toMatchObject({ reason: OUTDATED })
  const refusal = { error: "computer not found", reason: "not_found" }
  const current = computersApi(async () => Response.json(refusal, MISSING), STORAGE, LINKED)
  expect(await current.planSize(COMPUTER.name, COMPUTER.id, { cpus: 4 }).catch(computerRefusal)).toEqual(refusal)
})

const TEMPLATES = `${computersPath(LINKED)}/_templates`
const TEMPLATE = { id: "cmp_draft", name: "web-dev", current: null, revision: 2, created_ms: 1, systems: [], source: "local" as const, mirrors: [] }

test.each([400, 404, 405])("a node that answers %i for templates is too old for them", async (status) => {
  const old = computersApi(async () => Response.json({ error: "no computer named _templates", reason: "not_found" }, { status }), STORAGE, LINKED)
  expect(await old.templates()).toEqual({ state: "outdated" })
})

test("templates in another protocol are read as an outdated node, never guessed at", async () => {
  expect(await node({ protocol: 2, supported: true, templates: [TEMPLATE] }).templates()).toEqual({ state: "outdated" })
  expect(await node({ protocol: 1, supported: false, templates: [] }).templates()).toEqual({ state: "unsupported" })
  expect(await node({ protocol: 1, supported: true, templates: [TEMPLATE] }).templates()).toEqual({ state: "ready", templates: [TEMPLATE], launches: false, initialHome: false, admin: false })
})

test.each([
  [undefined, false],
  [LAUNCH_PROTOCOL, true],
  [LAUNCH_PROTOCOL + 1, false],
])("a node naming launch protocol %p starts disposables and clones: %p", async (launches, supported) => {
  expect(await node({ protocol: 1, supported: true, launches, templates: [] }).templates()).toEqual({ state: "ready", templates: [], launches: supported, initialHome: false, admin: false })
})

test.each([
  [undefined, false],
  [INITIAL_HOME_PROTOCOL, true],
  [INITIAL_HOME_PROTOCOL + 1, false],
])("a node naming Initial home protocol %p edits Initial homes: %p", async (initial_home, supported) => {
  expect(await node({ protocol: 1, supported: true, initial_home, templates: [] }).templates()).toEqual({ state: "ready", templates: [], launches: false, initialHome: supported, admin: false })
})

test.each([
  [undefined, false],
  [ADMIN_PROTOCOL, true],
  [ADMIN_PROTOCOL + 1, false],
])("a node naming admin protocol %p restricts administrator access: %p", async (admin, supported) => {
  expect(await node({ protocol: 1, supported: true, admin, templates: [] }).templates()).toEqual({ state: "ready", templates: [], launches: false, initialHome: false, admin: supported })
})

test("a create asks for restricted administrator access, the admin action names the computer, and the answer tells its setting", async () => {
  const sent: unknown[] = []
  const restricted = { ...COMPUTER, admin: "restricted" }
  const api = computersApi(async (input, init) => {
    sent.push(JSON.parse(String(init?.body)))
    return Response.json(String(input).endsWith("_templates") ? { computer: restricted } : restricted)
  }, STORAGE, LINKED)
  expect((await api.create({ name: COMPUTER.name, image: IMAGE.id, admin: "restricted" })).admin).toBe("restricted")
  expect((await api.templateAction({ action: "admin", id: COMPUTER.id, admin: "restricted" })).computer?.admin).toBe("restricted")
  expect(sent).toEqual([
    { name: COMPUTER.name, image: IMAGE.id, admin: "restricted" },
    { protocol: 1, action: "admin", id: COMPUTER.id, admin: "restricted" },
  ])
  expect((await node(COMPUTER).start(COMPUTER.name)).admin).toBeUndefined()
})

test("launches name their protocol with the action's fields flat, and an export decodes the file", async () => {
  const sent: unknown[] = []
  const api = computersApi(async (_, init) => {
    const body = JSON.parse(String(init?.body)) as { action: string }
    sent.push(body)
    if (body.action === "export") return Response.json({ data: btoa("hi\n") })
    if (body.action === "job") return Response.json({ output: "done", offset: 0, data: "", truncated: false, finished: true, code: 0, error: null })
    return Response.json(body.action === "discard_clone" ? {} : { computer: COMPUTER })
  }, STORAGE, LINKED)
  const request = { source: { kind: "template", template: TEMPLATE.id, version: 2 }, size: { cpus: 2, memory_mib: 4096, disk_gib: 16 }, home_gib: 8, minutes: 60 } as const
  expect(await api.launch({ action: "start", ...request })).toMatchObject({ name: COMPUTER.name })
  expect(await api.launch({ action: "discard_clone", source: COMPUTER.id, revision: 3 })).toBeNull()
  expect(await api.task(COMPUTER.id, false)).toMatchObject({ finished: true, code: 0 })
  expect(new TextDecoder().decode(await api.exportFile(COMPUTER.name, { id: COMPUTER.id, boot: 2 }, "/home/ubuntu/a.txt"))).toBe("hi\n")
  expect(sent).toEqual([
    { protocol: LAUNCH_PROTOCOL, action: "start", ...request },
    { protocol: LAUNCH_PROTOCOL, action: "discard_clone", source: COMPUTER.id, revision: 3 },
    { protocol: LAUNCH_PROTOCOL, action: "job", id: COMPUTER.id },
    { protocol: LAUNCH_PROTOCOL, action: "export", name: COMPUTER.name, id: COMPUTER.id, boot: 2, path: "/home/ubuntu/a.txt" },
  ])
})

test("template changes name the protocol, and fenced actions and admin terminals name the computer and its boot", async () => {
  const sent: { request: string; body: unknown }[] = []
  const api = computersApi(async (input, init) => {
    sent.push({ request: `${init?.method ?? "GET"} ${String(input)}`, body: init?.body ? JSON.parse(String(init.body)) : null })
    if (String(input).endsWith("/terminals")) return Response.json({ id: 1, cwd: "/root", command: null, exited: false, computer: "web-dev" })
    return String(input).endsWith("_templates") ? Response.json({ revision: 3 }) : Response.json(COMPUTER)
  }, STORAGE, LINKED)
  const fence = { id: "cmp_dev", boot: 4 }
  expect(await api.templateAction({ action: "seal", template: TEMPLATE.id, revision: 2 })).toEqual({ revision: 3 })
  await api.stop(COMPUTER.name, fence)
  await api.remove(COMPUTER.name, true, fence)
  await api.openTerminal("web-dev", fence)
  const path = computersPath(LINKED)
  expect(sent).toEqual([
    { request: `POST ${TEMPLATES}`, body: { protocol: 1, action: "seal", template: TEMPLATE.id, revision: 2 } },
    { request: `POST ${path}/dev/stop?id=cmp_dev&boot=4`, body: null },
    { request: `DELETE ${path}/dev?stop=true&id=cmp_dev&boot=4`, body: null },
    { request: `POST ${path}/web-dev/terminals`, body: { admin: true, id: "cmp_dev", boot: 4 } },
  ])
})
