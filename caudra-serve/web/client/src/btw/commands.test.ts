import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import type { AvailableCommand } from "@agentclientprotocol/sdk"

import { BTW_FEATURE } from "@/acp/btw"
import { BTW_CATCHUP_FEATURE, BTW_NEW_THREAD_FEATURE, BTW_SUMMARIZE_FEATURE, BTW_TASKS_FEATURE } from "@/acp/controls"
import { btwCommands, btwLine, composerCommands, sidePrompt, SUMMARIZE_COMMAND } from "@/btw/commands"

const { availableCommands: listed }: { availableCommands: AvailableCommand[] } = JSON.parse(
  readFileSync(new URL("../../../src/chat/fixtures/acp/available-commands-custom.json", import.meta.url), "utf8")
)
const custom = listed.find(({ name }) => name === "project:review")!
const commands = btwCommands([BTW_TASKS_FEATURE, BTW_NEW_THREAD_FEATURE, BTW_CATCHUP_FEATURE], listed)

test("composer commands preserve listed entries without duplicating the two shortcuts", () => {
  const btw = { name: "btw", description: "From the session" }
  const offered = composerCommands([BTW_FEATURE, BTW_CATCHUP_FEATURE], [...listed, btw])
  expect(offered.slice(0, -1)).toEqual([...listed, btw])
  expect(offered.at(-1)?.name).toBe("catchup")
})

test("side prompts require the matching feature and a whole leading command", () => {
  expect(sidePrompt([BTW_FEATURE], " /btw  first\nsecond ")).toEqual({ catchUp: false, text: "first\nsecond" })
  expect(sidePrompt([BTW_FEATURE], "/btween")).toBeNull()
  expect(sidePrompt([BTW_FEATURE], "try /btw")).toBeNull()
  expect(sidePrompt([BTW_FEATURE], "/catchup")).toBeNull()
  expect(sidePrompt([BTW_CATCHUP_FEATURE], "/catchup tools")).toEqual({ catchUp: true, text: "tools" })
})

test("only side commands and session custom commands are offered", () => {
  expect(commands.map((cmd) => cmd.name)).toEqual(["new", "catchup", custom.name])
  expect(commands[1].input?.hint).toBe("focus")
  expect(btwCommands([BTW_TASKS_FEATURE], listed)).toEqual([custom])
  expect(btwCommands([], []).map((cmd) => cmd.name)).toEqual(["new"])
})

test("/summarize is offered and parsed only where the session lists btw/summarize", () => {
  const line = `/${SUMMARIZE_COMMAND.name}`
  const summarizing = btwCommands([BTW_SUMMARIZE_FEATURE], [])
  expect(summarizing.map((cmd) => cmd.name)).toEqual(["new", SUMMARIZE_COMMAND.name])
  expect(btwLine(line, summarizing, [])).toEqual({ type: "summarize" })
  expect(btwLine(`${line} the plan`, summarizing, [])).toEqual({ type: "ask", question: `${line} the plan` })
  expect(btwLine(line, commands, listed)).toEqual({ type: "ask", question: line })
})

test.each([
  ["/new", { type: "new-thread", question: "" }],
  ["/new  next question", { type: "new-thread", question: "next question" }],
  ["/catchup", { type: "catch-up", focus: "" }],
  ["/catchup these changes", { type: "catch-up", focus: "these changes" }],
  ...["compact", "btw", "queue"].map((name) => [`/${name} args`, { type: "refused", name }] as const),
  ...["question", "/unknown x", `/${custom.name}  src/`].map((question) => [question, { type: "ask", question }] as const)
] as const)("parses %s", (text, result) => expect(btwLine(text, commands, listed)).toEqual(result))
