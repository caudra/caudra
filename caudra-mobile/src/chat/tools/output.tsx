import { useContext, useMemo, type ComponentType } from "react"
import { Text, View } from "react-native"

import type { ToolOutput } from "@/acp/structured"
import { isOpen } from "@/chat/calls"
import { DELEGATING_TOOL } from "@/chat/children/standing"
import { boxedHeader } from "@/chat/output-box"
import { rowName } from "@/chat/tools/model"
import { batchCalls, nestedHeader, nestedOpened, parsedOutput, PRINTED, RETURNED, SNIPPET_LANGUAGE, snippetCalls, snippetEnding, snippetSource, type NestedCall, type Runner } from "@/chat/tools/nested"
import { isShellLanguage, kindOf, MAX_NESTING, TOO_DEEP, type OutputKind, type OutputOf } from "@/chat/tools/output"
import { useOpen } from "@/chat/tools/pins"
import { toolEntry } from "@/chat/tools/registry"
import { mediaKey, outputMedia, renderScreenshot } from "@/media/model"
import { CallDecisions, DecisionChips } from "~/chat/decisions"
import { OpenOutputButton, useOpenOutput } from "~/chat/open-output"
import { RowActions } from "~/chat/row-sheet"
import { CommandBlock, SnippetBlock } from "~/chat/tools/command"
import { useFoldKey } from "~/chat/services"
import { DecisionAnswerBody } from "~/chat/tools/decision-answer"
import { Delegated } from "~/chat/tools/delegated"
import { EditBody } from "~/chat/tools/edit"
import { BodyFold, Caption, Entries, JsonBlock, LiveTail, NotApplied, TextBlock, type BodyProps } from "~/chat/tools/kit"
import { Fold, ToolLine } from "~/chat/tools/line"
import { McpBody } from "~/chat/tools/mcp"
import { NestedOutputBox, useOutputBox } from "~/chat/tools/output-box"
import { IndexBody, ReadCodeBody } from "~/chat/tools/read"
import { GraphBody, GrepBody } from "~/chat/tools/search"
import { ShellBody } from "~/chat/tools/shell"
import { PeersBody, TasksBody } from "~/chat/tools/task"
import { AnswersBody, EnvironmentBody, InstructionsBody, MarkdownBody, MemoryBody, PlainBody, SkillBody, TodoBody, WrittenBody } from "~/chat/tools/text"
import { CodeBlock } from "~/markdown/code-block"
import { toolIcons } from "~/ui/icons"

type Body<K extends OutputKind> = ComponentType<BodyProps<OutputOf<K>>>
type MediaKind = "Image" | "SavedImage" | "HtmlRender" | "SvgRender"

/** Outputs whose media shows under the row of the call the conversation
 * shows, so their body only names it, never spells out its bytes. */
const MEDIA: ReadonlySet<OutputKind> = new Set<MediaKind>(["Image", "SavedImage", "HtmlRender", "SvgRender"])

/** Every other output kind the server sends, by the key it sends it under.
 * Add a kind here, as nothing else chooses a body. The three edit kinds share
 * one body, so a proposed change and the change applied are the same component. */
const BODIES: { [K in Exclude<OutputKind, MediaKind>]: Body<K> } = {
  Plain: PlainBody,
  Markdown: MarkdownBody,
  ReadDir: PlainBody,
  ReadCode: ReadCodeBody,
  Diff: EditBody,
  WriteCode: EditBody,
  Patch: EditBody,
  TodoList: TodoBody,
  Answers: AnswersBody,
  GrepResult: GrepBody,
  Index: IndexBody,
  Memory: MemoryBody,
  Skill: SkillBody,
  SourceCodeGraph: GraphBody,
  Shell: ShellBody,
  Environment: EnvironmentBody,
  Batch: BatchBody,
  Instructions: InstructionsBody,
  Tasks: TasksBody,
  Peers: PeersBody,
  Mcp: McpBody,
  Code: CodeBody,
  Sheet: PlainBody,
  Drawing: PlainBody,
  Graph: PlainBody,
  Typst: WrittenBody,
  Pdf: WrittenBody,
  Docs: WrittenBody,
}

/** What a value no body is known for reads as: its text, else its JSON. */
export function FallbackBody({ value }: { value: unknown }) {
  if (typeof value === "string") return <TextBlock text={value} />
  const text = typeof value === "object" && value !== null && "text" in value ? value.text : undefined
  return typeof text === "string" ? <TextBlock text={text} /> : <JsonBlock value={value} />
}

/** The one way any call's output is drawn, wherever it sits: the body its
 * kind names, else its text or its JSON. A call inside a batch or a snippet
 * comes back here one level deeper. */
export function OutputView({ output, depth, runner, input }: { output: ToolOutput; depth: number; runner?: Runner; input?: unknown }) {
  if (depth >= MAX_NESTING) return <Text className="text-xs text-muted-foreground">{TOO_DEEP}</Text>
  const kind = kindOf(output)
  if ("SavedImage" in output) {
    const dimensions = renderScreenshot(output.SavedImage)
    if (dimensions) return <Caption>{dimensions}</Caption>
  }
  if (MEDIA.has(kind)) return outputMedia(output).map((item) => <Caption key={mediaKey(item)}>{item.title}</Caption>)
  const value = (output as Record<string, unknown>)[kind]
  if (!Object.hasOwn(BODIES, kind)) return <FallbackBody value={value} />
  const Drawn = BODIES[kind as keyof typeof BODIES] as Body<OutputKind>
  return <Drawn value={value as never} depth={depth} runner={runner} input={input} />
}

/** One call inside another, drawn by the same header as a call of the turn's
 * own, its change landed or not as this call ended, whatever became of the
 * call around it. It opens on its own once it fails, until the reader opens
 * or closes it, which it keeps under its full id past its parent's row. While
 * it runs, the last lines it printed show under its body, in an output box for
 * a shell command, which stays as it is once the command ends while the row
 * stays drawn, and a child it delegated to opens from under it. */
function NestedRow({ call, depth, scope }: { call: NestedCall; depth: number; scope: string }) {
  const output = useMemo(() => parsedOutput(call.output), [call.output])
  const [open, setOpen] = useOpen(useFoldKey(call.ranBy?.id ?? scope), nestedOpened(call, output))
  const ended = !isOpen(call.execution) && call.execution !== "unknown"
  const entry = toolEntry(null, call.tool)
  const box = useOutputBox(entry.drafts === "command", call.execution, call.ranBy?.id)
  const header = nestedHeader(call, output)
  const parts = open && box.held ? boxedHeader(header) : header
  const openOutput = useOpenOutput(call.ranBy && { id: call.ranBy.id, call: { toolName: call.tool, execution: call.execution } })
  return (
    <RowActions target={{ kind: "nested", call }} label={rowName(parts)}>
      {(actions) => (
        <View testID="nested-call" className="gap-1">
          <Fold line={<ToolLine parts={parts} icon={toolIcons[entry.icon]} />} open={open} toggle={() => setOpen(!open)} onLongPress={actions} action={openOutput && <OpenOutputButton onPress={openOutput} />}>
            <BodyFold value={scope}>
              <View className="ml-5 gap-1">
                {call.source &&
                  (isShellLanguage(call.source.language) ? (
                    <CommandBlock command={call.source.code} drafting={call.execution === "drafting"} />
                  ) : call.source.language === SNIPPET_LANGUAGE ? (
                    <SnippetBlock source={call.source.code} />
                  ) : (
                    <CodeBlock text={call.source.code} language={call.source.language} />
                  ))}
                {box.held ? (
                  <NestedOutputBox call={call} output={output} />
                ) : (
                  <>
                    {call.answer ? (
                      <DecisionAnswerBody answer={call.answer} />
                    ) : output ? (
                      <NotApplied value={ended && call.execution !== "succeeded"}>
                        <OutputView output={output} depth={depth + 1} runner={call.ranBy} input={call.input} />
                      </NotApplied>
                    ) : (
                      call.output !== undefined && <FallbackBody value={call.output} />
                    )}
                    {call.error && <Text selectable className="text-sm text-destructive">{call.error}</Text>}
                    {call.ranBy && isOpen(call.execution) && <LiveTail id={call.ranBy.key} child={call.ranBy.id} />}
                  </>
                )}
              </View>
            </BodyFold>
          </Fold>
          <DecisionChips decisions={call.decisions} />
          {call.tool === DELEGATING_TOOL && call.ranBy && <Delegated callId={call.ranBy.id} input={call.input} />}
        </View>
      )}
    </RowActions>
  )
}

/** Calls inside the call `scope` names, a page at a time, each a row of its own. */
function NestedCalls({ calls, depth, scope }: { calls: readonly NestedCall[]; depth: number; scope: string }) {
  return (
    <View testID="nested-calls" className="gap-1">
      <Entries entries={calls}>{(call, index) => <NestedRow key={index} call={call} depth={depth} scope={`${scope}/${index}`} />}</Entries>
    </View>
  )
}

/** Each call of a batch as a row of its own, nested under the batch, with
 * the decisions taken about it at any depth, or the text of a result saved
 * before batches listed their calls. */
function BatchBody({ value, depth, runner }: BodyProps<OutputOf<"Batch">>) {
  const decisions = useContext(CallDecisions)
  const calls = useMemo(() => batchCalls(value.entries, runner, decisions), [value.entries, runner, decisions])
  if (calls.length === 0) return value.text ? <TextBlock text={value.text} /> : null
  return <NestedCalls calls={calls} depth={depth} scope={runner?.id ?? ""} />
}

/** A snippet: its source, the host calls it made as rows of their own, what
 * it printed, what it returned, and how it ended where it did not end well. */
function CodeBody({ value, depth, runner, input }: BodyProps<OutputOf<"Code">>) {
  const decisions = useContext(CallDecisions)
  const calls = useMemo(() => snippetCalls(value.calls, runner, decisions), [value.calls, runner, decisions])
  const source = value.code || snippetSource(input)
  const ending = snippetEnding(value.outcome)
  return (
    <>
      {source !== "" && <SnippetBlock source={source} />}
      {calls.length > 0 && <NestedCalls calls={calls} depth={depth} scope={runner?.id ?? ""} />}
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
