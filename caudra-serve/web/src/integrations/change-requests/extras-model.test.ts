import { expect, test } from "bun:test"
import { labelColors, mergeCandidates, overlayValue, reactionTooltip, settleViewed, toggleReaction, toggleTask, viewedRange, viewedValue } from "./extras-model"
import type { ReactionGroup } from "@/integrations/schema"

const GROUP: ReactionGroup = { reaction: "heart", count: 5, viewer_reacted: true, users: ["me", "ada", "grace"] }

test("reaction overlays follow the server signature, and toggles retain other reactions", () => {
  const server = [GROUP]
  const next = toggleReaction(server, "rocket", "me")
  expect(next).toEqual([GROUP, { reaction: "rocket", count: 1, viewer_reacted: true, users: ["me"] }])
  expect(toggleReaction(next, "rocket", "me")).toEqual(server)
  const overlay = { signature: JSON.stringify(server), value: next }
  expect(overlayValue([...server], overlay)).toEqual(next)
  expect(overlayValue([], overlay)).toEqual([])
  expect(reactionTooltip(GROUP, "Heart", "me")).toBe("You, ada, grace, and 2 others reacted with Heart")
})

test("reviewer candidates keep requests first, distinguish teams, exclude the author and filter locally", () => {
  const person = { login: "ada", name: "Ada Lovelace", team: false }
  const team = { login: "org/core", name: "Core", team: true }
  expect(mergeCandidates([team], [person, team, { login: "author", name: null, team: false }], "author", "")).toEqual([team, person])
  expect(mergeCandidates([team], [person], undefined, "lovelace")).toEqual([person])
})

test("labels choose readable foregrounds and reject malformed colours", () => {
  expect(labelColors("ffffff")?.color).toBe("#000000")
  expect(labelColors("000000")?.color).toBe("#ffffff")
  expect(labelColors("not-a-colour")).toBeUndefined()
})

test("viewed ranges work in either direction and stale state is not viewed", () => {
  const paths = ["a", "b", "c", "d"]
  expect(viewedRange(paths, "c", "a", true)).toEqual(["a", "b", "c"])
  expect(viewedRange(paths, "missing", "d", true)).toEqual(["d"])
  expect(viewedRange(paths, "a", "d", false)).toEqual(["d"])
  expect(viewedValue("dismissed", undefined)).toBe("dismissed")
  expect(viewedValue("dismissed", { viewed: true, version: 1 })).toBe("viewed")
})

test("settling or reverting a viewed batch never removes a newer edit", () => {
  const first = { viewed: true, version: 1 }
  const second = { viewed: false, version: 2 }
  expect(settleViewed({ a: second, b: first }, { a: first, b: first })).toEqual({ a: second })
})

test("a task source index changes exactly one marker, including duplicate and nested tasks", () => {
  const source = "```md\n- [ ] example\n```\n- [ ] same\n  - [X] same\n- [ ] same\n"
  const index = source.indexOf("[X]")
  expect(toggleTask(source, index)).toBe(source.slice(0, index) + "[ ]" + source.slice(index + 3))
  expect(toggleTask(source, source.lastIndexOf("[ ]"))).toBe(source.slice(0, source.lastIndexOf("[ ]")) + "[x] same\n")
  expect(toggleTask(source, -1)).toBe(source)
  expect(toggleTask(source, 0)).toBe(source)
})
