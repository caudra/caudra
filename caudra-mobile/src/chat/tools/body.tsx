import type { ToolCallContent } from "@agentclientprotocol/sdk"
import { useMemo } from "react"
import { Text, View } from "react-native"

import { isOpen } from "@/chat/calls"
import { runsCalls } from "@/chat/child-calls"
import { LaidOutSnippets, NO_SNIPPETS } from "@/chat/laid-out"
import { NO_OUTPUT_YET } from "@/chat/output-box"
import { Streaming } from "@/chat/streaming"
import { shownCommand } from "@/chat/tools/model"
import { rowRunner, type Runner } from "@/chat/tools/nested"
import { COMMAND_LANGUAGE, PLAIN, SCRIPT_LANGUAGES, shownOf, type Shown } from "@/chat/tools/output"
import { toolEntry } from "@/chat/tools/registry"
import { useLiveTail } from "@/chat/transcript"
import type { ToolItem } from "@/chat/types"
import { CallDecisions } from "~/chat/decisions"
import { CommandBlock } from "~/chat/tools/command"
import { DeferredBody, type Loaded } from "~/chat/tools/deferred"
import { ContentDiff } from "~/chat/tools/edit"
import { BodyFold, LiveOutput, NotApplied, TextBlock } from "~/chat/tools/kit"
import { FallbackBody, OutputView } from "~/chat/tools/output"
import { CallOutputBox, type OutputBoxHold } from "~/chat/tools/output-box"
import { CodeBlock } from "~/markdown/code-block"
import { Markdown } from "~/markdown/markdown"

/** What the call `id` prints while it runs, read here so only this leaf draws
 * again as it grows, or that it printed nothing yet where nothing else shows. */
function Printed({ id, empty }: { id: string; empty: boolean }) {
  const tail = useLiveTail(id)
  if (tail !== "") return <TextBlock text={tail} />
  return empty && <Text className="text-xs text-muted-foreground">{NO_OUTPUT_YET}</Text>
}

/** The body the app draws for what `item` shows of its output, in the state
 * of the call: a change it proposes while the model writes it, and one that
 * did not land once it ended. An output too large to send loads here, and
 * what loads is drawn the same way, by the same call. */
function ShownBody({ shown, item, runner }: { shown: NonNullable<Shown>; item: ToolItem; runner?: Runner }) {
  const { call } = item
  const { structured, toolName } = call
  const ended = !isOpen(call.execution) && call.execution !== "unknown"
  switch (shown.kind) {
    case "deferred": {
      const show = (loaded: Loaded) => {
        const next = shownOf({ card: structured?.card, ...loaded }, toolEntry(structured?.card?.family, toolName).drafts)
        return next && <ShownBody shown={next} item={item} runner={runner} />
      }
      return <DeferredBody key={shown.deferred.handle} id={item.id} deferred={shown.deferred} show={show} />
    }
    case "output":
      return (
        <LiveOutput value={shown.proposed && !ended}>
          <NotApplied value={ended && (shown.proposed || call.execution !== "succeeded")}>
            <Streaming value={call.execution === "drafting"}>
              <OutputView output={shown.output} depth={0} runner={runner} input={call.rawInput} />
            </Streaming>
          </NotApplied>
        </LiveOutput>
      )
    case "script":
      return <CodeBlock text={shown.text} language={SCRIPT_LANGUAGES[toolName ?? ""] ?? PLAIN} />
  }
}

type Drawn = Extract<ToolCallContent, { type: "diff" | "content" }>

/** Whether the app draws `part`: a diff, or text that says anything. */
function drawn(part: ToolCallContent): part is Drawn {
  return part.type === "diff" || (part.type === "content" && part.content.type === "text" && part.content.text !== "")
}

/** A call's plain ACP content, which an agent without structured output
 * sends instead: a diff as an edit card draws one, and text as markdown,
 * where the server fences text that was not written as markdown. */
function ContentPart({ content }: { content: Drawn }) {
  if (content.type === "diff") return <ContentDiff path={content.path} oldText={content.oldText} newText={content.newText} />
  return content.content.type === "text" && <Markdown text={content.content.text} />
}

/** What an opened call shows: the command it runs, then the body the app
 * draws for its output or for the preview of it while the model writes it,
 * else what the agent sent of it, else, once it ended with nothing else, its
 * raw output, and under all of it what it prints while it runs. A shell
 * command prints into its output box instead while `box` holds it, and the
 * box tells how it ended in place of the header's `qualifier`. A result too
 * large to send leaves the box only once the reader asks for it. */
export function ToolBody({ item, box, qualifier }: { item: ToolItem; box: OutputBoxHold; qualifier: string | null }) {
  const { call } = item
  const { structured, toolName } = call
  const shown = useMemo(() => shownOf(structured, toolEntry(structured?.card?.family, toolName).drafts), [structured, toolName])
  const runner = useMemo(() => rowRunner(item), [item])
  const command = shownCommand(call)
  const sent = useMemo(() => (shown === null ? call.content.filter(drawn) : []), [shown, call.content])
  const ended = !isOpen(call.execution)
  const raw = shown === null && sent.length === 0 && ended && call.rawOutput != null && call.rawOutput !== ""
  return (
    <BodyFold value={item.id}>
      <LaidOutSnippets value={structured?.laidOut ?? NO_SNIPPETS}>
        <View className={runsCalls(call) ? "gap-1" : "ml-5 gap-1"}>
          {command !== null &&
            (toolEntry(structured?.card?.family, toolName).drafts === "command" ? (
              <CommandBlock command={command} drafting={call.execution === "drafting"} />
            ) : (
              <CodeBlock text={command} language={COMMAND_LANGUAGE} />
            ))}
          {box.held ? (
            <CallOutputBox item={item} qualifier={qualifier} release={ended && shown?.kind === "deferred" ? box.release : undefined} />
          ) : (
            <>
              <CallDecisions value={item.decisions}>
                {shown !== null && <ShownBody shown={shown} item={item} runner={runner} />}
                {sent.map((content, index) => <ContentPart key={index} content={content} />)}
                {raw && <FallbackBody value={call.rawOutput} />}
              </CallDecisions>
              <Printed id={item.key} empty={shown === null && sent.length === 0 && !raw} />
            </>
          )}
        </View>
      </LaidOutSnippets>
    </BodyFold>
  )
}
