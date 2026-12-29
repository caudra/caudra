import { z } from "zod"
import { documentSchema, drawingOutputSchema, graphOutputSchema, htmlRenderSchema, sheetOutputSchema, storedMediaSchema, svgRenderSchema } from "../media/schema"
import { commissionStateSchema } from "@/inbox/api"
import { taskOutputSchema } from "@/acp/tasks"
import { refusalSchema } from "@/spaces/refusal"

export const STRUCTURED_OUTPUT_CAPABILITY = { "caudra/structuredOutput": 1 } as const
export const STRUCTURED_OUTPUT_INLINE_BYTES = 256 * 1024
export const STRUCTURED_OUTPUT_PAGE_BYTES = 64 * 1024

const count = z.number().int().nonnegative()
const strings = z.array(z.string())
const json = z.json()
const instructions = z.array(z.strictObject({ path: z.string(), content: z.string() }))
const effect = z.enum(["read_only", "isolated", "orchestrator", "mutating", "unknown"])
const textOutput = z.strictObject({
  text: z.string(), instructions: instructions.optional(), state: json.optional(),
  lua_provenance: z.strictObject({ plugin: z.string(), contract: z.string(), error_restore_allowed: z.boolean() }).optional(),
})
export const todoItemSchema = z.strictObject({
  content: z.string(), status: z.enum(["pending", "in_progress", "completed", "cancelled"]),
  priority: z.enum(["high", "medium", "low"]),
})
export const patchedFileSchema = z.strictObject({
  path: z.string(), patch: z.string(), additions: count, deletions: count, truncated: z.boolean().optional(),
})
const toolInput = z.union([
  z.strictObject({ Code: z.strictObject({ language: z.string(), code: z.string() }) }),
  z.strictObject({ Script: z.strictObject({ language: z.string(), code: z.string() }) }),
])
const provenanceSchema = z.enum(["early", "adopted", "abandoned"])
/** What a call inside another one answered. One this client cannot read is left out, so the call keeps its status. */
const nestedOutput = json.superRefine((value, ctx) => {
  const result = toolOutputSchema.safeParse(value)
  if (!result.success) ctx.addIssue({ code: "custom", message: "Invalid nested ToolOutput" })
}).optional().catch(undefined)
export const batchEntrySchema = z.strictObject({
  tool: z.string(), effect, summary: z.string(),
  status: z.enum(["Drafting", "Pending", "AwaitingApproval", "Running", "Success", "Error"]),
  input: toolInput.optional(), raw_input: json.optional(), output: nestedOutput,
  annotation: z.string().optional(), model_suffix: z.string().optional(),
  provenance: provenanceSchema.optional().catch(undefined), revised: z.boolean().optional().catch(undefined),
})
const range = z.strictObject({ start_line: count, end_line: count })
const indexCommon = {
  path: z.string(), relative_path: z.string(), truncated: z.boolean(),
  instructions: instructions.optional(), state: json.optional(),
}
const indexOutput = z.discriminatedUnion("kind", [
  z.strictObject({ ...indexCommon, kind: z.literal("file"), language: z.string(), skeleton: z.string(), source_line_count: count, parse_error: z.boolean(),
    lines: z.array(z.strictObject({ output_line: count, text: z.string(), semantic: z.enum(["section", "item", "dimmed", "plain"]), body: z.string().nullable(), source_range: range.nullable() })),
  }),
  z.strictObject({ ...indexCommon, kind: z.literal("directory"), total_count: count, listing: z.string(),
    entries: z.array(z.strictObject({ name: z.string(), kind: z.enum(["directory", "file"]) })),
  }),
])
const memoryOrigin = z.strictObject({ kind: z.literal("file"), path: z.string() })
const memoryNote = z.strictObject({ name: z.string(), tokens: count, tags: strings.optional(), origin: memoryOrigin, body: z.string() })
const memoryNotice = { notices: strings.optional() }
const memoryOutput = z.discriminatedUnion("kind", [
  z.strictObject({ kind: z.literal("notes"), directory: z.string().optional(), notes: z.array(memoryNote), ...memoryNotice }),
  z.strictObject({ kind: z.literal("index"), directory: z.string().optional(), groups: z.array(z.strictObject({ tag: z.string(), notes: z.array(memoryNote.omit({ tags: true, body: true })) })), ...memoryNotice }),
  z.strictObject({ kind: z.literal("lines"), heading: z.string(), lines: z.array(z.strictObject({ id: count, count, text: z.string(), pending: z.boolean().optional() })), ...memoryNotice }),
  z.strictObject({ kind: z.literal("hits"), query: z.string(), hits: z.array(z.strictObject({ seq: count, name: z.string(), heading: z.string(), line: z.string().optional(), path: z.string().optional(), collection: z.string().optional() })), ...memoryNotice }),
])
export const shellOutputSchema = z.strictObject({
  model_text: z.string(), relative_workdir: z.string(), timeout_ms: count, duration_ms: count,
  exit_code: z.number().int().nullable(), signal: z.number().int().nullable(),
  timed_out: z.boolean(), output_limit_exceeded: z.boolean(), final_sequence: count,
  stdout_utf8_bytes: count, stderr_utf8_bytes: count, stdout: z.string(), stderr: z.string(),
  stdout_capture_truncated: z.boolean(), stderr_capture_truncated: z.boolean(),
  stdout_preview_truncated: z.boolean(), stderr_preview_truncated: z.boolean(),
  stdout_redraws_collapsed: count, stderr_redraws_collapsed: count,
  filter: z.strictObject({ stages: strings, unfiltered_utf8_bytes: count, filtered_utf8_bytes: count }).nullable(),
})
const answer = z.strictObject({ header: z.string(), labels: strings, by: z.enum(["user", "autopilot"]).optional() })
const mcpInteraction = z.strictObject({ message: z.string(), url: z.string().optional(), action: z.enum(["accept", "decline", "cancel"]), by: z.enum(["user", "autopilot"]).optional(), answers: z.array(z.tuple([z.string(), z.string()])).optional() })
const mcpOutput = z.strictObject({
  blocks: z.array(z.discriminatedUnion("kind", [
    z.strictObject({ kind: z.literal("text"), text: z.string() }),
    z.strictObject({ kind: z.literal("image"), mime_type: z.string().optional(), bytes: count }),
    z.strictObject({ kind: z.literal("audio"), mime_type: z.string().optional(), bytes: count }),
    z.strictObject({ kind: z.literal("resource"), uri: z.string(), mime_type: z.string().optional(), text: z.string().optional(), bytes: count.optional() }),
    z.strictObject({ kind: z.literal("resource_link"), uri: z.string(), name: z.string().optional(), mime_type: z.string().optional() }),
    z.strictObject({ kind: z.literal("structured"), value: json }),
    z.strictObject({ kind: z.literal("excerpt"), text: z.string() }),
  ])),
  structured: json.optional(), kind: z.string().optional(), title: z.string().optional(),
  is_error: z.boolean().optional(), interactions: z.array(mcpInteraction).optional(), schema_mismatch: z.string().optional(),
})
export const codeCallSchema = z.strictObject({
  server: z.string(), tool: z.string(), called_as: z.string().optional(), title: z.string().optional(), input: json,
  status: z.enum(["running", "success", "error", "refused"]), output: mcpOutput.optional(), error: z.string().optional(),
  failure: z.string().optional(), refusal: refusalSchema.optional().catch(undefined), duration_ms: count.optional(), interactions: z.array(mcpInteraction).optional(), helper: z.string().optional(),
  hosted: z.strictObject({ tool: z.string(), source: z.string().optional(), effect, input: toolInput.optional(), output: nestedOutput, annotation: z.string().optional() }).optional(),
})
const codeOutput = z.strictObject({
  code: z.string(), calls: z.array(codeCallSchema).optional(), stdout: z.string().optional(), result: z.string().optional(),
  outcome: z.discriminatedUnion("status", [
    z.strictObject({ status: z.literal("running") }), z.strictObject({ status: z.literal("completed") }),
    z.strictObject({ status: z.literal("cancelled") }),
    z.strictObject({ status: z.literal("raised"), kind: z.string(), message: z.string(), code: z.string().optional(), suggestions: z.array(z.string()).optional() }),
    z.strictObject({ status: z.literal("rejected"), message: z.string() }),
    z.strictObject({ status: z.literal("limited"), message: z.string() }),
    z.strictObject({ status: z.literal("unavailable"), message: z.string() }),
    z.strictObject({ status: z.literal("timed_out"), after_secs: count }),
  ]),
  state_note: z.string().optional(), printed_repeats: z.array(count).optional(), result_repeats: count.optional(),
  duration_ms: count.optional(),
  unobserved: z.strictObject({
    rejections: z.array(z.strictObject({ name: z.string(), message: z.string(), code: z.string().optional() })).optional(),
    more: count.optional(),
  }).optional(),
  printed_truncated: z.boolean().optional(),
})
export const taskCardSchema = z.strictObject({
  kind: z.string(), owner: json, shell: json.optional(), task_id: z.string(), invocation_id: z.string(),
  call_id: z.string(), root_call_id: z.string(), label: z.string(), state: z.string(), background: z.boolean(), mode: z.string(),
  generation: count, created_at: count, updated_at: count, result: json.optional(),
  output_ref: z.strictObject({ id: z.string(), byte_count: count, line_count: count }).optional(),
  result_preview: z.string().optional(), result_truncated: z.boolean(), reports: strings.optional(), reports_truncated: z.boolean(), duration_ms: count.optional(),
})
/** A commission as an agent's tool saw it: the fields a card shows, of
 * text the assignee wrote, which is untrusted. */
export const peerCommissionSchema = z.object({
  id: z.string(), assignee: z.string(), state: commissionStateSchema, approval: z.string(),
  result: z.string().nullable(), reason: z.string().nullable(), progress: z.string().nullable(), revision: count,
  live: z.object({ session: z.string(), node: z.string(), attempt: count }).optional(),
})
const peerNoteSchema = z.object({ seq: count, kind: z.string(), body: z.string(), created_ms: count })
const peers = z.discriminatedUnion("kind", [
  z.strictObject({ kind: z.literal("sessions"), sessions: z.array(json) }),
  z.strictObject({ kind: z.literal("sent"), target: z.string(), receipt: json }),
  z.strictObject({ kind: z.literal("published"), receipt: json }),
  z.strictObject({ kind: z.literal("topics"), topics: z.array(json) }),
  z.strictObject({ kind: z.literal("history"), page: json }),
  z.strictObject({ kind: z.literal("work"), work: z.array(json) }),
  z.strictObject({ kind: z.literal("reported"), work: json }),
  z.strictObject({ kind: z.literal("commission"), commission: peerCommissionSchema, receipt: json.nullable(), notes: z.array(peerNoteSchema).optional(), alias: z.string().optional() }),
  z.strictObject({ kind: z.literal("commissions"), commissions: z.array(peerCommissionSchema) }),
])
const imageSource = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("base64"), media_type: z.string(), data: z.string() }),
  z.strictObject({ type: z.literal("media"), media_type: z.string(), sha256: z.string(), bytes: count, width: count.optional(), height: count.optional() }),
])
/** What a `typst` call did: `written` names the files a compilation or `new` wrote and `media` a
 * compilation's versions, in the same order; `shown` names the pages a preview rendered and
 * `previews` holds their images; `templates` lists what `templates` found. */
const typstOutputSchema = z.strictObject({
  action: z.enum(["compile", "check", "preview", "templates", "new"]), path: z.string(), written: strings.optional(), media: z.array(storedMediaSchema).optional(),
  pages: count, shown: z.array(count).optional(), previews: z.array(imageSource).optional(),
  templates: z.array(z.strictObject({ name: z.string(), description: z.string(), source: z.enum(["builtin", "user", "project"]) })).optional(),
  errors: count, warnings: count, text: z.string(),
})
/** What a `pdf` call did: `other` is a diff's second PDF, `written` names the images `images` wrote and
 * `media` their versions, `shown` names the pages a render drew and `previews` holds their images. */
const pdfOutputSchema = z.strictObject({
  action: z.enum(["info", "text", "render", "images", "diff"]), path: z.string(), other: z.string().optional(), pages: count,
  written: strings.optional(), media: z.array(storedMediaSchema).optional(), shown: z.array(count).optional(),
  previews: z.array(imageSource).optional(), changed_ratio: z.number().optional(), text: z.string(),
})
/** What a `docs` call did: `to` is what `read` gave or `convert` wrote, `written` the file `convert`
 * wrote; the counts are what `info` found, the lines `read` gave, or the pages of a PDF. */
const docsOutputSchema = z.strictObject({
  action: z.enum(["info", "read", "convert"]), path: z.string(), format: z.enum(["docx", "doc", "pptx", "ppt", "xlsx", "xls"]),
  to: z.enum(["markdown", "text", "pdf"]).optional(), written: z.string().optional(), pages: count.optional(),
  slides: count.optional(), sheets: count.optional(), lines: count.optional(), comments: count.optional(),
  changes: count.optional(), cut: z.boolean().optional(), text: z.string(),
})

const renderOutput = z.union([z.strictObject({ HtmlRender: htmlRenderSchema }), z.strictObject({ SvgRender: svgRenderSchema })])
export const toolOutputSchema = z.union([
  z.strictObject({ Plain: textOutput }), z.strictObject({ Markdown: textOutput }), z.strictObject({ ReadDir: textOutput }),
  z.strictObject({ ReadCode: z.strictObject({ path: z.string(), start_line: count, lines: strings, total_lines: count, instructions: instructions.nullable() }) }),
  z.strictObject({ Diff: z.strictObject({ path: z.string(), before: z.string(), after: z.string(), summary: z.string() }) }),
  z.strictObject({ TodoList: z.array(todoItemSchema) }),
  z.strictObject({ Answers: z.union([z.array(answer), z.strictObject({ answers: z.array(answer), note: z.string() })]) }),
  z.strictObject({ WriteCode: z.strictObject({ path: z.string(), byte_count: count, lines: strings }) }),
  z.strictObject({ Patch: z.strictObject({ files: z.array(patchedFileSchema), applied: z.boolean().optional() }) }),
  z.strictObject({ GrepResult: z.strictObject({ entries: z.array(z.strictObject({ path: z.string(), groups: z.array(z.strictObject({ lines: z.array(z.strictObject({ line_nr: count, text: z.string(), is_match: z.boolean() })) })) })), capped: z.strictObject({ files_scanned: count, files_listed: count }).optional() }) }),
  z.strictObject({ Index: indexOutput }), z.strictObject({ Memory: memoryOutput }),
  z.strictObject({ Skill: z.strictObject({ location: z.string(), body: z.string() }) }),
  z.strictObject({ SourceCodeGraph: z.strictObject({ headline: z.string(), footer: z.string(), state: json.optional(),
    rows: z.array(z.strictObject({ name: z.string(), kind: z.string(), path: z.string(), line_start: count, line_end: count, inbound: count.optional(), outbound: count.optional(), hops: count.optional(), test_scope: z.boolean(), sites: strings.optional(), sites_withheld: count.optional(), name_only: z.boolean().optional() })),
    source: z.strictObject({ path: z.string(), kind: z.string(), line_start: count, lines: strings, whole_file_reason: z.string().optional() }).optional(),
  }) }),
  z.strictObject({ Shell: shellOutputSchema }),
  z.strictObject({ Environment: z.strictObject({ headline: z.string(), summary: z.string(), facts: z.array(z.strictObject({ label: z.string(), value: z.string() })), commands: z.array(z.strictObject({ id: z.string(), available: z.boolean(), version: z.string().nullish() })) }) }),
  z.strictObject({ Batch: z.strictObject({ entries: z.array(batchEntrySchema), text: z.string() }) }),
  z.strictObject({ Instructions: z.strictObject({ blocks: instructions }) }),
  z.strictObject({ Image: z.strictObject({ source: imageSource, text: z.string() }) }),
  z.strictObject({ SavedImage: z.strictObject({ path: z.string(), text: z.string(), media: storedMediaSchema.optional(), generated: z.strictObject({ model: z.string(), cost: json }).optional() }) }),
  ...renderOutput.options,
  z.strictObject({ Sheet: sheetOutputSchema }),
  z.strictObject({ Drawing: drawingOutputSchema }),
  z.strictObject({ Graph: graphOutputSchema }),
  z.strictObject({ Typst: typstOutputSchema }),
  z.strictObject({ Pdf: pdfOutputSchema }),
  z.strictObject({ Docs: docsOutputSchema }),
  z.strictObject({ Tasks: z.array(taskCardSchema) }),
  z.strictObject({ Peers: peers }), z.strictObject({ Mcp: mcpOutput }), z.strictObject({ Code: codeOutput }),
])

export const deferredOutputSchema = z.strictObject({
  deferred: z.literal(true), bytes: count, handle: z.string(),
  renders: z.array(z.strictObject({ path: z.array(count), output: renderOutput })).optional(),
  refusals: z.array(z.strictObject({ path: z.array(count), refusal: refusalSchema })).optional().catch(undefined),
})
const verbsSchema = z.strictObject({ plain: z.string(), present: z.string(), past: z.string() })
export const cardHintsSchema = z.strictObject({
  collapsed: z.boolean(), compact: z.boolean(), write: z.boolean(), row: z.boolean(),
  live: z.enum(["script", "markdown", "json"]).nullable(), label: z.string(),
  family: z.string().nullable().optional(), verbs: verbsSchema.nullable().optional(), window: z.boolean().optional(),
})
export const toolStageSchema = z.enum(["drafting", "awaitingApproval"])
export const toolOutcomeSchema = z.enum(["cancelled", "timeout", "denied", "not_found", "invalid_input", "other"])
/** Why a run was left behind. A reason this page does not know reads as `other`. */
const abandonReasonSchema = z.enum(["stream_reset", "not_claimed", "turn_ended", "other"])
const abandonedSchema = z.object({ reason: abandonReasonSchema.catch("other"), finished: z.boolean() })
export const toolPreviewSchema = z.strictObject({
  preview: z.string().nullable(), size: z.string().nullable(), body: z.string().nullable(),
  roster: z.array(batchEntrySchema).nullable(), todos: z.array(todoItemSchema).nullable(), patch: z.array(patchedFileSchema).nullable(),
  delegations: z.array(z.strictObject({ parent_tool_use_id: z.string(), name: z.string().optional(), prompt: z.string().optional(), task_id: z.string().optional() })),
  complete: z.boolean(),
})
export const structuredToolSchema = z.looseObject({
  documents: z.array(documentSchema).optional(),
  output: z.union([toolOutputSchema, deferredOutputSchema]).optional(),
  preview: z.union([toolPreviewSchema, deferredOutputSchema]).optional(), card: cardHintsSchema.optional(),
  annotation: z.string().nullable().optional(), toolName: z.string().optional(), structuredOnly: z.boolean().optional(),
  stage: toolStageSchema.nullable().optional().catch(undefined), outcome: toolOutcomeSchema.nullable().optional().catch("other"),
  durationMs: count.optional().catch(undefined), resultTokens: count.optional().catch(undefined),
  provenance: provenanceSchema.nullable().optional().catch(undefined), revised: z.literal(true).optional().catch(undefined),
  abandoned: abandonedSchema.nullable().optional().catch(undefined),
  laidOut: z.record(z.string(), z.string()).optional().catch(undefined),
})
export const outputPageSchema = z.strictObject({
  handle: z.string(), bytes: count, offset: count, nextOffset: count.nullable(), text: z.string(),
})

const tokenUsage = z.strictObject({ input_tokens: count, output_tokens: count, reasoning_output_tokens: count.optional(), cache_creation_input_tokens: count, cache_read_input_tokens: count })
const decisionAnchor = z.union([z.strictObject({ history: count }), z.strictObject({ tool: z.string() })])
const decisionFields = { feature: z.string(), anchor: decisionAnchor, label: z.string().optional(), chip: z.string().optional() }
const screening = z.enum(["flagged", "timed_out", "unreachable", "busy", "out_of_time", "failed", "partial", "too_large", "interrupted", "unreadable"])
const waitingDecision = z.strictObject({ ...decisionFields, cause: z.string().optional(), details: strings.optional() })
/** `message_id` names the user message a consumed item became, where it became one. */
const queueItem = z.strictObject({ id: count, message_id: z.string().nullable().optional(), text: z.string() })
const turnTotalsSchema = z.strictObject({ type: z.literal("turnTotals"), messageId: z.string(), usage: tokenUsage, costUsd: z.number().nullable(), model: z.string(), provider: z.string(), durationMs: count.nullable() })
const carriedTurnTotalsSchema = z.object({ caudra: z.object({ turnTotals: turnTotalsSchema }) })
/** A request its provider sent no output for yet. */
const requestWaitSchema = z.object({ provider: z.string(), model: z.string(), accepted: z.boolean(), elapsed_ms: count, slow_after_ms: count })
export const structuredEventSchema = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("shellOutput"), toolCallId: z.string(), tail: z.string(), bytes: count, lines: count.optional() }),
  taskOutputSchema.extend({ type: z.literal("taskOutput") }),
  z.strictObject({ type: z.literal("turnUsage"), usage: tokenUsage, costUsd: z.number().nullable(), model: z.string(), provider: z.string() }),
  turnTotalsSchema,
  z.strictObject({ type: z.literal("thinkingDuration"), messageId: z.string(), durationMs: count }),
  z.strictObject({ type: z.literal("tool_annotation"), id: z.string(), annotation: z.string() }),
  z.strictObject({ type: z.literal("decision"), ...decisionFields, mode: z.enum(["off", "shadow", "advise", "enforce"]), outcome: z.enum(["acted", "shadow", "fell_back"]), summary: z.string(), details: strings, screening: screening.optional().catch(undefined), tone: z.enum(["shadow", "acted", "loud"]).optional().catch(undefined) }),
  waitingDecision.extend({ type: z.literal("decision_pending"), tone: z.literal("pending").optional(), phase: z.enum(["queued", "retrying"]).optional() }),
  waitingDecision.extend({ type: z.literal("decision_settled"), tone: z.literal("quiet").optional() }),
  z.strictObject({ type: z.literal("model_usage"), usage: tokenUsage, cost: z.number().nullable(), billing: z.enum(["api", "subscription"]), provider: z.string(), model: z.string(), purpose: z.string(), account: z.string().optional() }),
  z.strictObject({ type: z.literal("compacting") }), z.strictObject({ type: z.literal("compaction_done") }), z.strictObject({ type: z.literal("queue_drained") }),
  queueItem.extend({ type: z.literal("queue_item_consumed") }), z.strictObject({ type: z.literal("queue_batch_consumed"), items: z.array(queueItem) }),
  z.strictObject({ type: z.literal("task_guidance_queued"), task_id: z.string(), id: count, text: z.string(), interrupt: z.boolean(), superseded: count.nullable() }),
  z.strictObject({
    type: z.literal("notice"), kind: z.string(), tone: z.enum(["info", "success", "warning", "error", "autopilot"]),
    text: z.string(), observation: z.boolean().optional(), slot: z.string().optional(),
  }),
  z.strictObject({ type: z.literal("task_transcript_saved"), taskId: z.string(), invocationId: z.string(), messages: count, snapshotId: z.string().nullable().optional(), rewritten: z.boolean().optional() }),
  z.strictObject({ type: z.literal("stream_reset"), messageId: z.string() }),
  z.strictObject({
    type: z.literal("injected"), text: z.string(), message_id: z.string().optional(),
    task_event: json.optional(), peer_event: json.optional(), automation_event: json.optional(), autopilot_event: json.optional(),
  }),
  z.strictObject({ type: z.literal("tool_pending"), id: z.string(), name: z.string() }),
  z.strictObject({ type: z.literal("batch_progress"), id: z.string(), index: count, entry: batchEntrySchema }),
  z.strictObject({ type: z.literal("code_progress"), id: z.string(), index: count, call: codeCallSchema }),
  z.strictObject({ type: z.literal("prompt_progress"), processed: count, total: count, cache: count }),
  z.strictObject({ type: z.literal("retry"), attempt: count, message: z.string(), delay_ms: count }),
  z.strictObject({ type: z.literal("request_wait"), wait: requestWaitSchema.nullable() }),
])
/** Events the chat reads that the session's controls read too. */
export const RUNTIME_SHARED: ReadonlySet<string> = new Set(["retry", "request_wait"])
export const structuredEventNotificationSchema = z.strictObject({
  sessionId: z.string(), runId: count.nullable(), eventId: z.string().optional(), event: z.union([structuredEventSchema, deferredOutputSchema]),
})

export type ToolOutput = z.infer<typeof toolOutputSchema>
export type BatchEntry = z.infer<typeof batchEntrySchema>
export type CodeCall = z.infer<typeof codeCallSchema>
export type CardHints = z.infer<typeof cardHintsSchema>
export type ToolPreview = z.infer<typeof toolPreviewSchema>
export type DeferredOutput = z.infer<typeof deferredOutputSchema>
export type StructuredEvent = z.infer<typeof structuredEventSchema>
export type StructuredNotification = z.infer<typeof structuredEventNotificationSchema>
export type StructuredTool = z.infer<typeof structuredToolSchema>
export type OutputPage = z.infer<typeof outputPageSchema>
export type ToolStage = z.infer<typeof toolStageSchema>
export type ToolOutcome = z.infer<typeof toolOutcomeSchema>
export type AbandonReason = z.infer<typeof abandonReasonSchema>
export type Abandonment = z.infer<typeof abandonedSchema>
const structuredMetaSchema = z.object({ caudra: structuredToolSchema })
const attributionSchema = z.object({
  caudra: z.object({ model: z.string().min(1).optional().catch(undefined), thinking: z.string().min(1).nullable().optional().catch(undefined) }),
})

/** Who wrote a message, as the first chunk of it says: the model, and its thinking level where it has one. */
export interface Attribution {
  model?: string
  thinking?: string | null
}

export function attribution(meta: unknown): Attribution {
  const envelope = attributionSchema.safeParse(meta)
  return envelope.success ? envelope.data.caudra : {}
}

/** The totals of the turn a saved child page's update ends, which the page carries on it. */
export function carriedTurnTotals(meta: unknown): z.infer<typeof turnTotalsSchema> | undefined {
  const envelope = carriedTurnTotalsSchema.safeParse(meta)
  return envelope.success ? envelope.data.caudra.turnTotals : undefined
}

export function structuredTool(meta: unknown): StructuredTool | undefined {
  const envelope = structuredMetaSchema.safeParse(meta)
  return envelope.success ? envelope.data.caudra : undefined
}
