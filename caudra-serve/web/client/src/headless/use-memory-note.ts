import { useCallback, useState } from "react"

import { memoryRefusal, refusedOutcome, useMemoryRead } from "@/headless/use-memory-collections"
import { refusedStale } from "@/headless/use-node-library"
import type { MemoryNoteText, MemoryOwner } from "@/memory/api"
import { NOTE_TAKEN, noteNameProblem, STALE_NOTE } from "@/memory/text"
import { useApp } from "@/store"

/** How a save or delete ended: done, with the note's name, or not. */
export type NoteOutcome = { done: true; name: string } | { done: false }

/** One note of a collection, read and changed at the revision read, or a new one when `name` is null, which saves only
 * while no note of its name exists. A stale save says so and offers to read it again, which drops the edits. */
export function useMemoryNote(owner: MemoryOwner, collection: string, name: string | null) {
  const client = useApp((state) => state.memoryClient)
  const read = useCallback((signal?: AbortSignal) => (name === null ? Promise.resolve(null) : client.note(owner, collection, name, signal)), [client, owner, collection, name])
  const loaded = useMemoryRead(owner, read)
  const { view } = loaded
  const note = view.state === "ready" ? view.read : null
  const [named, setNamed] = useState("")
  const [body, setBody] = useState("")
  const [editing, setEditing] = useState(name === null)
  const [base, setBase] = useState<MemoryNoteText | null>(null)
  const [problem, setProblem] = useState<string | null>(null)
  const [nameProblem, setNameProblem] = useState<string | null>(null)
  const [stale, setStale] = useState(false)
  const [saving, setSaving] = useState(false)
  if (note !== null && (note.name !== base?.name || note.revision !== base.revision)) {
    setBase(note)
    setBody(note.body)
    setEditing(false)
    setStale(false)
    setProblem(null)
  }

  return {
    view,
    note,
    canWrite: view.state === "ready" && view.canWrite,
    named,
    setNamed: (next: string) => {
      setNamed(next)
      setNameProblem(null)
    },
    nameProblem,
    body,
    setBody,
    editing,
    edit: () => setEditing(true),
    cancel: () => {
      setBody(base?.body ?? "")
      setEditing(false)
      setProblem(null)
    },
    problem,
    stale,
    saving,
    reload: loaded.reload,
    save: async (): Promise<NoteOutcome> => {
      const target = name ?? named.trim()
      if (name === null) {
        const refused = noteNameProblem(target)
        if (refused !== null) {
          setNameProblem(refused)
          return { done: false }
        }
      }
      setSaving(true)
      setProblem(null)
      try {
        const written = await client.writeNote(owner, collection, target, base?.revision ?? null, body)
        setEditing(false)
        loaded.reload()
        return { done: true, name: written.name }
      } catch (error) {
        const outcome = refusedOutcome(error, name === null ? NOTE_TAKEN : STALE_NOTE)
        if (outcome.done) return { done: false }
        setStale(outcome.stale && name !== null)
        if (outcome.field === "name") setNameProblem(outcome.message)
        else setProblem(outcome.message)
        return { done: false }
      } finally {
        setSaving(false)
      }
    },
    remove: async (): Promise<NoteOutcome> => {
      if (base === null) return { done: false }
      try {
        await client.deleteNote(owner, collection, base.name, base.revision)
        return { done: true, name: base.name }
      } catch (error) {
        setStale(refusedStale(error))
        setProblem(memoryRefusal(error, STALE_NOTE))
        return { done: false }
      }
    },
  }
}

export type MemoryNoteEditor = ReturnType<typeof useMemoryNote>
