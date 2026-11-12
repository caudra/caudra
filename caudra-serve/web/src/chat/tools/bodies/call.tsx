import { useMemo } from "react"

import type { DeferredOutput, StructuredTool, ToolOutput } from "@/acp/structured"
import { isOpen } from "@/chat/calls"
import { CodeBlock } from "@/chat/code-block"
import { DeferredBody } from "@/chat/deferred-output"
import { Markdown } from "@/chat/markdown"
import { Streaming } from "@/chat/streaming"
import { ToolContent } from "@/chat/tool-content"
import { LiveOutput, NotApplied } from "@/chat/tools/bodies/kit"
import { OutputBody } from "@/chat/tools/bodies/output"
import { commandOf, type Tier } from "@/chat/tools/model"
import { toolEntry, type ToolEntry } from "@/chat/tools/registry"
import { LiveWindow } from "@/chat/tools/window"
import type { ToolItem } from "@/chat/types"

const COMMAND_LANGUAGE = "shellscript"
/** The language a drafted script is written in, by tool. Anything else, an image prompt, is text. */
const SCRIPT_LANGUAGES: Readonly<Record<string, string>> = { python_execution: "python" }
const PLAIN = "text"
const RUNNING = { status: "running" } as const

/** What a call's body shows: its output, else what the server previews of it
 * while the model writes it, in the shape its output will take, so the
 * preview becomes the result in place. */
type Shown =
  | { kind: "deferred"; deferred: DeferredOutput }
  | { kind: "output"; output: ToolOutput; proposed: boolean }
  | { kind: "markdown"; text: string }
  | { kind: "script"; text: string }
  | null

function shownOf(structured: StructuredTool | undefined, drafts: ToolEntry["drafts"]): Shown {
  const output = structured?.output
  if (output) return "deferred" in output ? { kind: "deferred", deferred: output } : { kind: "output", output, proposed: false }
  const preview = structured?.preview
  if (!preview) return null
  if ("deferred" in preview) return { kind: "deferred", deferred: preview }
  if (preview.patch?.length) return { kind: "output", output: { Patch: { files: preview.patch } }, proposed: true }
  if (preview.todos) return { kind: "output", output: { TodoList: preview.todos }, proposed: true }
  if (preview.roster) return { kind: "output", output: { Batch: { entries: preview.roster, text: "" } }, proposed: true }
  if (!preview.body || drafts === "command") return null
  if (drafts === "snippet") return { kind: "output", output: { Code: { code: preview.body, outcome: RUNNING } }, proposed: true }
  return structured.card?.live === "markdown" ? { kind: "markdown", text: preview.body } : { kind: "script", text: preview.body }
}

function draftedCommand(structured: StructuredTool | undefined): string | null {
  const preview = structured?.preview
  return preview && !("deferred" in preview) ? preview.body : null
}

/** What a call shows under its header: the command it runs, then its output
 * or the preview of it, in a window that follows what it prints while it
 * runs, and the decisions taken about it. */
export function CallBody({ item, tier }: { item: ToolItem; tier: Tier }) {
  const { call } = item
  const { structured } = call
  const entry = toolEntry(structured?.card?.family, call.toolName)
  const drafting = call.execution === "drafting"
  const command = commandOf(call.rawInput) ?? (entry.drafts === "command" ? draftedCommand(structured) : null)
  const shown = useMemo(() => shownOf(structured, entry.drafts), [structured, entry.drafts])
  const ended = !isOpen(call.execution) && call.execution !== "unknown"
  const proposed = shown?.kind === "output" && shown.proposed
  return (
    <>
      {command && (
        <Streaming value={drafting}>
          <CodeBlock text={command} language={COMMAND_LANGUAGE} />
        </Streaming>
      )}
      <LiveWindow id={item.key} live={tier === "window"} empty={shown === null && call.content.length === 0}>
        {shown?.kind === "deferred" ? (
          <DeferredBody key={shown.deferred.handle} id={item.id} deferred={shown.deferred} />
        ) : shown?.kind === "output" ? (
          <LiveOutput value={proposed && !ended}>
            <NotApplied value={ended && (proposed || call.execution !== "succeeded")}>
              <Streaming value={drafting}>
                <OutputBody output={shown.output} scope={item.key} input={call.rawInput} />
              </Streaming>
            </NotApplied>
          </LiveOutput>
        ) : shown?.kind === "markdown" ? (
          <Markdown text={shown.text} streaming={drafting} />
        ) : shown?.kind === "script" ? (
          <Streaming value={drafting}>
            <CodeBlock text={shown.text} language={SCRIPT_LANGUAGES[call.toolName ?? ""] ?? PLAIN} />
          </Streaming>
        ) : (
          call.content.map((content, index) => <ToolContent key={index} content={content} />)
        )}
      </LiveWindow>
      {call.decisions?.map((decision) => (
        <p key={decision.feature} title={decision.details?.join("\n")} className="text-xs text-muted-foreground">
          {decision.type === "decision" ? decision.summary : `${decision.feature} · ${decision.phase ?? "queued"}`}
        </p>
      ))}
    </>
  )
}
