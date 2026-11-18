import { expect, test } from "bun:test"

import type { TurnChanges } from "@/acp/changes"
import { NO_TURNS, PROMPT_KEY, type Turn } from "@/chat/turns"
import type { ChatItem, Transcript } from "@/chat/types"
import { changeSections, UNNAMED_TURN } from "./changes"

const FILE = { path: "src/a.ts", kind: "modified", additions: 1, deletions: 0 } as const

function turnChanges(messageId: string, files = [FILE]): TurnChanges {
  return { messageId, files: [...files], omittedFiles: 0, mayMissEdits: false }
}

function transcript(prompts: Record<string, string>): Pick<Transcript, "entities" | "turns"> {
  const ids = Object.keys(prompts)
  const entities = Object.fromEntries(
    ids.map((id) => [`${PROMPT_KEY}${id}`, { type: "message", role: "user", text: prompts[id] } as unknown as ChatItem])
  )
  const byId = Object.fromEntries(ids.map((id) => [`turn:${id}`, { id: `turn:${id}`, prompt: `${PROMPT_KEY}${id}` } as Turn]))
  return { entities, turns: { ...NO_TURNS, order: ids.map((id) => `turn:${id}`), byId } }
}

test("sections run newest turn first, named by their prompt's first line", () => {
  const sections = changeSections([turnChanges("one"), turnChanges("two")], transcript({ one: "Fix it\nplease", two: "  Add tests " }))
  expect(sections.map((section) => section.prompt)).toEqual(["Add tests", "Fix it"])
})

test("a turn the transcript does not hold comes last, unnamed", () => {
  const sections = changeSections([turnChanges("gone"), turnChanges("one")], transcript({ one: "Fix it" }))
  expect(sections.map((section) => section.prompt)).toEqual(["Fix it", UNNAMED_TURN])
})

test("turns that changed nothing are left out", () => {
  expect(changeSections([turnChanges("one", [])], transcript({ one: "Look around" }))).toEqual([])
})
