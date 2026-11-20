import { useMemo } from "react"

import { isOpen } from "@/chat/calls"
import { CodeBlock } from "#web/chat/code-block"
import { DeferredBody } from "#web/chat/deferred-output"
import { Markdown } from "#web/chat/markdown"
import { Streaming } from "@/chat/streaming"
import { ToolContent } from "#web/chat/tool-content"
import { LiveOutput, NotApplied } from "#web/chat/tools/bodies/kit"
import { OutputBody } from "#web/chat/tools/bodies/output"
import { CallDecisionContext } from "#web/chat/tools/decisions"
import { shownCommand, type Tier } from "@/chat/tools/model"
import { shownOf } from "@/chat/tools/output"
import { toolEntry } from "@/chat/tools/registry"
import { LiveWindow } from "#web/chat/tools/window"
import type { ToolItem } from "@/chat/types"

const COMMAND_LANGUAGE = "shellscript"
/** The language a drafted script is written in, by tool. Anything else, an image prompt, is text. */
const SCRIPT_LANGUAGES: Readonly<Record<string, string>> = { python_execution: "python" }
const PLAIN = "text"

/** What a call shows under its header: the command it runs, then its output
 * or the preview of it, in a window that follows what it prints while it
 * runs, and the decisions taken about it. */
export function CallBody({ item, tier }: { item: ToolItem; tier: Tier }) {
  const { call } = item
  const { structured } = call
  const entry = toolEntry(structured?.card?.family, call.toolName)
  const drafting = call.execution === "drafting"
  const command = shownCommand(call)
  const shown = useMemo(() => shownOf(structured, entry.drafts), [structured, entry.drafts])
  const ended = !isOpen(call.execution) && call.execution !== "unknown"
  const proposed = shown?.kind === "output" && shown.proposed
  return (
    <CallDecisionContext value={item}>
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
    </CallDecisionContext>
  )
}
