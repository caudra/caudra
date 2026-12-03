import { useCallback, useEffect, useState } from "react"

import type { NodeId } from "@/lib/node"
import type { NodeInstance } from "@/nodes/api"
import { READ_OPERATION, SCHEMA_VERSION, type SettingsClient, type SettingsReply, type SettingsSchema, type Stored } from "@/settings/api"
import { changesNothing, fieldsOf, pendingEdits, saveFailure, savedNotice, unsentDrafts, type Draft, type Drafts, type SaveFailure } from "@/settings/form"
import { useApp } from "@/store"

export const UNSUPPORTED_SCHEMA = "This node describes its settings in a newer way than this page reads. Update Caudra on the hub."

/** A node's settings as the page shows them: not read yet, not served by the node, unreadable, or read. */
export type SettingsView =
  | { state: "loading" }
  | { state: "unsupported" }
  | { state: "failed"; message: string }
  | { state: "ready"; schema: SettingsSchema; reply: SettingsReply }

/** The settings as one of the node's projects leaves them, read only to show where each value comes from. */
export type ProjectView =
  | { root: string; state: "loading" }
  | { root: string; state: "failed"; message: string }
  | { root: string; state: "ready"; reply: SettingsReply }

export interface SettingsForm {
  view: SettingsView
  /** The project whose file counts for provenance, null for none. */
  project: ProjectView | null
  chooseProject: (root: string | null) => void
  drafts: Drafts
  /** Why a draft does not fit its key, by key, from the page's own checks or the node's. */
  problems: Readonly<Record<string, string>>
  failure: SaveFailure | null
  /** What the last save needs of running processes, null when nothing. */
  notice: string | null
  saving: boolean
  /** What each key saved from this page held before its last save, which tells other nodes still on it apart. */
  previous: Readonly<Record<string, Stored | null>>
  edit: (key: string, draft: Draft | null) => void
  save: () => Promise<void>
  /** Reads the node's settings again and drops every draft. */
  reload: () => void
}

const messageOf = (error: unknown) => (error instanceof Error ? error.message : String(error))

/** Reads what a node serves of its settings, and whether it serves them at all. */
async function readSettings(client: SettingsClient, node: NodeId, signal: AbortSignal): Promise<SettingsView> {
  const operations = await client.operations(node, signal)
  if (!operations.includes(READ_OPERATION)) return { state: "unsupported" }
  const [schema, reply] = await Promise.all([client.schema(node, signal), client.read(node, undefined, signal)])
  if (schema.version !== SCHEMA_VERSION) return { state: "failed", message: UNSUPPORTED_SCHEMA }
  return { state: "ready", schema, reply }
}

/** The settings form of `node`, whose running processes are `instances`. A save sends every draft in one write,
 * against the revision the page read. */
export function useNodeSettings(node: NodeId, instances: readonly NodeInstance[]): SettingsForm {
  const client = useApp((state) => state.settingsClient)
  const [view, setView] = useState<SettingsView>({ state: "loading" })
  const [projectRoot, setProjectRoot] = useState<string | null>(null)
  const [project, setProject] = useState<ProjectView | null>(null)
  const [drafts, setDrafts] = useState<Drafts>({})
  const [problems, setProblems] = useState<Readonly<Record<string, string>>>({})
  const [failure, setFailure] = useState<SaveFailure | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [generation, setGeneration] = useState(0)
  const [saves, setSaves] = useState(0)
  const [previous, setPrevious] = useState<Readonly<Record<string, Stored | null>>>({})

  useEffect(() => {
    const cancel = new AbortController()
    setView({ state: "loading" })
    readSettings(client, node, cancel.signal).then(
      (read) => { if (!cancel.signal.aborted) setView(read) },
      (error: unknown) => { if (!cancel.signal.aborted) setView({ state: "failed", message: messageOf(error) }) },
    )
    return () => cancel.abort()
  }, [client, node, generation])

  useEffect(() => setProjectRoot(null), [node])

  useEffect(() => {
    if (projectRoot === null) {
      setProject(null)
      return
    }
    const root = projectRoot
    const cancel = new AbortController()
    setProject({ root, state: "loading" })
    client.read(node, root, cancel.signal).then(
      (reply) => { if (!cancel.signal.aborted) setProject({ root, state: "ready", reply }) },
      (error: unknown) => { if (!cancel.signal.aborted) setProject({ root, state: "failed", message: messageOf(error) }) },
    )
    return () => cancel.abort()
  }, [client, node, projectRoot, generation, saves])

  const reload = useCallback(() => {
    setDrafts({})
    setProblems({})
    setFailure(null)
    setGeneration((current) => current + 1)
  }, [])

  const edit = useCallback((key: string, draft: Draft | null) => {
    const unchanged = view.state === "ready" && draft !== null && fieldsOf(view.schema).some((field) => field.key === key && changesNothing(field, view.reply.settings[key], draft))
    const kept = unchanged ? null : draft
    setDrafts((current) => {
      const { [key]: _dropped, ...rest } = current
      return kept === null ? rest : { ...rest, [key]: kept }
    })
    setProblems(({ [key]: _dropped, ...rest }) => rest)
    setNotice(null)
  }, [view])

  const save = useCallback(async () => {
    if (view.state !== "ready") return
    const submitted = drafts
    const { edits, problems: found } = pendingEdits(view.schema, submitted)
    setProblems(found)
    setFailure(null)
    if (Object.keys(found).length > 0 || edits.length === 0) return
    setSaving(true)
    try {
      const written = await client.write(node, view.reply.revision, edits)
      setPrevious((held) => ({ ...held, ...Object.fromEntries(edits.map((sent) => [sent.key, view.reply.settings[sent.key]?.stored ?? null])) }))
      setNotice(savedNotice(written, instances))
      setDrafts((current) => unsentDrafts(current, submitted))
      const reply = await client.read(node)
      setView((current) => (current.state === "ready" ? { ...current, reply } : current))
      setSaves((current) => current + 1)
    } catch (error) {
      const refused = saveFailure(error, edits)
      setFailure(refused)
      if (refused.kind === "invalid") setProblems(refused.problems)
    } finally {
      setSaving(false)
    }
  }, [client, node, view, drafts, instances])

  return { view, project, chooseProject: setProjectRoot, drafts, problems, failure, notice, saving, previous, edit, save, reload }
}
