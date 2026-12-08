import { lazy, Suspense, useEffect, useMemo, useRef, useState } from "react"
import { StickyNoteIcon } from "lucide-react"
import { toast } from "sonner"

import { PDF_FEATURE } from "@/acp/composer"
import type { Mark } from "@/annotate/marks"
import { PDF_CHANGED, SHOW_NOTE, UNREADABLE_PDF_NOTES, pageMarks, pageName, shownMarks, type PageView } from "@/annotate/pdf"
import { annotated, describeSidecar, marksLeft, onPage, sidecarMarks, targetPhrase, withNoteText, withoutNote, type NoteTarget, type PdfSource } from "@/annotate/sidecar"
import { MAX_IMAGE_BYTES, MAX_PDF_BYTES, WITH_MARKS, draftRefusal, readAttachment, textAttachment, type Attachment, type ImageAttachment } from "@/composer/draft"
import { toBase64 } from "@/lib/base64"
import { errorMessage } from "@/lib/error-message"
import { randomId } from "@/lib/random-id"
import type { PdfMedia } from "@/media/model"
import type { Made, Prepare } from "@/sessions/send-to"
import type { WorktreeFile } from "@/sessions/source"
import { sessionFeatures } from "@/store"
import type { Stream } from "@/workbench/schema"
import { NotesList, type NoteAction } from "#web/annotate/notes-list"
import { MARKS_FAILED, canvasPicture, drawMarks, type Picture } from "#web/annotate/render"
import { isConflict, useSidecar, type Notes } from "#web/annotate/use-sidecar"
import { changedSince } from "#web/media/client"
import type { LoadedPdf, PageMarks } from "#web/media/pdf-viewer"
import { SendToSession } from "#web/sessions/send-to-session"
import { useSendTo } from "#web/sessions/use-send-to"
import type { HostedWorkbench } from "./editors"
import { ANNOTATE, NEWER_NOTES, NOTES_CHANGED, SAVE_NOTES, notesName } from "./image-notes"
import type { Workbench } from "./use-workbench"

const PdfViewer = lazy(() => import("#web/media/pdf-viewer"))
const Editor = lazy(() => import("#web/annotate/editor"))

const PDF_TYPE = "application/pdf"
const LOADING = <p className="media-placeholder">Loading preview…</p>

/** The version of the PDF a tab shows, and its length at that version. */
type Shown = Pick<Stream, "version" | "bytes">
/** The PDF the viewer loaded, and the version it read. */
type Loaded = LoadedPdf & { version: string }
/** The editor open over a page, started from the notes as they were then. */
type Editing = { picture: Picture; view: PageView; page: number; source: PdfSource; base: Notes; initial: Mark[]; limit: number }

/** A PDF file in a tab, read at one version, with the notes kept beside it drawn over the page
 * each is on. Annotate edits the notes on the page shown in the annotation editor and saves them
 * with the hash of that version, never to the PDF, so the tab says when the file has changed
 * since. The list below edits each note's text, deletes notes, and shows a note's page. Adding to
 * a session adds the page shown, with the marks drawn in when they were made on this version, the
 * notes in words, and the PDF itself when the session takes PDFs and one message can carry it. A large file streams at the version
 * `stream` names until the tab reloads, and `changed` hears when the file has left it; otherwise
 * the tab probes for a version, and probes again once the file has left it. */
export default function PdfNotes({
  item,
  path,
  client,
  workbench,
  stream,
  changed,
  source
}: {
  item: PdfMedia
  path: string
  client: HostedWorkbench["client"]
  workbench: Workbench
  stream?: Shown
  changed?: () => void
  source: WorktreeFile
}) {
  const { notes, save, change, settled } = useSidecar(client, workbench, path, "pdf")
  const [probed, setProbed] = useState<Shown | null>(null)
  const [probes, setProbes] = useState(0)
  const [loaded, setLoaded] = useState<Loaded | null>(null)
  const [hashed, setHashed] = useState<{ version: string; sha256: string } | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [page, setPage] = useState(1)
  const [editing, setEditing] = useState<Editing | null>(null)
  const [active, setActive] = useState<string | null>(null)
  /** The hash of each version asked for, so a version is hashed once. */
  const hashes = useRef(new Map<string, Promise<string>>())
  const sendTo = useSendTo(source)
  const name = path.split("/").at(-1) || path
  const shown = stream ?? probed
  const version = shown?.version
  const sidecar = notes.kind === "read" ? notes.sidecar : null
  const current = hashed && hashed.version === version ? hashed.sha256 : null
  const stale = sidecar !== null && current !== null && sidecar.source.sha256 !== current
  const editable = (notes.kind === "none" || (notes.kind === "read" && !notes.readOnly)) && loaded !== null && failure === null
  const overlay = useMemo(() => {
    const pages = new Map<number, PageMarks>()
    for (const number of new Set(sidecar?.notes.flatMap((note) => (note.target.type === "pdf" ? [note.target.page] : [])))) {
      const owners = sidecar!.notes.filter((note) => onPage(note.target, number)).flatMap((note) => note.marks.map(() => note.id))
      if (!owners.length) continue
      const faded = active === null ? undefined : owners.flatMap((owner, index) => (owner === active ? [] : [index]))
      pages.set(number, { list: sidecarMarks(sidecar, number), faded })
    }
    return pages
  }, [sidecar, active])
  const message =
    failure ??
    (notes.kind === "failed"
      ? notes.error
      : notes.kind === "unreadable"
        ? UNREADABLE_PDF_NOTES
        : notes.kind === "read" && notes.readOnly
          ? NEWER_NOTES
          : stale
            ? PDF_CHANGED
            : null)

  const left = () => (changed ? changed() : setProbes((count) => count + 1))
  const failed = (error: unknown) => (changedSince(error) ? left() : setFailure(errorMessage(error)))

  const hashOf = (at: string) => {
    let sha256 = hashes.current.get(at)
    if (!sha256) {
      sha256 = client.hash(path, at).then((reply) => reply.sha256)
      hashes.current.set(at, sha256)
      sha256.catch(() => hashes.current.delete(at))
    }
    return sha256
  }

  useEffect(() => {
    if (stream) return
    let live = true
    client.probe(path).then(
      ({ version, bytes }) => live && setProbed({ version, bytes }),
      (error: unknown) => live && setFailure(errorMessage(error))
    )
    return () => {
      live = false
    }
  }, [client, path, stream, probes])
  useEffect(() => {
    if (!version || notes.kind !== "read") return
    let live = true
    hashOf(version).then(
      (sha256) => live && setHashed({ version, sha256 }),
      (error: unknown) => live && failed(error)
    )
    return () => {
      live = false
    }
  }, [version, notes.kind])

  const annotate = async (pdf: Loaded) => {
    const sha256 = await hashOf(pdf.version)
    const { canvas, view } = await pdf.draw(page)
    const picture = await canvasPicture(canvas, Number.POSITIVE_INFINITY)
    const source: PdfSource = { name, sha256, media: "pdf", pages: pdf.pages }
    const base = await settled()
    const kept = base.kind === "read" ? base.sidecar : null
    const elsewhere = kept?.notes.filter((note) => !onPage(note.target, page)) ?? []
    setEditing({ picture, view, page, source, base, initial: shownMarks(view, sidecarMarks(kept, page)), limit: marksLeft(elsewhere) })
  }

  const saveEdited = async (opened: Editing, list: Mark[]) => {
    const { base, view, source } = opened
    const next = annotated(base.kind === "read" ? base.sidecar : null, pageMarks(view, list), source, new Date().toISOString(), opened.page)
    try {
      await save(base, next)
      setEditing(null)
    } catch (error) {
      toast.error(isConflict(error) ? NOTES_CHANGED : errorMessage(error))
    }
  }

  /** The PDF at `at`, when the session takes PDFs and one message carries it beside `rest`. */
  const original = async (at: string, rest: Attachment[], takesPdf: boolean): Promise<Attachment[]> => {
    if (!takesPdf || !shown || shown.bytes > MAX_PDF_BYTES) return []
    const bytes = new Uint8Array(await (await client.send(client.previewUrl(path, at))).arrayBuffer())
    const pdf = await readAttachment({ name, type: PDF_TYPE, size: bytes.byteLength, base64: async () => toBase64(bytes) }, true)
    return draftRefusal({ text: "", attachments: [pdf, ...rest] }) ? [] : [pdf]
  }

  const attach = async (pdf: Loaded, takesPdf: boolean): Promise<Made> => {
    const written = await settled()
    const kept = written.kind === "read" ? written.sidecar : null
    const matches = kept !== null && kept.source.sha256 === (await hashOf(pdf.version))
    const { canvas, view } = await pdf.draw(page)
    // Marks made on another version of the PDF would be drawn where they no longer belong.
    const list = matches ? sidecarMarks(kept, page) : []
    if (list.length) {
      const context = canvas.getContext("2d")
      if (!context) throw new Error(MARKS_FAILED)
      drawMarks(context, shownMarks(view, list), canvas)
    }
    const picture = await canvasPicture(canvas, MAX_IMAGE_BYTES)
    const shot: ImageAttachment = {
      id: randomId(),
      kind: "image",
      name: `${pageName(name, page)}${list.length ? WITH_MARKS : ""}`,
      size: picture.size,
      mimeType: picture.mimeType,
      data: picture.data
    }
    const described = kept ? [{ ...textAttachment(describeSidecar(kept, matches ? "matches" : "changed")), name: notesName(name) }] : []
    return { attachments: [...(await original(pdf.version, [shot, ...described], takesPdf)), shot, ...described] }
  }
  const prepare: Prepare = (target, state) =>
    loaded &&
    attach(loaded, sessionFeatures(state, target.id).includes(PDF_FEATURE)).catch((error: unknown) => {
      if (!changedSince(error)) throw error
      left()
      return null
    })

  const run = (action: (pdf: Loaded) => Promise<unknown>) => () => {
    if (loaded) action(loaded).catch((error: unknown) => (changedSince(error) ? left() : toast.error(errorMessage(error))))
  }

  const go: NoteAction<NoteTarget> = {
    label: SHOW_NOTE,
    run: ({ target }) => {
      if (target.type === "pdf" && loaded && target.page <= loaded.pages) setPage(target.page)
    }
  }

  const viewed = shown && item.source?.type === "file" ? { ...item, source: { ...item.source, version: shown.version } } : null
  return (
    <>
      {message && (
        <p role="status" className="shrink-0 border-b px-3 py-2 text-xs text-muted-foreground">
          {message}
        </p>
      )}
      {viewed ? (
        <Suspense fallback={LOADING}>
          <PdfViewer
            item={viewed}
            changed={left}
            page={page}
            onPage={setPage}
            marks={overlay}
            onLoad={(pdf) => setLoaded(pdf && { ...pdf, version: viewed.source.version })}
            actions={
              <>
                <button className="media-action" disabled={!editable} onClick={run(annotate)}>
                  <StickyNoteIcon className="size-4" />
                  {ANNOTATE}
                </button>
                <SendToSession media sendTo={sendTo} build={prepare} disabled={!loaded} />
              </>
            }
          />
        </Suspense>
      ) : (
        !failure && LOADING
      )}
      {notes.kind === "read" && (
        <NotesList
          notes={notes.sidecar.notes}
          summarize={targetPhrase}
          readOnly={notes.readOnly}
          save={(id, text) => change((kept) => withNoteText(kept, id, text))}
          remove={(id) => change((kept) => withoutNote(kept, id))}
          onActive={setActive}
          go={go}
        />
      )}
      {editing && (
        <Suspense fallback={null}>
          <Editor
            title={pageName(name, editing.page)}
            image={editing.picture}
            initial={editing.initial}
            limit={editing.limit}
            confirmLabel={SAVE_NOTES}
            onConfirm={(list) => void saveEdited(editing, list)}
            onCancel={() => setEditing(null)}
          />
        </Suspense>
      )}
    </>
  )
}
