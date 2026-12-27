import { useCallback, useEffect, useMemo, useState } from "react"

import { refusedOutcome, useMemoryRead } from "@/headless/use-memory-collections"
import type { CollectionFields, CollectionPatch, MemoryCollection, MemoryNote, MemoryOwner, MemoryTarget, NoteHit, TargetProject } from "@/memory/api"
import {
  collectionTitle,
  distinctNames,
  LOADING_PROJECT,
  NOTE_ORDERS,
  originLabel,
  outsideConfirmed,
  PROJECT_NAME_UNAVAILABLE,
  projectProblem,
  saved,
  STALE_COLLECTION,
  subpathProblem,
  targetText,
  UNKNOWN_PROJECT,
  visibleEverywhere,
  visibleTo,
} from "@/memory/text"
import type { ItemRef } from "@/spaces/api"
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

/** Each project's name by its own id and each id merged into it, a name two projects share told apart by their
 * descriptions or by number. */
export function projectNames(projects: readonly TargetProject[]): Map<string, string> {
  const labels = distinctNames(projects, (project) => project.id, (project) => project.name, (project) => project.description ?? "")
  const names = new Map<string, string>()
  for (const project of projects) for (const id of [project.id, ...project.aliases]) names.set(id, labels.get(project.id)!)
  return names
}

/** The owner's projects by name, then each id `targets` names that the owner no longer lists, so a stored target still
 * shows and can be removed. */
export function projectChoices(projects: readonly TargetProject[], targets: readonly TargetDraft[]): ProjectChoice[] {
  const names = projectNames(projects)
  const choices = projects.map((project) => ({ id: project.id, label: names.get(project.id)!, known: true })).sort((left, right) => left.label.localeCompare(right.label))
  const listed = new Set(choices.map((choice) => choice.id))
  for (const { project: id } of targets) {
    if (id === "" || listed.has(id)) continue
    listed.add(id)
    const name = names.get(id)
    choices.push(name === undefined ? { id, label: UNKNOWN_PROJECT, known: false } : { id, label: name, known: true })
  }
  return choices
}

/** The projects of the machine that checks a collection's targets: still loading, unreadable, or listed. */
export interface MemoryProjects {
  projects: TargetProject[] | null
  failed: boolean
  /** A project's name by its id or one merged into it, or null for one the list lacks or while it loads. */
  name: (id: string) => string | null
}

/** What a page shows for project `id`: its name, a placeholder while the list loads, that the list could not be read,
 * or that it lacks the project. */
export const projectLabel = (projects: MemoryProjects, id: string) => projects.name(id) ?? (projects.failed ? PROJECT_NAME_UNAVAILABLE : projects.projects === null ? LOADING_PROJECT : UNKNOWN_PROJECT)

/** What the spaces of the hub list `collection` as. A project's own notes are where the project is that has their folder on
 * the hub, and in General when none has it, which the empty ID stands for. Null while the projects are not read. */
export function collectionItem({ kind, id, project }: Pick<MemoryCollection, "kind" | "id" | "project">, { projects }: Pick<MemoryProjects, "projects">): ItemRef | null {
  if (kind === "shared") return { kind: "memory", item: id }
  if (projects === null) return null
  const holder = projects.find(({ folders = [] }) => folders.some(({ node, local_id }) => node === null && local_id === project))
  return { kind: "project", item: holder?.id ?? "" }
}

/** Reads `owner`'s projects once, from the same machine that checks the targets on save. */
export function useMemoryProjects(owner: MemoryOwner): MemoryProjects {
  const client = useApp((state) => state.memoryClient)
  const [listed, setListed] = useState<{ owner: MemoryOwner; projects: TargetProject[] | null } | null>(null)
  useEffect(() => {
    const cancel = new AbortController()
    void client.targetProjects(owner, cancel.signal).then(
      (projects) => { if (!cancel.signal.aborted) setListed({ owner, projects }) },
      () => { if (!cancel.signal.aborted) setListed({ owner, projects: null }) },
    )
    return () => cancel.abort()
  }, [client, owner])
  return useMemo(() => {
    const current = listed?.owner === owner ? listed : null
    const names = projectNames(current?.projects ?? [])
    return { projects: current?.projects ?? null, failed: current !== null && current.projects === null, name: (id) => names.get(id) ?? null }
  }, [listed, owner])
}

export type NoteOrder = keyof typeof NOTE_ORDERS

/** A note the filter keeps, with where a search of the contents found the query when it did. */
export interface NoteMatch {
  note: MemoryNote
  match: NoteHit["match"] | null
}

/** The notes whose name, writer or model holds every word of `query`, or that `hits` found it in, newest first or by
 * name. */
export function matchingNotes(notes: readonly MemoryNote[], query: string, order: NoteOrder, hits: readonly NoteHit[] = []): NoteMatch[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  const found = new Map(hits.map((hit) => [hit.name, hit.match]))
  const searched = (note: MemoryNote) => [note.name, originLabel(note.origin), note.model ?? ""].join(" ").toLowerCase()
  return notes
    .filter((note) => found.has(note.name) || words.every((word) => searched(note).includes(word)))
    .sort((left, right) => (order === "updated" ? right.updated_ms - left.updated_ms : 0) || left.name.localeCompare(right.name))
    .map((note) => ({ note, match: found.get(note.name) ?? null }))
}

const folder = (subpath = "") => subpath.replace(/\/?$/, "/")

/** The targets of `targets` that reach a project or folder `collection` does not show in yet. */
export const addedTargets = (collection: Pick<MemoryCollection, "everywhere" | "targets">, targets: readonly MemoryTarget[]) =>
  collection.everywhere ? [] : targets.filter((target) => !collection.targets.some((old) => old.project === target.project && (!old.subpath || folder(target.subpath).startsWith(folder(old.subpath)))))

/** What saving `patch` shows the notes already in `collection` to that it did not before: more projects, each by
 * `name`, places outside the bound folders, or both, a sentence each. */
export function saveImpact(collection: MemoryCollection, patch: CollectionPatch, name: (project: string) => string): string | null {
  const { note_count: count, id } = collection
  if (count === 0) return null
  const added = addedTargets(collection, patch.targets ?? [])
  const reach = !collection.everywhere && patch.everywhere === true ? visibleEverywhere(count, id) : added.length > 0 ? visibleTo(count, id, added.map((target) => targetText(name(target.project), target.subpath))) : null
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
        setNotice(saved(collectionTitle(base, view.state === "ready" ? view.read.catalog.collections : [])))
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
