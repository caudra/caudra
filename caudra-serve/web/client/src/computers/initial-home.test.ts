import { expect, test } from "bun:test"

import { computersApi, computersPath } from "@/computers/api"
import {
  ABSOLUTE,
  BAD_SEGMENT,
  childrenOf,
  decodeBase64,
  defaultPicks,
  encodeBase64,
  encodeText,
  EMPTY_PATH,
  foldersOf,
  importedChanges,
  initialHomeOf,
  INTO_ITSELF,
  nearestFolder,
  pathProblem,
  PATH_TOO_LONG,
  TAKEN,
  textOf,
  TOO_DEEP,
  type HomeChange,
  type HomeEntry,
} from "@/computers/initial-home"
import type { TokenStorage } from "@/store/shell"
import { testNodeId } from "@/test/ids"

const NODE = testNodeId("linked")
const STORAGE: TokenStorage = { getItem: () => null, setItem: () => {}, removeItem: () => {} }
const ENDPOINT = `${computersPath(NODE)}/_initial_home`
const README: HomeEntry = { path: "README.txt", kind: "file", size: 5, executable: false, token: "t1" }
const BASHRC: HomeEntry = { path: ".bashrc", kind: "file", size: 9, executable: false, token: "t2", warning: "runs when a shell starts" }
const BIN: HomeEntry = { path: "bin", kind: "directory", size: 0, executable: false, token: "t3" }
const TOOL: HomeEntry = { path: "bin/tool", kind: "file", size: 3, executable: true, token: "t4" }
const SSH: HomeEntry = { path: ".ssh", kind: "excluded", size: 0, executable: false, token: "t5", warning: "holds keys" }

function change(path: string, kind: HomeChange["kind"], destination: string | null = null, warning?: string): HomeChange {
  return { path, kind, size: 1, source: `s-${path}`, destination, ...(warning ? { warning } : {}) }
}

test("each call names the protocol, the template revision and the draft boot or sealed system, with paths and file bytes as sent", async () => {
  const sent: { path: string; body: unknown }[] = []
  const api = computersApi(async (input, init) => {
    const body = JSON.parse(String(init?.body)) as { action: string }
    sent.push({ path: String(input), body })
    if (body.action === "read") return Response.json({ content: btoa("hi\n") })
    if (body.action === "review") return Response.json({ changes: [change("notes.txt", "file")] })
    return Response.json({ entries: [README] })
  }, STORAGE, NODE)
  const draft = initialHomeOf(api.initialHome, { template: "cmp_draft", revision: 7, boot: 3 })
  const sealed = initialHomeOf(api.initialHome, { template: "cmp_draft", revision: 7, system: 2 })
  expect(await draft.list("draft")).toEqual([README])
  expect(new TextDecoder().decode(await sealed.read("initial", README) as Uint8Array)).toBe("hi\n")
  await draft.write("a.sh", encodeText("echo"), null, true)
  await draft.rename(README, "docs/README.txt")
  await draft.remove(BIN)
  expect(await draft.review(["notes.txt"])).toEqual({ changes: [change("notes.txt", "file")], exclusions: [] })
  const scope = { protocol: 1, template: "cmp_draft", revision: 7 }
  expect(sent).toEqual([
    { path: ENDPOINT, body: { ...scope, boot: 3, action: "list", area: "draft" } },
    { path: ENDPOINT, body: { ...scope, system: 2, action: "read", area: "initial", path: README.path, token: README.token } },
    { path: ENDPOINT, body: { ...scope, boot: 3, action: "write", path: "a.sh", content: btoa("echo"), expected: null, executable: true } },
    { path: ENDPOINT, body: { ...scope, boot: 3, action: "rename", path: README.path, token: README.token, to: "docs/README.txt" } },
    { path: ENDPOINT, body: { ...scope, boot: 3, action: "remove", path: BIN.path, token: BIN.token } },
    { path: ENDPOINT, body: { ...scope, boot: 3, action: "review", paths: ["notes.txt"] } },
  ])
})

test.each([
  [{ system: 2 }, 1],
  [{ boot: 3 }, 2],
])("calls on %p overlap at most %p at a time, as a sealed system takes one read at a time", async (source, most) => {
  let open = 0
  let peak = 0
  const send = async () => {
    open++
    peak = Math.max(peak, open)
    await new Promise((resolve) => setTimeout(resolve, 0))
    open--
    return { entries: [] }
  }
  const home = initialHomeOf(send, { template: "t", revision: 1, ...source })
  expect(await Promise.all([home.list("initial"), home.list("initial")])).toEqual([[], []])
  expect(peak).toBe(most)
})

test("a refusal comes back as the node's words and reason", async () => {
  const api = computersApi(async () => Response.json({ error: "the file changed since it was read", reason: "changed" }, { status: 409 }), STORAGE, NODE)
  expect(await initialHomeOf(api.initialHome, { template: "t", revision: 1, boot: 1 }).mkdir("x")).toEqual({ error: "the file changed since it was read", reason: "changed" })
})

test("bytes survive base64 both ways, and only UTF-8 without NUL bytes reads as text", () => {
  const bytes = Uint8Array.from({ length: 70_000 }, (_, index) => index % 256)
  expect(decodeBase64(encodeBase64(bytes))).toEqual(bytes)
  expect(textOf(encodeText("héllo\n"))).toBe("héllo\n")
  expect(textOf(Uint8Array.of(0x68, 0, 0x69))).toBeNull()
  expect(textOf(Uint8Array.of(0xff, 0xfe))).toBeNull()
})

test("a folder lists its own entries, folders first, hidden ones included, and a gone folder falls back to its nearest parent", () => {
  const entries = [TOOL, README, BIN, BASHRC, SSH]
  expect(childrenOf(entries, "").map((entry) => entry.path)).toEqual(["bin", ".bashrc", ".ssh", "README.txt"])
  expect(childrenOf(entries, "bin")).toEqual([TOOL])
  expect(foldersOf("bin/lib")).toEqual([{ name: "bin", path: "bin" }, { name: "lib", path: "bin/lib" }])
  expect(nearestFolder(entries, "bin/lib/deep")).toBe("bin")
  expect(nearestFolder([README], "bin")).toBe("")
})

test.each([
  ["", undefined, EMPTY_PATH],
  ["/etc/passwd", undefined, ABSOLUTE],
  ["a//b", undefined, BAD_SEGMENT],
  ["../escape", undefined, BAD_SEGMENT],
  ["./here", undefined, BAD_SEGMENT],
  ["a".repeat(1025), undefined, PATH_TOO_LONG],
  [Array.from({ length: 33 }, () => "d").join("/"), undefined, TOO_DEEP],
  ["README.txt", undefined, TAKEN],
  ["bin/inner", "bin", INTO_ITSELF],
  ["README.txt", "README.txt", null],
  ["docs/README.txt", "README.txt", null],
])("path %p moved from %p has problem %p", (path, current, problem) => {
  expect(pathProblem(path, [README, BIN, TOOL], current)).toBe(problem)
})

test("a review starts with new files chosen and conflicts skipped, and sends the folders the chosen files need", () => {
  const changes = [
    change("docs", "directory"),
    change("docs/a.md", "file"),
    change("docs/b.md", "file", "d-b"),
    change("empty", "directory"),
    change("bin", "directory", "d-bin"),
    change("bin/tool", "file", "d-tool"),
    change(".profile", "file", null, "runs at login"),
  ]
  const picks = defaultPicks(changes)
  expect([...picks]).toEqual(["docs/a.md", ".profile"])
  expect(importedChanges(changes, picks).map((chosen) => chosen.path)).toEqual(["docs", "docs/a.md", "empty", ".profile"])
  expect(importedChanges(changes, new Set(["bin/tool"])).map((chosen) => chosen.path)).toEqual(["empty", "bin", "bin/tool"])
})
