import { describe, expect, test } from "bun:test"

import type { ToolOutput } from "@/acp/structured"
import type { Execution, ToolCallState } from "@/chat/types"

import { outputText, toolBodyText } from "./tool-text"

const COMMAND = "ls -la"
const STDOUT = "a.txt"
const STDERR = "warning"
const TAIL = "partial line"

function call(execution: Execution, extra: Partial<ToolCallState> = {}): ToolCallState {
  return {
    title: "",
    toolName: "shell",
    kind: "execute",
    wire: { status: "completed", stage: null },
    execution,
    provenance: "ordinary",
    content: [],
    rawInput: { command: COMMAND },
    rawOutput: undefined,
    subagentId: null,
    ...extra,
  }
}

function shellOutput(stdout: string, stderr: string): ToolOutput {
  return { Shell: { stdout, stderr } } as unknown as ToolOutput
}

describe("toolBodyText", () => {
  test("settled_command_shows_command_then_output", () => {
    const settled = call("succeeded", { structured: { output: shellOutput(STDOUT, STDERR) } as ToolCallState["structured"] })
    expect(toolBodyText(settled)).toBe(`$ ${COMMAND}\n\n${STDOUT}\n${STDERR}`)
  })

  test("running_command_shows_its_tail", () => {
    expect(toolBodyText(call("running", { tail: TAIL }))).toBe(`$ ${COMMAND}\n\n${TAIL}`)
  })

  test("call_without_output_shows_agent_content", () => {
    const content: ToolCallState["content"] = [{ type: "content", content: { type: "text", text: STDOUT } }]
    expect(toolBodyText(call("succeeded", { rawInput: {}, content }))).toBe(STDOUT)
  })

  test("raw_output_shows_as_json", () => {
    expect(toolBodyText(call("failed", { rawInput: {}, rawOutput: { error: "no" } }))).toBe('{\n  "error": "no"\n}')
  })

  test("nothing_to_show_is_empty", () => {
    expect(toolBodyText(call("succeeded", { rawInput: {} }))).toBe("")
  })
})

describe("outputText", () => {
  test("grep_lines_name_their_file", () => {
    const output = {
      GrepResult: { entries: [{ path: "src/a.ts", groups: [{ lines: [{ line_nr: 3, text: "match", is_match: true }] }] }] },
    } as ToolOutput
    expect(outputText(output)).toBe("src/a.ts:3: match")
  })

  test("read_code_joins_lines", () => {
    const output = { ReadCode: { path: "a", start_line: 1, lines: ["one", "two"], total_lines: 2, instructions: null } } as ToolOutput
    expect(outputText(output)).toBe("one\ntwo")
  })
})
