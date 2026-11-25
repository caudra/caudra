import { lazy, Suspense, useEffect, useMemo, useState } from "react"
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
  type Sidecar,
  type SidecarRead,
  type SidecarSource
} from "@/annotate/sidecar"
import { MAX_ATTACHMENT_BYTES, WITH_MARKS, imageRefusal, textAttachment, type ImageAttachment } from "@/composer/draft"
import { toBase64 } from "@/lib/base64"
import { errorMessage } from "@/lib/error-message"
import { randomId } from "@/lib/random-id"
import type { ImageMedia } from "@/media/model"
import { WorkbenchError } from "@/workbench/client"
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
type Editing = { picture: Picture; source: SidecarSource; base: Notes; initial: Mark[] }

export function notesName(name: string): string {
  return `Notes on ${name}`
}

/** The notes kept beside the image at `path`, read again whenever the watch says they changed. */
function useNotes(client: HostedWorkbench["client"], workbench: Workbench, path: string) {
  const notesPath = sidecarPath(path)
  const { batch, includeIgnored } = workbench
  const [notes, setNotes] = useState<Notes>({ kind: "loading" })
  const [changed, setChanged] = useState(batch.sequence)
  useEffect(() => {
    if (batch.all || batch.paths.has(notesPath)) setChanged(batch.sequence)
  }, [batch, notesPath])
  useEffect(() => {
    let live = true
    client.read(notesPath, { include_ignored: includeIgnored }).then(
      (read) => {
        if (!live || read.status === 304) return
        const parsed = read.binary ? null : parseSidecar(new TextDecoder().decode(read.bytes))
        setNotes(parsed ? { kind: "read", hash: read.hash, ...parsed } : { kind: "unreadable" })
      },
      (error: unknown) => {
        if (!live) return
        setNotes(error instanceof WorkbenchError && error.status === NOT_FOUND ? { kind: "none" } : { kind: "failed", error: errorMessage(error) })
      }
    )
    return () => {
      live = false
    }
  }, [client, notesPath, includeIgnored, changed])
  return [notes, setNotes] as const
}

/** An image file in a tab, with the notes kept beside it drawn over it. Annotate edits them in the
 * annotation editor and saves them to the notes file, never to the image. Attach to chat adds the
 * image, the image with the notes drawn in, and the notes in words. */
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
  const [notes, setNotes] = useNotes(client, workbench, path)
  const [editing, setEditing] = useState<Editing | null>(null)
  const { sessionId } = usePanel()
  const addToChat = useAddToChat()
  const name = path.split("/").at(-1) || path
  const sidecar = notes.kind === "read" ? notes.sidecar : null
  const stale = sidecar !== null && sidecar.source.sha256 !== hash
  const editable = notes.kind === "none" || (notes.kind === "read" && !notes.readOnly)
  const overlay = useMemo(
    () => (notes.kind === "read" ? { list: sidecarMarks(notes.sidecar), size: notes.sidecar.source } : undefined),
    [notes]
  )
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
    const source: SidecarSource = { name, sha256, media: "image", width: bitmap.width, height: bitmap.height }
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

  const attach = async () => {
    const { picture, size } = await readPicture()
    const refusal = imageRefusal({ size, type: picture.mimeType })
    if (refusal) return toast.error(refusal)
    const original: ImageAttachment = { id: randomId(), kind: "image", name, size, ...picture }
    const list = sidecar?.notes.flatMap((note) => note.marks) ?? []
    const marked = list.length ? await withMarks(original, list) : null
    const composite: ImageAttachment[] =
      marked && original.size + marked.size <= MAX_ATTACHMENT_BYTES
        ? [{ id: randomId(), kind: "image", name: `${name}${WITH_MARKS}`, size: marked.size, mimeType: marked.mimeType, data: marked.data }]
        : []
    const described = sidecar
      ? [{ ...textAttachment([...(stale ? [ORIGINAL_CHANGED] : []), describeSidecar(sidecar)].join("\n")), name: notesName(name) }]
      : []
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
