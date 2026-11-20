import { useMemo, useState, type ComponentType } from "react"
import { Pressable, Text, View } from "react-native"

import type { ToolOutput } from "@/acp/structured"
import { isOpen } from "@/chat/calls"
import { DELEGATING_TOOL } from "@/chat/children/standing"
import { copyValue } from "@/chat/tools/model"
import { batchCalls, nestedHeader, nestedOpened, parsedOutput, PRINTED, RETURNED, SNIPPET_LANGUAGE, snippetCalls, snippetEnding, snippetSource, type NestedCall, type Runner } from "@/chat/tools/nested"
import { kindOf, MAX_NESTING, moreEntries, PAGE_ENTRIES, TOO_DEEP, type OutputKind, type OutputOf } from "@/chat/tools/output"
import { toolEntry } from "@/chat/tools/registry"
import { outputText } from "@/chat/tools/text"
import { mediaKey, outputMedia } from "@/media/model"
import { Delegated } from "~/chat/tools/delegated"
import { Caption, LiveTail, TextBlock, type BodyProps } from "~/chat/tools/kit"
import { Fold, ToolLine } from "~/chat/tools/line"
import { CodeBlock } from "~/markdown/code-block"
import { toolIcons } from "~/ui/icons"

type Body<K extends OutputKind> = ComponentType<BodyProps<OutputOf<K>>>

/** The outputs the app draws as more than text, by kind. Any other shows its text. */
const BODIES: { [K in OutputKind]?: Body<K> } = {
  Batch: BatchBody,
  Code: CodeBody,
}

/** Outputs whose media shows under the row of the call the conversation
 * shows, so their body only names it, never spells out its bytes. */
const MEDIA: ReadonlySet<OutputKind> = new Set(["Image", "SavedImage", "HtmlRender"])

/** Whether the app draws `output` as more than its text. */
export function drawsOutput(output: ToolOutput): boolean {
  const kind = kindOf(output)
  return MEDIA.has(kind) || Object.hasOwn(BODIES, kind)
}

/** What a value no body is known for reads as: its text, else its JSON. */
function fallbackText(value: unknown): string {
  if (typeof value === "object" && value !== null && "text" in value && typeof value.text === "string") return value.text
  return copyValue(value)
}

/** The one way any call's output is drawn, wherever it sits: the body its
 * kind names, else its text. A call inside a batch or a snippet comes back
 * here one level deeper. */
export function OutputView({ output, depth, runner, input }: { output: ToolOutput; depth: number; runner?: Runner; input?: unknown }) {
  if (depth >= MAX_NESTING) return <Text className="text-xs text-muted-foreground">{TOO_DEEP}</Text>
  const kind = kindOf(output)
  if (MEDIA.has(kind)) return outputMedia(output).map((item) => <Caption key={mediaKey(item)}>{item.title}</Caption>)
  const Drawn = BODIES[kind] as Body<OutputKind> | undefined
  if (Drawn === undefined) return <TextBlock text={outputText(output) ?? copyValue(output)} />
  return <Drawn value={(output as Record<string, unknown>)[kind] as never} depth={depth} runner={runner} input={input} />
}

/** One call inside another, drawn by the same header as a call of the turn's
 * own. It opens on its own once it fails, until the reader opens or closes it.
 * While it runs, the last lines it printed show under its body, and a child
 * it delegated to opens from under it. */
function NestedRow({ call, depth }: { call: NestedCall; depth: number }) {
  const output = useMemo(() => parsedOutput(call.output), [call.output])
  const [chosen, setChosen] = useState<boolean | null>(null)
  const open = chosen ?? nestedOpened(call, output)
  return (
    <View testID="nested-call" className="gap-1">
      <Fold line={<ToolLine parts={nestedHeader(call, output)} icon={toolIcons[toolEntry(null, call.tool).icon]} />} open={open} toggle={() => setChosen(!open)}>
        <View className="ml-5 gap-1">
          {call.source && <CodeBlock text={call.source.code} language={call.source.language} />}
          {output ? <OutputView output={output} depth={depth + 1} runner={call.ranBy} input={call.input} /> : call.output !== undefined && <TextBlock text={fallbackText(call.output)} />}
          {call.error && <Text selectable className="text-sm text-destructive">{call.error}</Text>}
          {call.ranBy && isOpen(call.execution) && <LiveTail id={call.ranBy.key} child={call.ranBy.id} />}
        </View>
      </Fold>
      {call.tool === DELEGATING_TOOL && call.ranBy && <Delegated callId={call.ranBy.id} />}
    </View>
  )
}

/** Calls inside a call, a page at a time, each a row of its own. */
function NestedCalls({ calls, depth }: { calls: readonly NestedCall[]; depth: number }) {
  const [limit, setLimit] = useState(PAGE_ENTRIES)
  return (
    <View testID="nested-calls" className="gap-1">
      {calls.slice(0, limit).map((call, index) => (
        <NestedRow key={index} call={call} depth={depth} />
      ))}
      {calls.length > limit && (
        <Pressable accessibilityRole="button" onPress={() => setLimit(limit + PAGE_ENTRIES)} className="min-h-11 justify-center">
          <Text className="text-sm text-primary">{moreEntries(calls.length - limit)}</Text>
        </Pressable>
      )}
    </View>
  )
}

/** Each call of a batch as a row of its own, nested under the batch, or the
 * text of a result saved before batches listed their calls. */
function BatchBody({ value, depth, runner }: BodyProps<OutputOf<"Batch">>) {
  const calls = useMemo(() => batchCalls(value.entries, runner), [value.entries, runner])
  if (calls.length === 0) return value.text ? <TextBlock text={value.text} /> : null
  return <NestedCalls calls={calls} depth={depth} />
}

/** A snippet: its source, the host calls it made as rows of their own, what
 * it printed, what it returned, and how it ended where it did not end well. */
function CodeBody({ value, depth, runner, input }: BodyProps<OutputOf<"Code">>) {
  const calls = useMemo(() => snippetCalls(value.calls, runner), [value.calls, runner])
  const source = value.code || snippetSource(input)
  const ending = snippetEnding(value.outcome)
  return (
    <>
      {source !== "" && <CodeBlock text={source} language={SNIPPET_LANGUAGE} />}
      {calls.length > 0 && <NestedCalls calls={calls} depth={depth} />}
      {value.stdout && (
        <>
          <Caption>{PRINTED}</Caption>
          <TextBlock text={value.stdout} />
        </>
      )}
      {value.result && (
        <>
          <Caption>{RETURNED}</Caption>
          <TextBlock text={value.result} />
        </>
      )}
      {ending !== null && <Text testID="snippet-ending" selectable className="text-sm text-destructive">{ending}</Text>}
      {value.state_note && <Text className="text-sm text-muted-foreground">{value.state_note}</Text>}
    </>
  )
}
