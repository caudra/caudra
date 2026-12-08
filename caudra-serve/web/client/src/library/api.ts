import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"

const JSON_TYPE = "application/json"
const LIBRARY_PATH = "/manage/library"
export const HUB_LIBRARY_PATH = "/api/hub-library"
export const HUB_LIBRARY_ENTRIES_PATH = `${HUB_LIBRARY_PATH}/entries`
export const HUB_LIBRARY_IMPORT_PATH = `${HUB_LIBRARY_PATH}/import`
/** The operations a node lists for what this page may do with its library. */
export const LIBRARY_READ_OPERATION = "library.read"
export const LIBRARY_WRITE_OPERATION = "library.write"
/** What a hub entry's name starts with on a node, beside the node's own of the same name. */
export const HUB_PREFIX = "hub:"

/** The kinds a node's library holds, as its paths name them. */
export const LIBRARY_KINDS = ["skills", "profiles", "commands"] as const
export type LibraryKind = (typeof LIBRARY_KINDS)[number]

const hubKindSchema = z.enum(["skill", "profile", "command"])
/** A kind as the hub library and its assignments name it. */
export type HubKind = z.infer<typeof hubKindSchema>
export const HUB_KIND: Record<LibraryKind, HubKind> = { skills: "skill", profiles: "profile", commands: "command" }
export const KIND_OF_HUB: Record<HubKind, LibraryKind> = { skill: "skills", profile: "profiles", command: "commands" }

export const libraryPath = (node: NodeId) => `${nodePrefix(node)}${LIBRARY_PATH}`
export const libraryEntryPath = (node: NodeId, kind: LibraryKind, name: string) => `${libraryPath(node)}/${kind}/${encodeURIComponent(name)}`
export const hubLibraryEntryPath = (id: string) => `${HUB_LIBRARY_ENTRIES_PATH}/${encodeURIComponent(id)}`

/** One file of an entry. `content` comes only in a read of the entry: text as it is, a binary file in base64. */
const fileSchema = z.object({ path: z.string(), size: z.number(), executable: z.boolean(), binary: z.boolean(), content: z.string().optional() })
export type LibraryFile = z.infer<typeof fileSchema>

/** One entry on a node: its own, or a hub copy named `hub:<name>` with the hub library's `id`. */
const entrySchema = z.object({
  scope: z.enum(["user", "hub"]),
  name: z.string(),
  id: z.string().optional(),
  description: z.string().nullish(),
  revision: z.string(),
  files: z.array(fileSchema),
  /** Why the node's sessions skip or refuse it. */
  problem: z.string().optional(),
  /** It is or holds a symbolic link, which only the node changes. */
  symlink: z.boolean().optional(),
})
export type LibraryEntry = z.infer<typeof entrySchema>

const listingSchema = z.object({ own: z.array(entrySchema), hub: z.array(entrySchema), builtin: z.array(z.string()) })
export type LibraryListing = z.infer<typeof listingSchema>

/** Where the node keeps its own entries of a kind, and whether the first create makes that directory. */
const directorySchema = z.object({ path: z.string().nullable(), exists: z.boolean(), compatibility: z.boolean() })
export type LibraryDirectory = z.infer<typeof directorySchema>

const libraryReplySchema = z.object({
  skills: listingSchema,
  profiles: listingSchema,
  commands: listingSchema,
  directories: z.object({ skills: directorySchema, profiles: directorySchema, commands: directorySchema }),
})
export type LibraryReply = z.infer<typeof libraryReplySchema>

const writtenSchema = z.object({ name: z.string(), revision: z.string() })
export type Written = z.infer<typeof writtenSchema>

const holderSchema = z.object({ holder: z.string(), status: z.enum(["current", "pending", "failed", "offline"]), error: z.string().optional() })
export type Holder = z.infer<typeof holderSchema>

const listedEntrySchema = z.object({
  id: z.string(),
  kind: hubKindSchema,
  name: z.string(),
  description: z.string().nullish(),
  revision: z.string(),
  holders: z.array(holderSchema),
})
export type HubLibraryEntry = z.infer<typeof listedEntrySchema>

const hubLibraryReplySchema = z.object({ revision: z.string(), entries: z.array(listedEntrySchema) })
export type HubLibraryReply = z.infer<typeof hubLibraryReplySchema>

const hubEntryReplySchema = listedEntrySchema.extend({ files: z.array(fileSchema) })
export type HubLibraryEntryFiles = z.infer<typeof hubEntryReplySchema>

/** A file as a write sends it: a binary file's content in base64. */
export interface SentFile {
  path: string
  content: string
  binary?: boolean
  executable?: boolean
}

export interface LibraryClient {
  read: (node: NodeId, signal?: AbortSignal) => Promise<LibraryReply>
  /** One entry with each file's content. */
  entry: (node: NodeId, kind: LibraryKind, name: string, signal?: AbortSignal) => Promise<LibraryEntry>
  /** Adds the node's own entry `name`, refused when one of that name exists. */
  create: (node: NodeId, kind: LibraryKind, name: string, files: SentFile[]) => Promise<Written>
  /** Replaces the node's own entry while it is still at `revision`, renaming it when `rename` names another name. */
  replace: (node: NodeId, kind: LibraryKind, name: string, revision: string, files: SentFile[], rename?: string) => Promise<Written>
  remove: (node: NodeId, kind: LibraryKind, name: string, revision: string) => Promise<void>
  hub: (signal?: AbortSignal) => Promise<HubLibraryReply>
  hubEntry: (id: string, signal?: AbortSignal) => Promise<HubLibraryEntryFiles>
  hubCreate: (kind: HubKind, name: string, files: SentFile[]) => Promise<HubLibraryEntry>
  hubReplace: (id: string, revision: string, files: SentFile[], rename?: string) => Promise<HubLibraryEntry>
  /** Deletes the entry, answering the holders it was taken off. */
  hubRemove: (id: string, revision: string) => Promise<string[]>
  /** Copies `node`'s own entry into the hub library, under `rename` when given. */
  importEntry: (node: NodeId, kind: HubKind, name: string, rename?: string) => Promise<HubLibraryEntry>
}

export function libraryClient(fetch: Fetch, storage: TokenStorage): LibraryClient {
  const send = signedIn(fetch, storage)
  const json = async (path: string, method: string, body: unknown, precondition: Record<string, string>) =>
    (await send(path, { method, headers: { "Content-Type": JSON_TYPE, ...precondition }, body: JSON.stringify(body) })).json()
  const absent = { "If-None-Match": "*" }
  const at = (revision: string) => ({ "If-Match": `"${revision}"` })
  const save = (files: SentFile[], rename?: string) => ({ files, ...(rename === undefined ? {} : { rename }) })
  return {
    read: async (node, signal) => libraryReplySchema.parse(await (await send(libraryPath(node), { signal })).json()),
    entry: async (node, kind, name, signal) => entrySchema.parse(await (await send(libraryEntryPath(node, kind, name), { signal })).json()),
    create: async (node, kind, name, files) => writtenSchema.parse(await json(libraryEntryPath(node, kind, name), "PUT", save(files), absent)),
    replace: async (node, kind, name, revision, files, rename) => writtenSchema.parse(await json(libraryEntryPath(node, kind, name), "PUT", save(files, rename), at(revision))),
    remove: async (node, kind, name, revision) => { await send(libraryEntryPath(node, kind, name), { method: "DELETE", headers: at(revision) }) },
    hub: async (signal) => hubLibraryReplySchema.parse(await (await send(HUB_LIBRARY_PATH, { signal })).json()),
    hubEntry: async (id, signal) => hubEntryReplySchema.parse(await (await send(hubLibraryEntryPath(id), { signal })).json()),
    hubCreate: async (kind, name, files) => listedEntrySchema.parse(await json(HUB_LIBRARY_ENTRIES_PATH, "POST", { kind, name, files }, absent)),
    hubReplace: async (id, revision, files, rename) => listedEntrySchema.parse(await json(hubLibraryEntryPath(id), "PUT", save(files, rename), at(revision))),
    hubRemove: async (id, revision) => z.object({ withdrawn: z.array(z.string()) }).parse(await (await send(hubLibraryEntryPath(id), { method: "DELETE", headers: at(revision) })).json()).withdrawn,
    importEntry: async (node, kind, name, rename) => listedEntrySchema.parse(await json(HUB_LIBRARY_IMPORT_PATH, "POST", { node, kind, name, ...(rename === undefined ? {} : { rename }) }, {})),
  }
}
