import { lazy, Suspense, useMemo, useState } from "react"
import { AtSignIcon, StickyNoteIcon } from "lucide-react"
import { toast } from "sonner"

import type { Mark } from "@/annotate/marks"
import { annotated, describeSidecar, sidecarMarks, targetPhrase, withNoteText, withoutNote, type ImageSource } from "@/annotate/sidecar"
import { WITH_MARKS, draftRefusal, imageRefusal, textAttachment, type ImageAttachment } from "@/composer/draft"
import { toBase64 } from "@/lib/base64"
import { errorMessage } from "@/lib/error-message"
import { randomId } from "@/lib/random-id"
import type { ImageMedia } from "@/media/model"
import { NotesList } from "#web/annotate/notes-list"
import { pictureBlob, withMarks, type Picture } from "#web/annotate/render"
import { isConflict, useSidecar, type Notes } from "#web/annotate/use-sidecar"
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

/** The editor open over `picture`, started from the notes as they were then. */
type Editing = { picture: Picture; source: ImageSource; base: Notes; initial: Mark[] }

export function notesName(name: string): string {
  return `Notes on ${name}`
}

export function notAttached(name: string): string {
  return `Could not attach ${name}`
}

/** An image file in a tab, with the notes kept beside it drawn over it. Annotate edits them in the
 * annotation editor and saves them to the notes file, never to the image. The list below the image
 * edits each note's text and deletes notes, and pointing at a note fades the marks of the others.
 * Attach to chat adds the notes in words, the image when the chat takes it, and the image with the
 * notes drawn in when they were made on it as it is now, each image while one message carries it.
 * A toast names each image it could not attach, and why. */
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
  const { notes, save, change, settled } = useSidecar(client, workbench, path, "image")
  const [editing, setEditing] = useState<Editing | null>(null)
  const [active, setActive] = useState<string | null>(null)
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
    const base = await settled()
    setEditing({ picture, source, base, initial: sidecarMarks(base.kind === "read" ? base.sidecar : null) })
  }

  const saveEdited = async ({ source, base }: Editing, list: Mark[]) => {
    const next = annotated(base.kind === "read" ? base.sidecar : null, list, source, new Date().toISOString())
    try {
      await save(base, next)
      setEditing(null)
    } catch (error) {
      toast.error(isConflict(error) ? NOTES_CHANGED : errorMessage(error))
    }
  }

  const attach = async () => {
    const written = await settled()
    const kept = written.kind === "read" ? written.sidecar : null
    const { picture, hash: current, size } = await readPicture()
    const original: ImageAttachment = { id: randomId(), kind: "image", name, size, ...picture }
    const matches = kept?.source.sha256 === current
    // Marks made on another version of the image would be drawn where they no longer belong.
    const list = matches ? kept.notes.flatMap((note) => note.marks) : []
    const described = kept ? [{ ...textAttachment(describeSidecar(kept, matches ? "matches" : "changed")), name: notesName(name) }] : []
    const images: ImageAttachment[] = []
    const leftOut: { name: string; reason: string }[] = []
    /** Takes `image` unless `refusal` says why not, or one message cannot carry it beside the notes
     * and the images taken before it. */
    const offer = (image: ImageAttachment, refusal: string | null) => {
      const reason = refusal ?? draftRefusal({ text: "", attachments: [...images, image, ...described] })
      if (reason) leftOut.push({ name: image.name, reason })
      else images.push(image)
    }
    offer(original, imageRefusal({ size, type: picture.mimeType }))
    if (list.length) {
      const copy = `${name}${WITH_MARKS}`
      await withMarks(original, list).then(
        (marked) => offer({ id: randomId(), kind: "image", name: copy, size: marked.size, mimeType: marked.mimeType, data: marked.data }, null),
        (error: unknown) => leftOut.push({ name: copy, reason: errorMessage(error) })
      )
    }
    const attachments = [...images, ...described]
    if (attachments.length) addToChat(...attachments)
    for (const missing of leftOut) toast.error(notAttached(missing.name), { description: missing.reason })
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
            onConfirm={(list) => void saveEdited(editing, list)}
            onCancel={() => setEditing(null)}
          />
        </Suspense>
      )}
    </>
  )
}
