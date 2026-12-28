import { expect, test } from "bun:test"

import { readWhole, sayAgentName, sayChoice, sayFolder, sayTopic } from "#web/messaging/agent-entry"
import { CLIENT, RELEASE } from "@/test/spaces"

const PROJECT = { id: "one", name: "Tools", root: "/code/tools", worktrees: null, spaces: [RELEASE], sessions: [] }
const folder = { projects: [PROJECT], into: RELEASE, nameOf: (id: string) => id === RELEASE ? "Release" : "Client", move: null }

test.each<[string, boolean, string | undefined]>([
  ["", true, undefined], [" @notes ", true, undefined], ["@taken", false, undefined],
  ["@peer_taken", false, undefined], ["@peer_new", false, "new"], ["a--b", false, "a-b"], ["a-", false, "a"],
  ["Release Notes", false, "release-notes"], ["a2-b3", true, undefined], ["z".repeat(32), true, undefined], ["z".repeat(33), false, undefined],
])("the name %s and its suggested spelling", (text, ready, fix) => {
  const result = sayAgentName(text, ["peer_taken"])
  expect([result.ready, result.said.fixes?.[0]?.take]).toEqual([ready, fix])
})

test.each<[string, boolean, string | undefined]>([
  ["", false, undefined], ["Tools", false, PROJECT.root], ["src/too", false, PROJECT.root], ["code", false, undefined], ["code/", false, undefined],
  [" /code/tools/src ", true, undefined], ["D:\\tools", true, undefined], ["/new place", true, undefined],
])("the folder %s and the full path offered for it", (path, ready, fix) => {
  const result = sayFolder(path, folder)
  expect([result.ready, result.said.fixes?.[0]?.take]).toEqual([ready, fix])
})

const MODELS = [{ id: "a/large", name: "Big" }, { id: "a/small", name: "Small" }, { id: "b/small-2", name: "Small 2" }, { id: "b/hidden", name: "Hidden", off: true }]
test.each<[string, string | undefined]>([
  ["a/small", undefined], ["SMALL", "a/small"], ["big", "a/large"], ["larg", "a/large"], ["sma", undefined], ["hidden", undefined], ["other", undefined],
])("the model %s and the only listed one it can mean", (text, fix) => {
  const result = sayChoice(text, { lists: [{ title: "", entries: MODELS }], thing: "model", none: "", about: ({ id }) => id, blocker: () => undefined })
  expect([result.ready, result.said.fixes?.[0]?.take]).toEqual([true, fix])
})

test("another space can use the project if it was shared there", () => {
  const projects = [{ ...PROJECT, spaces: [RELEASE, CLIENT] }]
  expect(sayFolder(PROJECT.root, { ...folder, projects, into: CLIENT }).ready).toBe(true)
})

test.each<[string, string[]]>([
  ["build", ["build"]], ["ci.build.linux", ["ci.build.linux", "ci.build.**"]], ["ci.*", ["ci.*"]],
  ["CI Build", []], ["build.**.done", []], ["spc_other/ci.done", []], ["duplicate", []],
])("the choices for %s add nothing on their own", (text, expected) => {
  const added: string[] = []
  const result = sayTopic(text, { topics: ["duplicate"], known: ["ci.build.linux", "build.done"], add: (value) => added.push(value) })
  expect([result.ready, added]).toEqual([false, []])
  for (const { take } of result.said.fixes ?? []) if (typeof take === "function") take()
  expect(added).toEqual(expected)
})

test.each<[string, number | undefined | null]>([["", undefined], ["0", null], ["2.5", null], ["64", 64], ["65", null]])("a handover limit of %s", (text, expected) => {
  expect(readWhole(text, 64).amount).toBe(expected)
})
