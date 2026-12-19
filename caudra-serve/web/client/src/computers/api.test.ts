import { expect, test } from "bun:test"

import { computerRefusal, computersApi, computersPath, OUTDATED } from "@/computers/api"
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
