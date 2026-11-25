import { lazy, Suspense, useEffect, useMemo, useRef, useState } from "react"
import { AtSignIcon, StickyNoteIcon } from "lucide-react"
import { toast } from "sonner"

import type { Mark } from "@/annotate/marks"
import {
  annotated,
  describeSidecar,
  parseSidecar,
  serializeSidecar,
  sidecarMarks,
  sidecarPath,
  targetPhrase,
  withNoteText,
  withoutNote,
  type ImageSource,
  type Sidecar,
  type SidecarRead
} from "@/annotate/sidecar"
import { MAX_ATTACHMENT_BYTES, WITH_MARKS, imageRefusal, textAttachment, type ImageAttachment } from "@/composer/draft"
import { toBase64 } from "@/lib/base64"
import { errorMessage } from "@/lib/error-message"
import { randomId } from "@/lib/random-id"
import type { ImageMedia } from "@/media/model"
import { WorkbenchError } from "@/workbench/client"
import { NotesList } from "#web/annotate/notes-list"
import { pictureBlob, withMarks, type Picture } from "#web/annotate/render"
import { usePanel } from "#web/router"
import type { HostedWorkbench } from "./editors"
import { useAddToChat } from "./open"
import type { Workbench } from "./use-workbench"

const ImageViewer = lazy(() => import("#web/media/image-viewer"))
const Editor = lazy(() => import("#web/annotate/editor"))

export const ANNOTATE = "Annotate"
export const ATTACH_TO_CHAT = "Attach to chat"
export const SAVE_NOTES = "Save notes"
export const ORIGINAL_CHANGED = "The image changed after these notes were made. Check that they still line up."
export const NEWER_NOTES = "A newer version of Caudra wrote these notes, so they open read-only."
export const UNREADABLE_NOTES = "Caudra cannot read the notes file beside this image, so it leaves it unchanged."
export const IMAGE_UNREADABLE = "Could not read this image."
export const NOTES_CHANGED = "The notes changed on disk while you edited them. Cancel, then annotate again to see them."
export const NOTES_NOT_SAVED = "The notes changed on disk, so Caudra did not save this change. Check them, then try again."
/** The refusals of a write over notes that changed, or of a first save where notes appeared. */
const CONFLICTS: ReadonlySet<number> = new Set([409, 412])
const NOT_FOUND = 404

type Notes =
  | { kind: "loading" }
  | { kind: "none" }
  | { kind: "unreadable" }
  | { kind: "failed"; error: string }
  | ({ kind: "read"; hash: string } & SidecarRead)
/** The editor open over `picture`, started from the notes as they were then. */
type Editing = { picture: Picture; source: ImageSource; base: Notes; initial: Mark[] }

export function notesName(name: string): string {
  return `Notes on ${name}`
}

/** The notes kept beside the image at `path`, read again whenever the watch says they changed. */
function useNotes(client: HostedWorkbench["client"], workbench: Workbench, path: string) {
  const notesPath = sidecarPath(path)
  const { batch, includeIgnored } = workbench
  const [notes, setNotes] = useState<Notes>({ kind: "loading" })
  const [changed, setChanged] = useState(batch.sequence)
  const [reloads, setReloads] = useState(0)
  useEffect(() => {
    if (batch.all || batch.paths.has(notesPath)) setChanged(batch.sequence)
  }, [batch, notesPath])
  useEffect(() => {
    let live = true
    client.read(notesPath, { include_ignored: includeIgnored }).then(
      (read) => {
        if (!live || read.status === 304) return
        const parsed = read.binary ? null : parseSidecar(new TextDecoder().decode(read.bytes))
        setNotes(parsed?.sidecar.source.media === "image" ? { kind: "read", hash: read.hash, ...parsed } : { kind: "unreadable" })
      },
      (error: unknown) => {
        if (!live) return
        setNotes(error instanceof WorkbenchError && error.status === NOT_FOUND ? { kind: "none" } : { kind: "failed", error: errorMessage(error) })
      }
    )
    return () => {
      live = false
    }
  }, [client, notesPath, includeIgnored, changed, reloads])
  return [notes, setNotes, () => setReloads((count) => count + 1)] as const
}

/** An image file in a tab, with the notes kept beside it drawn over it. Annotate edits them in the
 * annotation editor and saves them to the notes file, never to the image. The list below the image
 * edits each note's text and deletes notes, and pointing at a note fades the marks of the others.
 * Attach to chat adds the image, the image with the notes drawn in when they were made on it as it
 * is now, and the notes in words. */
export default function ImageNotes({
  item,
  path,
  hash,
  client,
  workbench
}: {
  item: ImageMedia
  path: string
  hash: string
  client: HostedWorkbench["client"]
  workbench: Workbench
}) {
  const [notes, setNotes, reload] = useNotes(client, workbench, path)
  const [editing, setEditing] = useState<Editing | null>(null)
  const [active, setActive] = useState<string | null>(null)
  /** The notes as last read or written, which each list edit applies to in turn. */
  const latest = useRef(notes)
  latest.current = notes
  const writes = useRef(Promise.resolve(true))
  const { sessionId } = usePanel()
  const addToChat = useAddToChat()
  const name = path.split("/").at(-1) || path
  const sidecar = notes.kind === "read" ? notes.sidecar : null
  const stale = sidecar !== null && sidecar.source.sha256 !== hash
  const editable = notes.kind === "none" || (notes.kind === "read" && !notes.readOnly)
  const overlay = useMemo(() => {
    if (notes.kind !== "read" || notes.sidecar.source.media !== "image") return undefined
    const owners = notes.sidecar.notes.flatMap((note) => note.marks.map(() => note.id))
    const faded = active === null ? undefined : owners.flatMap((owner, index) => (owner === active ? [] : [index]))
    return { list: sidecarMarks(notes.sidecar), size: notes.sidecar.source, faded }
  }, [notes, active])
  const message =
    notes.kind === "failed"
      ? notes.error
      : notes.kind === "unreadable"
        ? UNREADABLE_NOTES
        : notes.kind === "read" && notes.readOnly
          ? NEWER_NOTES
          : stale
            ? ORIGINAL_CHANGED
            : null

  const readPicture = async () => {
    const read = await client.read(path, { include_ignored: workbench.includeIgnored })
    if (read.status === 304) throw new Error(IMAGE_UNREADABLE)
    const picture = { mimeType: read.contentType.split(";")[0].trim(), data: toBase64(new Uint8Array(read.bytes)) }
    return { picture, hash: read.hash, size: read.bytes.byteLength }
  }

  const annotate = async () => {
    const { picture, hash: sha256 } = await readPicture()
    const bitmap = await createImageBitmap(pictureBlob(picture)).catch(() => {
      throw new Error(IMAGE_UNREADABLE)
    })
    const source: ImageSource = { name, sha256, media: "image", width: bitmap.width, height: bitmap.height }
    bitmap.close()
    setEditing({ picture, source, base: notes, initial: sidecarMarks(sidecar) })
  }

  const save = async ({ source, base }: Editing, list: Mark[]) => {
    const kept: Sidecar | null = base.kind === "read" ? base.sidecar : null
    const next = annotated(kept, list, source, new Date().toISOString())
    const text = serializeSidecar(next)
    try {
      const written =
        base.kind === "read"
          ? await client.write(sidecarPath(path), text, base.hash, workbench.includeIgnored)
          : await client.createFile(sidecarPath(path), text)
      setNotes({ kind: "read", hash: written.hash, sidecar: next, readOnly: false })
      setEditing(null)
    } catch (error) {
      toast.error(error instanceof WorkbenchError && CONFLICTS.has(error.status) ? NOTES_CHANGED : errorMessage(error))
    }
  }

  /** Writes the notes `edit` makes of them, once every list edit before it is done, and answers
   * whether the file took them. A refusal over notes that changed reads them again. */
  const change = (edit: (sidecar: Sidecar) => Sidecar) => {
    const turn = writes.current.then(async () => {
      const base = latest.current
      if (base.kind !== "read") return false
      const next = edit(base.sidecar)
      try {
        const written = await client.write(sidecarPath(path), serializeSidecar(next), base.hash, workbench.includeIgnored)
        latest.current = { kind: "read", hash: written.hash, sidecar: next, readOnly: false }
        setNotes(latest.current)
        return true
      } catch (error) {
        const conflict = error instanceof WorkbenchError && CONFLICTS.has(error.status)
        toast.error(conflict ? NOTES_NOT_SAVED : errorMessage(error))
        if (conflict) reload()
        return false
      }
    })
    writes.current = turn
    return turn
  }

  const attach = async () => {
    await writes.current
    const kept = latest.current.kind === "read" ? latest.current.sidecar : null
    const { picture, hash: current, size } = await readPicture()
    const refusal = imageRefusal({ size, type: picture.mimeType })
    if (refusal) return toast.error(refusal)
    const original: ImageAttachment = { id: randomId(), kind: "image", name, size, ...picture }
    const matches = kept?.source.sha256 === current
    // Marks made on another version of the image would be drawn where they no longer belong.
    const list = matches ? kept.notes.flatMap((note) => note.marks) : []
    const marked = list.length ? await withMarks(original, list) : null
    const composite: ImageAttachment[] =
      marked && original.size + marked.size <= MAX_ATTACHMENT_BYTES
        ? [{ id: randomId(), kind: "image", name: `${name}${WITH_MARKS}`, size: marked.size, mimeType: marked.mimeType, data: marked.data }]
        : []
    const described = kept ? [{ ...textAttachment(describeSidecar(kept, matches ? "matches" : "changed")), name: notesName(name) }] : []
    addToChat(original, ...composite, ...described)
  }

  const run = (action: () => Promise<unknown>) => () => {
    action().catch((error: unknown) => toast.error(errorMessage(error)))
  }

  return (
    <>
      {message && (
        <p role="status" className="shrink-0 border-b px-3 py-2 text-xs text-muted-foreground">
          {message}
        </p>
      )}
      <Suspense fallback={<p className="media-placeholder">Loading preview…</p>}>
        <ImageViewer
          item={item}
          marks={overlay}
          actions={
            <>
              <button className="media-action" disabled={!editable} onClick={run(annotate)}>
                <StickyNoteIcon className="size-4" />
                {ANNOTATE}
              </button>
              <button className="media-action" disabled={!sessionId} onClick={run(attach)}>
                <AtSignIcon className="size-4" />
                {ATTACH_TO_CHAT}
              </button>
            </>
          }
        />
      </Suspense>
      {notes.kind === "read" && (
        <NotesList
          notes={notes.sidecar.notes}
          summarize={targetPhrase}
          readOnly={notes.readOnly}
          save={(id, text) => change((kept) => withNoteText(kept, id, text))}
          remove={(id) => change((kept) => withoutNote(kept, id))}
          onActive={setActive}
        />
      )}
      {editing && (
        <Suspense fallback={null}>
          <Editor
            title={name}
            image={editing.picture}
            initial={editing.initial}
            confirmLabel={SAVE_NOTES}
            onConfirm={(list) => void save(editing, list)}
            onCancel={() => setEditing(null)}
          />
        </Suspense>
      )}
    </>
  )
}
