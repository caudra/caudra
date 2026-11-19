import { expect, test } from "bun:test"
import { FileTextIcon, PlugIcon, SquareTerminalIcon, WrenchIcon } from "lucide-react"

import { toolIcons } from "#web/chat/tools/icons"
import { fallbackVerb, runsCommand, toolEntry, type WorkKind } from "@/chat/tools/registry"

test.each([
  ["the family the server names", "file_read", "anything", FileTextIcon],
  ["the tool name where no family is named", null, "shell", SquareTerminalIcon],
  ["an MCP tool by its server prefix", null, "mcp__github__list_issues", PlugIcon],
  ["an MCP tool by its dotted name", null, "github.list_issues", PlugIcon],
  ["any other tool", null, "something_new", WrenchIcon],
  ["a call that names no tool", null, null, WrenchIcon],
])("a row's icon comes from %s", (_name, family, toolName, icon) => {
  expect(toolIcons[toolEntry(family, toolName).icon]).toBe(icon)
})

test.each<[string, string | null, string, WorkKind | undefined]>([
  ["a family that writes, whatever the tool is called", "file_edit", "file_read", undefined],
  ["a family that runs, whatever the tool is called", "shell", "renamed_runner", "command"],
  ["a family this page does not know, by its tool name", "family_from_the_future", "file_grep", "search"],
  ["an MCP tool by its server prefix", null, "mcp__github__get_file", undefined],
  ["an MCP tool by its dotted name", null, "github.get_file", undefined],
  ["an MCP tool named server__tool", null, "github__get_file", undefined],
  ["a tool this page does not know", null, "something_new", undefined],
])("%s takes the work kind %p", (_name, family, toolName, work) => {
  expect(toolEntry(family, toolName).work).toBe(work)
})

test.each([
  ["mcp__github__list_issues", "List issues"],
  ["github.create-pr", "Create pr"],
  ["shell", "Shell"],
  [null, "Tool call"],
  ["__", "Tool call"],
])("a tool named %p reads as %p", (toolName, verb) => {
  expect(fallbackVerb(toolName)).toBe(verb)
})

test.each<[string, string | null, string, boolean]>([
  ["a shell", "shell", "shell", true],
  ["a tool this page does not know", null, "run_script", true],
  ["an MCP tool", null, "mcp__box__exec", true],
  ["memory, whose command names an action", null, "memory", false],
  ["a known tool by its family", "memory", "renamed_memory", false],
])("whether %s runs its command argument", (_name, family, toolName, runs) => {
  expect(runsCommand(family, toolName)).toBe(runs)
})
