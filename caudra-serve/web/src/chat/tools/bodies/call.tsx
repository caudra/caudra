import { useMemo } from "react"

import { isOpen, isUnstarted } from "@/chat/calls"
import { CodeBlock } from "#web/chat/code-block"
import { CommandBlock } from "#web/chat/command-block"
import { DeferredBody } from "#web/chat/deferred-output"
import { LaidOutSnippets, NO_SNIPPETS } from "@/chat/laid-out"
import { Streaming } from "@/chat/streaming"
import { ToolContent } from "#web/chat/tool-content"
import { LiveOutput, NotApplied, Unstarted } from "#web/chat/tools/bodies/kit"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
import { OutputBody } from "#web/chat/tools/bodies/output"
import { CallDecisionContext } from "#web/chat/tools/decisions"
import { CallOutputBox, type OutputBoxHold } from "#web/chat/tools/output-box"
import { boxesOutput } from "@/chat/output-box"
import { shownCommand, type Tier } from "@/chat/tools/model"
import { COMMAND_LANGUAGE, PLAIN, SCRIPT_LANGUAGES, shownOf } from "@/chat/tools/output"
import { returnedResult } from "@/chat/tools/output-schema"
import { toolEntry } from "@/chat/tools/registry"
import { LiveWindow } from "#web/chat/tools/window"
import type { ToolItem } from "@/chat/types"

/** What a call shows under its header: the command it runs, then its output
 * or the preview of it, in a window that follows what it prints while it
 * runs, and the decisions taken about it. A shell command prints into its
 * output `box` while it holds, which `useOutputBox` says, and the box tells
 * how it ended in place of the header's `qualifier`. A result too large to
 * send with the call leaves the box only once the reader asks for it. */
export function CallBody({ item, tier, box, qualifier }: { item: ToolItem; tier: Tier; box: OutputBoxHold; qualifier: string | null }) {
  const { call } = item
  const { structured } = call
  const entry = toolEntry(structured?.card?.family, call.toolName)
  const drafting = call.execution === "drafting"
  const command = shownCommand(call)
  const result = returnedResult(call)
  const preview = useMemo(() => shownOf(structured, entry.drafts), [structured, entry.drafts])
  const shown = result && preview?.kind === "script" ? null : preview
  const ended = !isOpen(call.execution) && call.execution !== "unknown"
  const proposed = shown?.kind === "output" && shown.proposed
  const boxes = boxesOutput(call)
  return (
    <CallDecisionContext value={item}>
      <LaidOutSnippets value={structured?.laidOut ?? NO_SNIPPETS}>
        {command && (
          <Streaming value={drafting}>
            {entry.drafts === "command" ? <CommandBlock command={command} numbered /> : <CodeBlock text={command} language={COMMAND_LANGUAGE} numbered />}
          </Streaming>
        )}
        {box.held ? (
          <CallOutputBox ref={box.ref} item={item} qualifier={qualifier} release={ended && shown?.kind === "deferred" ? box.release : undefined} />
        ) : (
          <LiveWindow id={item.key} live={tier === "window"} empty={!boxes && shown === null && !result && call.content.length === 0}>
            {shown?.kind === "deferred" ? (
              <DeferredBody key={shown.deferred.handle} id={item.id} scope={item.key} deferred={shown.deferred} />
            ) : shown?.kind === "output" ? (
              <LiveOutput value={proposed && !ended}>
                <NotApplied value={ended && (proposed || call.execution !== "succeeded")}>
                  <Unstarted value={proposed && isUnstarted(call.execution)}>
                    <Streaming value={drafting}>
                      <OutputBody output={shown.output} scope={item.key} input={call.rawInput} />
                    </Streaming>
                  </Unstarted>
                </NotApplied>
              </LiveOutput>
            ) : shown?.kind === "script" ? (
              <Streaming value={drafting}>
                <CodeBlock text={shown.text} language={SCRIPT_LANGUAGES[call.toolName ?? ""] ?? PLAIN} />
              </Streaming>
            ) : (
              call.content.map((content, index) => <ToolContent key={index} content={content} />)
            )}
            {result && <JsonTree value={result} opened />}
          </LiveWindow>
        )}
      </LaidOutSnippets>
    </CallDecisionContext>
  )
}
