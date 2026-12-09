import { useEffect, useRef, useState } from "react"

import { clashOf, hubExisting, nodeExisting, planProblems, runEach, type Existing, type Planned, type RunResult } from "@/library/clashes"
import { HUB_KIND, KIND_OF_HUB, type LibraryClient, type LibraryKind, type Proposal, type SentFile, type UnpackBody, type UnpackReply } from "@/library/api"
import { assignAfter, bulkRows, type BulkRow } from "@/headless/use-library-bulk"
import { sentFiles } from "@/headless/use-library-editor"
import { libraryRefusal } from "@/headless/use-node-library"
import { toBase64 } from "@/lib/base64"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"

const ZIP_NAME = /\.zip$/i
const ZIP_TYPES: readonly string[] = ["application/zip", "application/x-zip-compressed"]
/** Problems the page checks again itself as the name changes. */
const RECHECKED: ReadonlySet<string> = new Set(["duplicate", "invalid_name"])
/** Loader errors for the proposed kind. A rename is not a new loader check. */
const KIND_BOUND: ReadonlySet<string> = new Set(["invalid_entry", "invalid_profile"])

/** Where the upload stands: choosing what to upload, reviewing what it holds, or reading what each entry did. */
export type UploadStep = "pick" | "review" | "results"

/** Where an upload saves: the hub library, or a node's own entries. */
export type UploadTarget = { kind: "hub" } | { kind: "node"; node: NodeId }

/** One entry of an upload as the review edits it: its kind and name, whether it is left out, and whether it replaces
 * the entry of its name the target keeps. */
export interface Draft {
  key: string
  proposal: Proposal
  kind: LibraryKind
  name: string
  skip: boolean
  replace: { node: NodeId | null; id: string; revision: string } | null
}

/** A picked or dropped file, by the path it has under what was picked. */
export interface Picked {
  path: string
  file: Pick<File, "name" | "type" | "arrayBuffer">
}

export const isZip = (file: Pick<File, "name" | "type">) => ZIP_NAME.test(file.name) || ZIP_TYPES.includes(file.type)

/** What unpacking `files` sends: one zip as it is, else each file by the path it was picked at, in base64. */
export async function uploadBody(files: readonly Picked[]): Promise<UnpackBody> {
  const [only] = files
  if (files.length === 1 && only !== undefined && isZip(only.file)) return { zip: new Blob([await only.file.arrayBuffer()]) }
  return { files: await Promise.all(files.map(async ({ path, file }) => ({ path, content: toBase64(new Uint8Array(await file.arrayBuffer())) }))) }
}

/** Each entry `reply` proposes, as the review starts it. */
export const draftsOf = (reply: UnpackReply): Draft[] =>
  reply.entries.map((proposal, index) => ({ key: String(index), proposal, kind: KIND_OF_HUB[proposal.kind], name: proposal.name, skip: false, replace: null }))

/** What the unpack found that still keeps `draft` from saving: what the page cannot check itself, and what holds only
 * while its kind is as proposed. */
export function blockingProblems(draft: Draft): string[] {
  const sameKind = draft.kind === KIND_OF_HUB[draft.proposal.kind]
  return draft.proposal.problems.filter((problem) => !RECHECKED.has(problem.kind) && (sameKind || !KIND_BOUND.has(problem.kind))).map((problem) => problem.message)
}

/** Each of `drafts` as the upload saves it, over the entry of `existing` it clashes with while it replaces. */
export const draftPlanned = (drafts: readonly Draft[], existing: readonly Existing[], node: NodeId | null): Planned[] =>
  drafts.map(({ key, kind, name, skip, replace }) => {
    const clash = clashOf(kind, name.trim(), existing, node === null)
    const confirmed = replace !== null && replace.node === node && clash?.kind === kind && replace.id === clash.id && replace.revision === clash.revision
    return { key, kind, name: name.trim(), skip, replace: confirmed ? clash : null }
  })

/** Why each draft not left out cannot save, by key. */
export function uploadProblems(drafts: readonly Draft[], existing: readonly Existing[], node: NodeId | null): Map<string, string> {
  const problems = planProblems(draftPlanned(drafts, existing, node), existing, node === null)
  for (const draft of drafts) {
    const [blocking] = blockingProblems(draft)
    if (!draft.skip && blocking !== undefined) problems.set(draft.key, blocking)
  }
  return problems
}

/** The files `draft` saves under its reviewed kind and name. */
export const draftFiles = (draft: Draft): SentFile[] =>
  sentFiles(draft.kind, draft.proposal.files.map((file) => ({ path: file.path, content: file.content ?? "", binary: file.binary, executable: file.executable })), draft.proposal.name, draft.name.trim())

/** Saves `draft` to `target` as `planned` says: over the entry it replaces at the revision read, else as new. */
export async function saveOne(client: LibraryClient, target: UploadTarget, draft: Draft, planned: Planned, allNodes: boolean): Promise<RunResult> {
  if (planned.skip) return { key: draft.key, outcome: "skipped" }
  const files = draftFiles(draft)
  const over = planned.replace
  try {
    if (target.kind === "node") {
      if (over === null) await client.create(target.node, draft.kind, planned.name, files)
      else await client.replace(target.node, draft.kind, over.name, over.revision, files)
      return { key: draft.key, outcome: over === null ? "created" : "replaced" }
    }
    const entry = over === null ? await client.hubCreate(HUB_KIND[draft.kind], planned.name, files, allNodes) : await client.hubReplace(over.id, over.revision, files)
    return { key: draft.key, outcome: over === null ? "created" : "replaced", id: entry.id }
  } catch (error) {
    return { key: draft.key, outcome: "failed", reason: libraryRefusal(error) }
  }
}

/** Uploads files, a folder or a zip while `open`: the hub unpacks them into proposed entries without saving any, the
 * review sets each one's kind and name, leaves it out, or has it replace the entry of its name, then each saves to
 * the hub library or to `node`'s own entries, at most [`NODES_AT_ONCE`] at a time, each result landing as it settles,
 * and entries saved to the hub library can be assigned after. */
export function useLibraryUpload(open: boolean, node?: NodeId) {
  const client = useApp((state) => state.libraryClient)
  const [step, setStep] = useState<UploadStep>("pick")
  const [target, changeTarget] = useState<UploadTarget>(node === undefined ? { kind: "hub" } : { kind: "node", node })
  const [unpacking, setUnpacking] = useState(false)
  const [skipped, setSkipped] = useState<UnpackReply["skipped"]>([])
  const [drafts, setDrafts] = useState<Draft[]>([])
  const [existing, setExisting] = useState<Existing[] | null>(null)
  const [allNodes, setAllNodes] = useState(true)
  const [assignTo, setAssignTo] = useState<ReadonlySet<string>>(new Set())
  const [results, setResults] = useState<RunResult[]>([])
  const [assigned, setAssigned] = useState<BulkRow[] | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [running, setRunning] = useState(false)
  const cancel = useRef<AbortController | null>(null)

  useEffect(() => {
    if (!open) return
    setStep("pick")
    changeTarget(node === undefined ? { kind: "hub" } : { kind: "node", node })
    setUnpacking(false)
    setSkipped([])
    setDrafts([])
    setExisting(null)
    setAllNodes(true)
    setAssignTo(new Set())
    setResults([])
    setAssigned(null)
    setFailure(null)
    setRunning(false)
    return () => cancel.current?.abort()
  }, [open, node])

  const targetNode = target.kind === "node" ? target.node : null
  useEffect(() => {
    if (!open) return
    const stop = new AbortController()
    setExisting(null)
    const read = targetNode === null ? client.hub(stop.signal).then(hubExisting) : client.read(targetNode, stop.signal).then(nodeExisting)
    read.then(
      (found) => { if (!stop.signal.aborted) setExisting(found) },
      (error: unknown) => { if (!stop.signal.aborted) setFailure(libraryRefusal(error)) },
    )
    return () => stop.abort()
  }, [open, client, targetNode])

  const acrossKinds = target.kind === "hub"
  const known = existing ?? []
  const problems = uploadProblems(drafts, known, targetNode)
  const planned = draftPlanned(drafts, known, targetNode)
  const saving = planned.filter((plan) => !plan.skip).length

  /** Unpacks `files` and starts the review of what they hold. */
  const pick = async (files: readonly Picked[]) => {
    if (files.length === 0) return
    setUnpacking(true)
    setFailure(null)
    try {
      const reply = await client.unpack(await uploadBody(files))
      setDrafts(draftsOf(reply))
      setSkipped(reply.skipped)
      setStep("review")
    } catch (error) {
      setFailure(libraryRefusal(error))
    } finally {
      setUnpacking(false)
    }
  }

  const update = (key: string, change: Partial<Omit<Draft, "key" | "proposal">>) =>
    setDrafts((current) => current.map((draft) => (draft.key === key ? { ...draft, replace: null, ...change } : draft)))

  const setTarget = (next: UploadTarget) => {
    if ((next.kind === "hub" ? null : next.node) === targetNode) return
    setDrafts((current) => current.map((draft) => ({ ...draft, replace: null })))
    setExisting(null)
    changeTarget(next)
  }

  const run = async () => {
    if (existing === null || problems.size > 0 || saving === 0) return
    const signal = (cancel.current = new AbortController()).signal
    const plans = new Map(planned.map((plan) => [plan.key, plan]))
    setResults([])
    setAssigned(null)
    setFailure(null)
    setStep("results")
    setRunning(true)
    const settled: RunResult[] = []
    try {
      await runEach(drafts, (draft) => saveOne(client, target, draft, plans.get(draft.key)!, allNodes), { signal, settle: (result) => { settled.push(result); setResults((current) => [...current, result]) } })
      const made = settled.flatMap((result) => (result.id === undefined ? [] : [{ id: result.id, name: plans.get(result.key)?.replace?.name ?? plans.get(result.key)?.name ?? result.id }]))
      if (target.kind === "hub" && assignTo.size > 0 && made.length > 0 && !signal.aborted) {
        try {
          setAssigned(bulkRows(await assignAfter(client, made.map((entry) => entry.id), [...assignTo]), made))
        } catch (error) {
          setFailure(libraryRefusal(error))
        }
      }
    } finally {
      setRunning(false)
    }
  }

  return {
    step, setStep, target, setTarget, unpacking, pick, skipped, drafts, update, existing, problems, planned, saving,
    clashOf: (draft: Draft) => (existing === null ? undefined : clashOf(draft.kind, draft.name.trim(), existing, acrossKinds)),
    confirmReplace: (draft: Draft, clash: Existing | null) => update(draft.key, { replace: clash && { node: targetNode, id: clash.id, revision: clash.revision } }),
    allNodes, setAllNodes, assignTo, setAssignTo, run, running, results, assigned, failure,
  }
}

export type LibraryUpload = ReturnType<typeof useLibraryUpload>
