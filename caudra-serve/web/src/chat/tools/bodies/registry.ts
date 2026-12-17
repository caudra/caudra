import type { ComponentType } from "react"

import type { ToolOutput } from "@/acp/structured"
import type { Place } from "#web/chat/file-link"
import { BatchBody } from "#web/chat/tools/bodies/batch"
import { CodeBody } from "#web/chat/tools/bodies/code"
import { EditBody } from "#web/chat/tools/bodies/edit"
import type { BodyProps } from "#web/chat/tools/bodies/kit"
import { kindOf, type OutputKind, type OutputOf } from "@/chat/tools/output"
import { McpBody } from "#web/chat/tools/bodies/mcp"
import { DocsBody, DrawingBody, GraphFileBody, HtmlBody, ImageBody, PdfBody, SavedImageBody, SheetBody, SvgBody, TypstBody } from "#web/chat/tools/bodies/media"
import { FallbackBody } from "#web/chat/tools/bodies/output"
import { IndexBody, ReadCodeBody } from "#web/chat/tools/bodies/read"
import { GraphBody, GrepBody } from "#web/chat/tools/bodies/search"
import { ShellBody } from "#web/chat/tools/bodies/shell"
import { PeersBody, TasksBody, TodoBody } from "#web/chat/tools/bodies/task"
import { AnswersBody, EnvironmentBody, InstructionsBody, MarkdownBody, MemoryBody, PlainBody, SkillBody } from "#web/chat/tools/bodies/text"

/** How one kind of output is drawn: what its group is called, its body, and
 * where the workbench shows it whole, if anywhere. */
interface OutputEntry<K extends OutputKind> {
  label: string
  Body: ComponentType<BodyProps<OutputOf<K>>>
  place?: (value: OutputOf<K>) => Place | null
}

/** Every output kind the server sends, by the key it sends it under. Add a kind
 * here; nothing else chooses a body. The three edit kinds share one body, so a
 * proposed change and the change applied are the same component. */
const OUTPUTS: { [K in OutputKind]: OutputEntry<K> } = {
  Plain: { label: "Output", Body: PlainBody },
  Markdown: { label: "Response", Body: MarkdownBody },
  ReadDir: { label: "Directory", Body: PlainBody },
  ReadCode: { label: "Read file", Body: ReadCodeBody, place: ({ path, start_line }) => ({ file: `${path}:${start_line}` }) },
  Diff: { label: "Edit file", Body: EditBody, place: ({ path }) => ({ diff: path }) },
  WriteCode: { label: "Write file", Body: EditBody, place: ({ path }) => ({ file: path }) },
  Patch: { label: "Patch", Body: EditBody, place: ({ files }) => (files.length === 1 ? { diff: files[0].path } : null) },
  TodoList: { label: "Plan", Body: TodoBody },
  Answers: { label: "Answers", Body: AnswersBody },
  GrepResult: { label: "Search", Body: GrepBody },
  Index: { label: "Index", Body: IndexBody, place: (value) => (value.kind === "file" ? { file: value.path } : null) },
  Memory: { label: "Memory", Body: MemoryBody },
  Skill: { label: "Skill", Body: SkillBody },
  SourceCodeGraph: { label: "Source graph", Body: GraphBody },
  Shell: { label: "Shell", Body: ShellBody },
  Environment: { label: "Environment", Body: EnvironmentBody },
  Batch: { label: "Batch", Body: BatchBody },
  Instructions: { label: "Instructions", Body: InstructionsBody },
  Image: { label: "Image", Body: ImageBody },
  SavedImage: { label: "Saved image", Body: SavedImageBody },
  HtmlRender: { label: "Rendered page", Body: HtmlBody },
  SvgRender: { label: "Rendered SVG", Body: SvgBody },
  Sheet: { label: "Spreadsheet", Body: SheetBody, place: ({ path }) => ({ file: path }) },
  Drawing: { label: "Drawing", Body: DrawingBody, place: ({ path }) => ({ file: path }) },
  Graph: { label: "Graph", Body: GraphFileBody, place: ({ path }) => ({ file: path }) },
  Typst: { label: "Typst", Body: TypstBody, place: ({ path }) => ({ file: path }) },
  Pdf: { label: "PDF", Body: PdfBody, place: ({ path }) => ({ file: path }) },
  Docs: { label: "Document", Body: DocsBody, place: ({ path }) => ({ file: path }) },
  Tasks: { label: "Tasks", Body: TasksBody },
  Peers: { label: "Peers", Body: PeersBody },
  Mcp: { label: "MCP", Body: McpBody },
  Code: { label: "Code", Body: CodeBody },
}
const GENERIC: OutputEntry<OutputKind> = { label: "Tool output", Body: FallbackBody }

/** The entry for an output kind, or the generic one for a kind this page does not know. */
export function bodyOf(kind: string): OutputEntry<OutputKind> {
  return Object.hasOwn(OUTPUTS, kind) ? (OUTPUTS[kind as OutputKind] as unknown as OutputEntry<OutputKind>) : GENERIC
}

/** Where the workbench shows `output` whole, if it shows it at all. */
export function placeOf(output: ToolOutput): Place | null {
  const kind = kindOf(output)
  return bodyOf(kind).place?.((output as Record<string, unknown>)[kind] as OutputOf<OutputKind>) ?? null
}
