import type { ToolCallContent } from "@agentclientprotocol/sdk"

import type { ToolOutput } from "@/acp/structured"
import { isOpen } from "@/chat/calls"
import { shownCommand } from "@/chat/tools/model"
import type { ToolCallState } from "@/chat/types"

const PART_SEPARATOR = "\n\n"
const COMMAND_PROMPT = "$ "
const JSON_INDENT = 2

function joined(parts: readonly (string | null | undefined)[], separator = "\n"): string | null {
  const kept = parts.filter((part): part is string => !!part)
  return kept.length === 0 ? null : kept.join(separator)
}

/** What a settled output says as plain text, where a phone shows it as such. */
export function outputText(output: ToolOutput): string | null {
  if ("Plain" in output) return output.Plain.text
  if ("Markdown" in output) return output.Markdown.text
  if ("ReadDir" in output) return output.ReadDir.text
  if ("ReadCode" in output) return output.ReadCode.lines.join("\n")
  if ("WriteCode" in output) return output.WriteCode.lines.join("\n")
  if ("Diff" in output) return output.Diff.summary
  if ("Shell" in output) return joined([output.Shell.stdout, output.Shell.stderr])
  if ("Skill" in output) return output.Skill.body
  if ("Batch" in output) return output.Batch.text
  if ("Code" in output) return joined([output.Code.stdout, output.Code.result])
  if ("Environment" in output) return joined([output.Environment.headline, output.Environment.summary])
  if ("Mcp" in output) return joined(output.Mcp.blocks.map((block) => (block.kind === "text" ? block.text : null)))
  if ("GrepResult" in output)
    return joined(
      output.GrepResult.entries.flatMap((entry) =>
        entry.groups.flatMap((group) => group.lines.map((line) => `${entry.path}:${line.line_nr}: ${line.text}`))
      )
    )
  return null
}

function contentText(content: readonly ToolCallContent[]): string | null {
  return joined(
    content.map((part) => {
      if (part.type === "diff") return part.newText
      return part.type === "content" && part.content.type === "text" ? part.content.text : null
    })
  )
}

function rawText(raw: unknown): string | null {
  if (raw === undefined || raw === null) return null
  return typeof raw === "string" ? raw : JSON.stringify(raw, null, JSON_INDENT)
}

/** What an opened call shows as monospace text: the command it runs, then
 * what it prints while it runs, else its settled output, else what the
 * agent sent of it. */
export function toolBodyText(call: ToolCallState): string {
  const command = shownCommand(call)
  const output = call.structured?.output
  const settled = output === undefined || "deferred" in output ? null : outputText(output)
  const printed = isOpen(call.execution) ? call.tail : (settled ?? contentText(call.content) ?? rawText(call.rawOutput))
  return joined([command === null ? null : `${COMMAND_PROMPT}${command}`, printed], PART_SEPARATOR) ?? ""
}
