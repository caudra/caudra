import { z } from "zod"

const uint = z.number().int().nonnegative().safe()
export const positionSchema = z.object({ line: uint, character: uint })
export const rangeSchema = z.object({ start: positionSchema, end: positionSchema })
const exactness = z.enum(["exact", "approximate", "nameOnly"])
const provenance = { exactness, provider: z.string() }
const kind = z.enum(["section", "function", "constant", "field", "module", "macro", "class", "interface", "method"])
export const coverageSchema = z.object({ indexed: uint, skipped: uint, truncated: uint })
export const fileInfoSchema = z.object({ supported: z.boolean(), indexed: z.boolean() })
export const statusSchema = z.object({ state: z.enum(["indexing", "ready", "failed"]), failure: z.string().optional(), coverage: coverageSchema, complete: z.boolean(), generation: uint, watching: z.boolean() })
export const capabilitiesSchema = z.object({ diagnostics: z.boolean(), documentSymbols: z.boolean(), workspaceSymbols: z.boolean(), definition: z.boolean(), references: z.boolean(), hover: z.boolean(), completion: z.boolean(), highlights: z.boolean(), callHierarchy: z.boolean() })
export const diagnosticSchema = z.object({ range: rangeSchema, severity: z.enum(["error", "warning", "information", "hint"]), message: z.string(), source: z.string(), code: z.string(), ...provenance })
export const diagnosticsSchema = z.object({ path: z.string(), scope: z.enum(["disk", "overlay"]), items: z.array(diagnosticSchema), truncated: z.boolean(), revision: uint.optional() })
export const symbolSchema = z.object({ name: z.string(), kind, container: z.string().optional(), detail: z.string().optional(), path: z.string(), range: rangeSchema, selectionRange: rangeSchema, ...provenance })
const documentSymbolBase = z.object({ name: z.string(), kind, detail: z.string().optional(), range: rangeSchema, selectionRange: rangeSchema, ...provenance })
export type DocumentSymbol = z.infer<typeof documentSymbolBase> & { children: DocumentSymbol[] }
export const documentSymbolSchema: z.ZodType<DocumentSymbol> = documentSymbolBase.extend({ children: z.lazy(() => z.array(documentSymbolSchema)) })
export const locationSchema = z.object({ path: z.string(), range: rangeSchema, ...provenance })
const hoverSymbol = z.object({ name: z.string(), kind, signature: z.string().optional(), documentation: z.string().optional(), path: z.string(), range: rangeSchema, ...provenance })
const hoverSchema = z.object({ range: rangeSchema.optional(), symbols: z.array(hoverSymbol), diagnostics: z.array(diagnosticSchema) })
const completionSchema = z.object({ range: rangeSchema, items: z.array(z.object({ label: z.string(), kind: kind.optional(), detail: z.string().optional(), source: z.enum(["sameFile", "mentioned", "workspace"]), ...provenance })), incomplete: z.boolean() })
const envelope = { epoch: z.string().optional(), revision: uint.optional(), indexGeneration: uint, ...provenance, coverage: coverageSchema, stale: z.boolean(), truncated: z.boolean() }
export const replySchema = z.discriminatedUnion("kind", [
  z.object({ ...envelope, kind: z.literal("diagnostics"), result: z.object({ path: z.string(), items: z.array(diagnosticSchema), truncated: z.boolean() }) }),
  z.object({ ...envelope, kind: z.literal("documentSymbols"), result: z.array(documentSymbolSchema) }),
  z.object({ ...envelope, kind: z.literal("workspaceSymbols"), result: z.array(symbolSchema) }),
  z.object({ ...envelope, kind: z.literal("definition"), result: z.array(symbolSchema) }),
  z.object({ ...envelope, kind: z.literal("references"), result: z.array(locationSchema) }),
  z.object({ ...envelope, kind: z.literal("hover"), result: hoverSchema.nullable() }),
  z.object({ ...envelope, kind: z.literal("completion"), result: completionSchema }),
  z.object({ ...envelope, kind: z.literal("highlights"), result: z.array(z.object({ range: rangeSchema, kind: z.enum(["definition", "reference", "text"]), ...provenance })) }),
  z.object({ ...envelope, kind: z.literal("callHierarchy"), result: z.object({ item: symbolSchema, direction: z.enum(["incoming", "outgoing"]), calls: z.array(z.object({ symbol: symbolSchema, sites: z.array(rangeSchema), ...provenance })) }).nullable() }),
])
export const eventSchema = z.discriminatedUnion("type", [
  z.object({ type: z.literal("ready"), connection: z.string(), epoch: z.string(), capabilities: capabilitiesSchema, status: statusSchema }),
  z.object({ type: z.literal("ack"), path: z.string(), revision: uint }),
  z.object({ type: z.literal("snapshot"), seq: uint, status: statusSchema, diagnostics: z.array(diagnosticsSchema) }),
  diagnosticsSchema.extend({ type: z.literal("diagnostics"), seq: uint }),
  z.object({ type: z.literal("status"), seq: uint, status: statusSchema }),
  z.object({ type: z.literal("cleared"), seq: uint, path: z.string(), scope: z.enum(["disk", "overlay"]) }),
  z.object({ type: z.literal("resync") }),
  z.object({ type: z.literal("error"), code: z.string(), message: z.string(), path: z.string().optional() }),
])
export const inputSchema = z.discriminatedUnion("op", [
  z.strictObject({ op: z.literal("open"), path: z.string(), revision: uint, text: z.string() }),
  z.strictObject({ op: z.literal("change"), path: z.string(), baseRevision: uint, revision: uint, text: z.string() }),
  z.strictObject({ op: z.literal("close"), path: z.string() }),
  z.strictObject({ op: z.literal("resync") }),
])
export const enabledSchema = z.discriminatedUnion("enabled", [z.object({ enabled: z.literal(true), status: statusSchema }), z.object({ enabled: z.literal(false), state: z.enum(["disabled", "unavailable"]), reason: z.string().optional() })])
export type Position = z.infer<typeof positionSchema>
export type Range = z.infer<typeof rangeSchema>
export type Diagnostic = z.infer<typeof diagnosticSchema>
export type Diagnostics = z.infer<typeof diagnosticsSchema>
export type Status = z.infer<typeof statusSchema>
export type Capabilities = z.infer<typeof capabilitiesSchema>
export type IntelEvent = z.infer<typeof eventSchema>
export type IntelInput = z.infer<typeof inputSchema>
export type Reply = z.infer<typeof replySchema>
export type Symbol = z.infer<typeof symbolSchema>
export type Location = z.infer<typeof locationSchema>
