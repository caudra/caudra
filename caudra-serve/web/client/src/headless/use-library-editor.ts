import { useCallback, useEffect, useState } from "react"

import { HUB_KIND, type LibraryClient, type LibraryFile, type LibraryKind, type SentFile } from "@/library/api"
import { nameProblem, NEW_NAMES, pathProblem, renamedFrontmatter, saved, created, SKILL_FILE, SKILL_FILE_REQUIRED, STALE_ENTRY, templatePath, templateText } from "@/library/text"
import { libraryRefusal, refusedStale } from "@/headless/use-node-library"
import type { NodeId } from "@/lib/node"

/** One file of an entry while it is edited: text as it is, a binary file in base64. */
export interface DraftFile {
  path: string
  content: string
  binary: boolean
  executable: boolean
}

/** An entry as the editor reads it. */
export interface LoadedEntry {
  name: string
  revision: string
  files: LibraryFile[]
}

/** Where the editor reads an entry from and saves it to: a node's own library, or the hub's. `name` is null for a new
 * entry, which saves only if none of its name exists. */
export interface EditorSource {
  kind: LibraryKind
  name: string | null
  load: (signal?: AbortSignal) => Promise<LoadedEntry>
  /** Saves `files` as `name`, at `revision`, or as a new entry when `revision` is null. */
  save: (name: string, revision: string | null, files: SentFile[]) => Promise<unknown>
}

/** A node's own entry `name` of `kind`, or a new one when null. */
export function nodeSource(client: LibraryClient, node: NodeId, kind: LibraryKind, name: string | null): EditorSource {
  return {
    kind,
    name,
    load: async (signal) => client.entry(node, kind, name ?? "", signal),
    save: (next, revision, files) => (revision === null || name === null
      ? client.create(node, kind, next, files)
      : client.replace(node, kind, name, revision, files, next === name ? undefined : next)),
  }
}

/** The hub library's entry `id` of `kind`, or a new one when null. */
export function hubSource(client: LibraryClient, kind: LibraryKind, entry: { id: string; name: string } | null): EditorSource {
  return {
    kind,
    name: entry?.name ?? null,
    load: async (signal) => client.hubEntry(entry?.id ?? "", signal),
    save: (next, revision, files) => (revision === null || entry === null
      ? client.hubCreate(HUB_KIND[kind], next, files, true)
      : client.hubReplace(entry.id, revision, files, next === entry.name ? undefined : next)),
  }
}

export type EditorState = { state: "loading" } | { state: "failed"; message: string } | { state: "ready" }

const draftOf = (file: LibraryFile): DraftFile => ({ path: file.path, content: file.content ?? "", binary: file.binary, executable: file.executable })
const NEW_FILE_TEXT = ""

/** A skill's SKILL.md or a command file follows the entry rename if its frontmatter still names `from`. */
export function sentFiles(kind: LibraryKind, files: readonly DraftFile[], from: string, name: string): SentFile[] {
  return files.map((file) => ({
    path: file.path,
    content: !file.binary && (kind === "commands" || (kind === "skills" && file.path === SKILL_FILE)) ? renamedFrontmatter(file.content, from, name) : file.content,
    ...(file.binary ? { binary: true } : {}),
    ...(file.executable ? { executable: true } : {}),
  }))
}

/** Edits one entry's name and files, and saves them against the revision read. A skill holds many files, a profile or
 * command one. A stale save says so and offers to read the entry again; any other refusal shows the node's words, such
 * as the loader's message, beside the form. */
export function useLibraryEditor(source: EditorSource, onSaved: (message: string) => void) {
  const fresh = source.name === null
  const [state, setState] = useState<EditorState>(fresh ? { state: "ready" } : { state: "loading" })
  const [name, setName] = useState(source.name ?? NEW_NAMES[source.kind])
  const [loadedName, setLoadedName] = useState(source.name ?? NEW_NAMES[source.kind])
  const [revision, setRevision] = useState<string | null>(null)
  const [files, setFiles] = useState<DraftFile[]>(fresh ? [{ path: templatePath(source.kind), content: templateText(source.kind), binary: false, executable: false }] : [])
  const [selected, setSelected] = useState<string | null>(fresh ? templatePath(source.kind) : null)
  const [problem, setProblem] = useState<string | null>(null)
  const [stale, setStale] = useState(false)
  const [saving, setSaving] = useState(false)
  const [generation, setGeneration] = useState(0)

  const load = source.load
  useEffect(() => {
    if (fresh) return
    const cancel = new AbortController()
    setState({ state: "loading" })
    load(cancel.signal).then(
      (entry) => {
        if (cancel.signal.aborted) return
        const drafts = entry.files.map(draftOf)
        setName(entry.name)
        setLoadedName(entry.name)
        setRevision(entry.revision)
        setFiles(drafts)
        setSelected(drafts.find((file) => file.path === SKILL_FILE)?.path ?? drafts[0]?.path ?? null)
        setProblem(null)
        setStale(false)
        setState({ state: "ready" })
      },
      (error: unknown) => { if (!cancel.signal.aborted) setState({ state: "failed", message: libraryRefusal(error) }) },
    )
    return () => cancel.abort()
  }, [fresh, load, generation])

  const paths = files.map((file) => file.path)
  const change = (path: string, update: (file: DraftFile) => DraftFile) => setFiles((current) => current.map((file) => (file.path === path ? update(file) : file)))
  const reload = useCallback(() => setGeneration((current) => current + 1), [])

  return {
    kind: source.kind,
    fresh,
    state,
    /** How many times the entry was read again, which a view of its files starts over at. */
    generation,
    name,
    setName,
    nameProblem: nameProblem(source.kind, name.trim()),
    files,
    selected: files.find((file) => file.path === selected) ?? null,
    select: setSelected,
    problem,
    stale,
    saving,
    reload,
    edit: (path: string, content: string) => change(path, (file) => ({ ...file, content })),
    setExecutable: (path: string, executable: boolean) => change(path, (file) => ({ ...file, executable })),
    /** Adds `path` with `content`, or answers why it cannot. */
    addFile: (path: string, content = NEW_FILE_TEXT, binary = false): string | null => {
      const refused = pathProblem(path, paths)
      if (refused !== null) return refused
      setFiles((current) => [...current, { path, content, binary, executable: false }])
      setSelected(path)
      return null
    },
    /** Moves `from` to `to`, or answers why it cannot. */
    renameFile: (from: string, to: string): string | null => {
      if (from === to) return null
      const refused = pathProblem(to, paths.filter((path) => path !== from))
      if (refused !== null) return refused
      change(from, (file) => ({ ...file, path: to }))
      if (selected === from) setSelected(to)
      return null
    },
    deleteFile: (path: string) => {
      const left = files.filter((file) => file.path !== path)
      setFiles(left)
      if (selected === path) setSelected(left[0]?.path ?? null)
    },
    /** Saves the entry, answering whether it did. */
    save: async (): Promise<boolean> => {
      const next = name.trim()
      const refused = nameProblem(source.kind, next) ?? (source.kind === "skills" && !paths.includes(SKILL_FILE) ? SKILL_FILE_REQUIRED : null)
      if (refused !== null) {
        setProblem(refused)
        return false
      }
      setSaving(true)
      setProblem(null)
      try {
        await source.save(next, revision, sentFiles(source.kind, files, loadedName, next))
        onSaved(fresh ? created(next) : saved(next))
        return true
      } catch (error) {
        setStale(refusedStale(error))
        setProblem(libraryRefusal(error, STALE_ENTRY))
        return false
      } finally {
        setSaving(false)
      }
    },
  }
}

export type LibraryEditor = ReturnType<typeof useLibraryEditor>
