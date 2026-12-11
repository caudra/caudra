import { useCallback, useEffect, useMemo, useState } from "react"

import { refusedOutcome, useMemoryRead } from "@/headless/use-memory-collections"
import { shortProjectId } from "@/hub-projects/model"
import type { CollectionFields, CollectionPatch, MemoryCollection, MemoryNote, MemoryOwner, MemoryTarget, TargetProject } from "@/memory/api"
import { missingProject, NOTE_ORDERS, originLabel, outsideConfirmed, projectProblem, saved, STALE_COLLECTION, subpathProblem, visibleEverywhere, visibleTo } from "@/memory/text"
import { useApp } from "@/store"

/** One target row while it is edited, its folder empty for the whole project. */
export interface TargetDraft {
  project: string
  subpath: string
}

export type FieldsDraft = Omit<CollectionFields, "targets"> & { targets: TargetDraft[] }

/** Why a field cannot save, by the field the server names it with. */
export type FieldProblems = Partial<Record<"name" | "description" | "belongs" | "excludes" | "sensitive" | "everywhere" | "targets" | "body", string>>

export const EMPTY_FIELDS: FieldsDraft = { description: "", belongs: "", excludes: "", sensitive: false, everywhere: false, targets: [] }

export const draftOf = (collection: MemoryCollection): FieldsDraft => ({
  description: collection.description,
  belongs: collection.belongs,
  excludes: collection.excludes,
  sensitive: collection.sensitive,
  everywhere: collection.everywhere,
  targets: collection.targets.map((target) => ({ project: target.project, subpath: target.subpath ?? "" })),
})

/** The targets `draft` names, none while it shows everywhere. */
export function targetsOf(draft: FieldsDraft): MemoryTarget[] {
  if (draft.everywhere) return []
  return draft.targets.map((target) => {
    const subpath = target.subpath.trim()
    return { project: target.project.trim(), ...(subpath === "" ? {} : { subpath }) }
  })
}

/** Why each target row of `draft` cannot save, or null for a row that may. */
export const targetProblems = (draft: FieldsDraft): (string | null)[] =>
  draft.everywhere ? [] : draft.targets.map((target) => projectProblem(target.project.trim()) ?? subpathProblem(target.subpath.trim()))

export const fieldsOf = (draft: FieldsDraft): CollectionFields => ({ ...draft, targets: targetsOf(draft) })

/** What saving `draft` over `collection` changes: each field that differs, only text for a project's own memory. */
export function patchOf(collection: MemoryCollection, draft: FieldsDraft): CollectionPatch {
  const next = fieldsOf(draft)
  const patch: CollectionPatch = {}
  for (const field of ["description", "belongs", "excludes"] as const) if (next[field] !== collection[field]) patch[field] = next[field]
  if (collection.kind === "local") return patch
  if (next.sensitive !== collection.sensitive) patch.sensitive = next.sensitive
  if (next.everywhere !== collection.everywhere) patch.everywhere = next.everywhere
  if (JSON.stringify(next.targets) !== JSON.stringify(collection.targets)) patch.targets = next.targets
  return patch
}

/** A project a target may name: `known` while the owner lists it, by its own id or one merged into it. */
export interface ProjectChoice {
  id: string
  label: string
  known: boolean
}

/** The owner's projects by name, a shared name told apart by its id's end, then each id `targets` names that the owner
 * no longer lists, so a stored target still shows and can be removed. */
export function projectChoices(projects: readonly TargetProject[], targets: readonly TargetDraft[]): ProjectChoice[] {
  const named = new Map<string, number>()
  for (const project of projects) named.set(project.name, (named.get(project.name) ?? 0) + 1)
  const label = (project: TargetProject) => ((named.get(project.name) ?? 0) > 1 ? `${project.name} ${shortProjectId(project.id)}` : project.name)
  const choices = [...projects].sort((left, right) => left.name.localeCompare(right.name)).map((project) => ({ id: project.id, label: label(project), known: true }))
  const listed = new Set(choices.map((choice) => choice.id))
  for (const { project: id } of targets) {
    if (id === "" || listed.has(id)) continue
    listed.add(id)
    const merged = projects.find((project) => project.aliases.includes(id))
    choices.push(merged ? { id, label: label(merged), known: true } : { id, label: missingProject(id), known: false })
  }
  return choices
}

/** Reads choices from the same machine that checks the targets on save. */
export function useProjectChoices(owner: MemoryOwner, targets: readonly TargetDraft[]): ProjectChoice[] | null {
  const client = useApp((state) => state.memoryClient)
  const [listed, setListed] = useState<{ owner: MemoryOwner; projects: TargetProject[] } | null>(null)
  useEffect(() => {
    const cancel = new AbortController()
    void client.targetProjects(owner, cancel.signal).then(
      (projects) => { if (!cancel.signal.aborted) setListed({ owner, projects }) },
      () => { if (!cancel.signal.aborted) setListed(null) },
    )
    return () => cancel.abort()
  }, [client, owner])
  return useMemo(() => listed?.owner === owner ? projectChoices(listed.projects, targets) : null, [listed, owner, targets])
}

export type NoteOrder = keyof typeof NOTE_ORDERS

/** The notes whose name, writer or model holds every word of `query`, newest first or by name. */
export function matchingNotes(notes: readonly MemoryNote[], query: string, order: NoteOrder): MemoryNote[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  const searched = (note: MemoryNote) => [note.name, originLabel(note.origin), note.model ?? ""].join(" ").toLowerCase()
  return notes
    .filter((note) => words.every((word) => searched(note).includes(word)))
    .sort((left, right) => (order === "updated" ? right.updated_ms - left.updated_ms : 0) || left.name.localeCompare(right.name))
}

const folder = (subpath = "") => subpath.replace(/\/?$/, "/")

/** The targets of `targets` that reach a project or folder `collection` does not show in yet. */
export const addedTargets = (collection: Pick<MemoryCollection, "everywhere" | "targets">, targets: readonly MemoryTarget[]) =>
  collection.everywhere ? [] : targets.filter((target) => !collection.targets.some((old) => old.project === target.project && (!old.subpath || folder(target.subpath).startsWith(folder(old.subpath)))))

/** What saving `patch` shows the notes already in `collection` to that it did not before: more projects, places
 * outside the bound folders, or both, a sentence each. */
export function saveImpact(collection: MemoryCollection, patch: CollectionPatch): string | null {
  const { note_count: count, id } = collection
  if (count === 0) return null
  const added = addedTargets(collection, patch.targets ?? [])
  const reach = !collection.everywhere && patch.everywhere === true ? visibleEverywhere(count, id) : added.length > 0 ? visibleTo(count, id, added) : null
  const unbound = collection.sensitive && patch.sensitive === false ? outsideConfirmed(count, id) : null
  const sentences = [reach, unbound].filter((sentence) => sentence !== null)
  return sentences.length === 0 ? null : sentences.join(" ")
}

/** A form over what a collection says, starting from `initial`. */
export function useFieldsForm(initial: FieldsDraft) {
  const [draft, setDraft] = useState(initial)
  const [problems, setProblems] = useState<FieldProblems>({})
  const set = <K extends keyof FieldsDraft>(field: K, value: FieldsDraft[K]) => {
    setDraft((current) => ({ ...current, [field]: value }))
    setProblems(({ [field]: _, ...rest }) => rest)
  }
  const setTarget = (index: number, target: TargetDraft) => set("targets", draft.targets.map((old, at) => (at === index ? target : old)))
  return {
    draft,
    reset: (next: FieldsDraft) => {
      setDraft(next)
      setProblems({})
    },
    set,
    setTarget,
    addTarget: () => set("targets", [...draft.targets, { project: "", subpath: "" }]),
    removeTarget: (index: number) => set("targets", draft.targets.filter((_, at) => at !== index)),
    rowProblems: targetProblems(draft),
    problems,
    setProblems,
  }
}

export type FieldsForm = ReturnType<typeof useFieldsForm>

/** One collection with its notes and the catalog it was read beside, whose revision a bulk action names, and a form
 * over what it says. A save goes against the revision read; a stale one says so and offers to read it again, which
 * drops the edits. */
export function useMemoryCollection(owner: MemoryOwner, id: string) {
  const client = useApp((state) => state.memoryClient)
  const read = useCallback(async (signal?: AbortSignal) => {
    const [detail, catalog] = await Promise.all([client.collection(owner, id, signal), client.collections(owner, signal)])
    return { detail, catalog }
  }, [client, owner, id])
  const { view, reload } = useMemoryRead(owner, read)
  const form = useFieldsForm(EMPTY_FIELDS)
  const [base, setBase] = useState<MemoryCollection | null>(null)
  const [problem, setProblem] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [stale, setStale] = useState(false)
  const [saving, setSaving] = useState(false)
  const detail = view.state === "ready" ? view.read.detail : null
  if (detail !== null && (base === null || base.id !== detail.id || base.revision !== detail.revision)) {
    setBase(detail)
    form.reset(draftOf(detail))
    setStale(false)
    setProblem(null)
  }
  const patch = base === null ? {} : patchOf(base, form.draft)

  return {
    client,
    owner,
    view,
    detail,
    catalog: view.state === "ready" ? view.read.catalog : null,
    canWrite: view.state === "ready" && view.canWrite,
    form,
    changed: Object.keys(patch).length > 0,
    problem,
    notice,
    setNotice,
    stale,
    saving,
    reload,
    save: async () => {
      if (base === null) return
      if (form.rowProblems.some((row) => row !== null)) return
      setSaving(true)
      setProblem(null)
      setNotice(null)
      try {
        const updated = await client.change(owner, id, base.revision, patch)
        setNotice(saved(id))
        reload()
        return updated
      } catch (error) {
        const outcome = refusedOutcome(error, STALE_COLLECTION)
        if (outcome.done) return
        setStale(outcome.stale)
        if (outcome.field !== undefined) form.setProblems({ [outcome.field]: outcome.message })
        else setProblem(outcome.message)
      } finally {
        setSaving(false)
      }
    },
  }
}

export type MemoryCollectionPage = ReturnType<typeof useMemoryCollection>
