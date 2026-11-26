import { useEffect, useRef, useState } from "react"
import { toast } from "sonner"

import { MAX_MARKS } from "@/annotate/marks"
import { MARKS_FULL, NOTES_FULL } from "@/annotate/playback"
import { marksLeft, parseSidecar, serializeSidecar, sidecarPath, type Media, type Sidecar, type SidecarRead } from "@/annotate/sidecar"
import { errorMessage } from "@/lib/error-message"
import { WorkbenchError } from "@/workbench/client"
import type { HostedWorkbench } from "#web/workbench/editors"
import type { Workbench } from "#web/workbench/use-workbench"

export const NOTES_NOT_SAVED = "The notes changed on disk, so Caudra did not save this change. Check them, then try again."
export const UNREADABLE_CHANGE = "This change would leave the notes file unreadable, so Caudra did not save it."
export const NEWER_NOTES_UNCHANGED = "A newer version of Caudra wrote these notes, so Caudra did not save this change."
/** The refusals of a write over notes that changed, or of a first save where notes appeared. */
const CONFLICTS: ReadonlySet<number> = new Set([409, 412])
const NOT_FOUND = 404

export type Notes =
  | { kind: "loading" }
  | { kind: "none" }
  | { kind: "unreadable" }
  | { kind: "failed"; error: string }
  | ({ kind: "read"; hash: string } & SidecarRead)

/** Whether `error` refused a write because the notes changed on disk, or appeared, since they were read. */
export function isConflict(error: unknown): boolean {
  return error instanceof WorkbenchError && CONFLICTS.has(error.status)
}

/** The text of the notes file that holds `sidecar`. Throws why there is none when Caudra would not
 * read that file back, or would read it as a newer Caudra's, so a write of it never leaves the
 * notes unreadable or writes over notes a newer Caudra wrote. */
function sidecarText(sidecar: Sidecar): string {
  const text = serializeSidecar(sidecar)
  const read = parseSidecar(text)
  if (read?.readOnly) throw new Error(NEWER_NOTES_UNCHANGED)
  if (read) return text
  throw new Error(sidecar.notes.length > MAX_MARKS ? NOTES_FULL : marksLeft(sidecar.notes) < 0 ? MARKS_FULL : UNREADABLE_CHANGE)
}

/** The notes kept beside the file at `path`, read again whenever the watch says they changed. Notes
 * on anything but `media` are unreadable here.
 *
 * `save` writes a sidecar over the notes as some earlier `notes` read them, or makes the notes file
 * when they found none, once every change before it is done, and throws what the write threw.
 * `change` writes what its edit makes of the notes, once every change before it is done, over the
 * notes as the last of them left them. It answers whether the file took them, and a refusal over
 * notes that changed on disk reads them again. `settled` answers the notes once every change so far
 * is written. */
export function useSidecar(
  client: HostedWorkbench["client"],
  { batch, includeIgnored }: Pick<Workbench, "batch" | "includeIgnored">,
  path: string,
  media: Media
) {
  const notesPath = sidecarPath(path)
  const [notes, setNotes] = useState<Notes>({ kind: "loading" })
  const [changed, setChanged] = useState(batch.sequence)
  const [reloads, setReloads] = useState(0)
  /** The notes as last read or written, which each change applies to in turn. */
  const latest = useRef(notes)
  latest.current = notes
  const writes = useRef(Promise.resolve(true))
  useEffect(() => {
    if (batch.all || batch.paths.has(notesPath)) setChanged(batch.sequence)
  }, [batch, notesPath])
  useEffect(() => {
    let live = true
    client.read(notesPath, { include_ignored: includeIgnored }).then(
      (read) => {
        if (!live || read.status === 304) return
        const parsed = read.binary ? null : parseSidecar(new TextDecoder().decode(read.bytes))
        setNotes(parsed?.sidecar.source.media === media ? { kind: "read", hash: read.hash, ...parsed } : { kind: "unreadable" })
      },
      (error: unknown) => {
        if (!live) return
        setNotes(error instanceof WorkbenchError && error.status === NOT_FOUND ? { kind: "none" } : { kind: "failed", error: errorMessage(error) })
      }
    )
    return () => {
      live = false
    }
  }, [client, notesPath, includeIgnored, media, changed, reloads])

  const save = (base: Notes, next: Sidecar) => {
    const turn = writes.current.then(async () => {
      const text = sidecarText(next)
      const written = base.kind === "read" ? await client.write(notesPath, text, base.hash, includeIgnored) : await client.createFile(notesPath, text)
      latest.current = { kind: "read", hash: written.hash, sidecar: next, readOnly: false }
      setNotes(latest.current)
    })
    writes.current = turn.then(
      () => true,
      () => false
    )
    return turn
  }

  const change = (edit: (sidecar: Sidecar) => Sidecar) => {
    const turn = writes.current.then(async () => {
      const base = latest.current
      if (base.kind !== "read") return false
      const next = edit(base.sidecar)
      try {
        const written = await client.write(notesPath, sidecarText(next), base.hash, includeIgnored)
        latest.current = { kind: "read", hash: written.hash, sidecar: next, readOnly: false }
        setNotes(latest.current)
        return true
      } catch (error) {
        const conflict = isConflict(error)
        toast.error(conflict ? NOTES_NOT_SAVED : errorMessage(error))
        if (conflict) setReloads((count) => count + 1)
        return false
      }
    })
    writes.current = turn
    return turn
  }

  const settled = async () => {
    await writes.current
    return latest.current
  }

  return { notes, save, change, settled }
}
