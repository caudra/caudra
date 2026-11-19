import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import type { AvailableCommand } from "@agentclientprotocol/sdk"

import { BTW_CATCHUP_FEATURE, BTW_NEW_THREAD_FEATURE, BTW_TASKS_FEATURE } from "@/acp/controls"
import { btwCommands, btwLine } from "@/btw/commands"

const { availableCommands: listed }: { availableCommands: AvailableCommand[] } = JSON.parse(
  readFileSync(new URL("../../../src/chat/fixtures/acp/available-commands-custom.json", import.meta.url), "utf8")
)
const custom = listed.find(({ name }) => name !== "compact")!
const commands = btwCommands([BTW_TASKS_FEATURE, BTW_NEW_THREAD_FEATURE, BTW_CATCHUP_FEATURE], listed)

test("only side commands and session custom commands are offered", () => {
  expect(commands.map((cmd) => cmd.name)).toEqual(["new", "catchup", custom.name])
  expect(commands[1].input?.hint).toBe("focus")
  expect(btwCommands([BTW_TASKS_FEATURE], listed)).toEqual([custom])
  expect(btwCommands([], []).map((cmd) => cmd.name)).toEqual(["new"])
})

test.each([
  ["/new", { type: "new-thread", question: "" }],
  ["/new  next question", { type: "new-thread", question: "next question" }],
  ["/catchup", { type: "catch-up", focus: "" }],
  ["/catchup these changes", { type: "catch-up", focus: "these changes" }],
  ...["compact", "btw", "queue"].map((name) => [`/${name} args`, { type: "refused", name }] as const),
  ...["question", "/unknown x", `/${custom.name}  src/`].map((question) => [question, { type: "ask", question }] as const)
] as const)("parses %s", (text, result) => expect(btwLine(text, commands, listed)).toEqual(result))
