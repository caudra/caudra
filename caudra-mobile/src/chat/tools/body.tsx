import { useMemo } from "react"
import { Text, View } from "react-native"

import { isOpen } from "@/chat/calls"
import { copyValue, shownCommand } from "@/chat/tools/model"
import { rowRunner, type Runner } from "@/chat/tools/nested"
import { COMMAND_LANGUAGE, PLAIN, SCRIPT_LANGUAGES, shownOf, type Shown } from "@/chat/tools/output"
import { toolEntry } from "@/chat/tools/registry"
import { contentText } from "@/chat/tools/text"
import { useLiveTail } from "@/chat/transcript"
import type { ToolItem } from "@/chat/types"
import { CallDecisions } from "~/chat/decisions"
import { DeferredBody, type Loaded } from "~/chat/tools/deferred"
import { LiveOutput, NotApplied, TextBlock } from "~/chat/tools/kit"
import { OutputView } from "~/chat/tools/output"
import { CodeBlock } from "~/markdown/code-block"
import { Markdown } from "~/markdown/markdown"

const NO_OUTPUT_YET = "No output yet."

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
            <OutputView output={shown.output} depth={0} runner={runner} input={call.rawInput} />
          </NotApplied>
        </LiveOutput>
      )
    case "markdown":
      return <Markdown text={shown.text} streaming={call.execution === "drafting"} />
    case "script":
      return <CodeBlock text={shown.text} language={SCRIPT_LANGUAGES[toolName ?? ""] ?? PLAIN} />
  }
}

/** What an opened call shows: the command it runs, then the body the app
 * draws for its output or for the preview of it while the model writes it,
 * else what the agent sent of it, and under all of it what it prints while
 * it runs. */
export function ToolBody({ item }: { item: ToolItem }) {
  const { call } = item
  const { structured, toolName } = call
  const shown = useMemo(() => shownOf(structured, toolEntry(structured?.card?.family, toolName).drafts), [structured, toolName])
  const runner = useMemo(() => rowRunner(item.id), [item.id])
  const command = shownCommand(call)
  const sent = shown === null ? (contentText(call.content) ?? (isOpen(call.execution) ? null : copyValue(call.rawOutput) || null)) : null
  return (
    <View className="ml-5 gap-1">
      {command !== null && <CodeBlock text={command} language={COMMAND_LANGUAGE} />}
      <CallDecisions value={item.decisions}>
        {shown !== null ? <ShownBody shown={shown} item={item} runner={runner} /> : sent !== null && <TextBlock text={sent} />}
      </CallDecisions>
      <Printed id={item.key} empty={shown === null && sent === null} />
    </View>
  )
}
