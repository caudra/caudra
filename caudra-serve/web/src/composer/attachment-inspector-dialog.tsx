import { lazy, Suspense, useEffect, useRef, useState } from "react"
import type { EditorView } from "@codemirror/view"
import { FileIcon } from "lucide-react"

import {
  attachmentText,
  byteLength,
  fileUriPath,
  sentHeading,
  withText,
  type Attachment,
  type ContextSource
} from "@/composer/draft"
import { linesLabel } from "@/composer/pastes"
import { BINARY_HEADER } from "@/workbench/client"
import { sourceUrl } from "@/media/source"
import { formatBytes } from "#web/lib/bytes"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { CopyValue } from "#web/components/surfaces/copy-value"
import { attachmentIcon } from "#web/composer/attachments"
import type { AttachmentInspectorProps } from "#web/composer/attachment-inspector"
import { CANCEL, DiscardConfirm, REMOVE, SAVE } from "#web/composer/paste-editor-dialog"
import { mediaError, mediaRequest } from "#web/media/client"
import { useMediaTarget, useMediaWorktree, useMediaWorktreeKey } from "#web/media/context"
import { boundedBlob, TEXT_PREVIEW_BYTES } from "#web/media/resource"
import { PasteEditorBody } from "./paste-editor-body"

const PdfViewer = lazy(() => import("#web/media/pdf-viewer"))

export const CLOSE = "Close"
export const SENT_UNDER = "The agent reads it under"
export const LINK_NOTE = "Sends a link to this file. The agent reads the file itself."
export const COPY_PATH = "Copy path"
export const LOADING_FILE = "Loading the file…"
export const BINARY_FILE = "This file is binary, so it has no preview."
export const OUTSIDE_WORKTREE = "This file is outside the session's worktree, so it has no preview."
const PATH_WHAT = "Path"
const PREVIEW_CUT = `Showing the first ${formatBytes(TEXT_PREVIEW_BYTES)}.`
const INLINE_TEXT = "Sent as part of your message"
const PASTED_TEXT = "Pasted text"
const FILE_MENTION = "File mention"
const EMBEDDED_FILE = "Attached file"
const SOURCES: Record<ContextSource["kind"], string> = {
  selection: "Quoted from the conversation",
  file: "Selected in",
  browser: "Picked on",
  resource: "MCP resource"
}
const QUOTE = "Quote"
const PDF_TYPE = "application/pdf"
const SAVE_KEY = "s"
const EDITOR_PANELS = ".cm-panel"
const META_SEPARATOR = " · "

type Preview = { text: string; truncated: boolean } | { note: string }

/** Where `attachment` came from, in one line. */
function origin(attachment: Attachment): string {
  switch (attachment.kind) {
    case "context": {
      const { source } = attachment
      if (!source) return QUOTE
      return source.uri && source.kind !== "selection" ? `${SOURCES[source.kind]} ${source.uri}` : SOURCES[source.kind]
    }
    case "text":
      return attachment.inline ? INLINE_TEXT : PASTED_TEXT
    case "resource": {
      const { block } = attachment
      if (block.type === "resource_link") return FILE_MENTION
      return (block.type === "resource" && block.resource.mimeType) || EMBEDDED_FILE
    }
    case "image":
      return attachment.mimeType
  }
}

/** The file whose language colours `attachment`'s text, if it names one. */
function languagePath(attachment: Attachment): string | undefined {
  if (attachment.kind === "context") return attachment.source?.kind === "browser" ? undefined : attachment.source?.uri
  if (attachment.kind === "resource" && attachment.block.type === "resource") return attachment.block.resource.uri
  return undefined
}

/** The start of the file `uri` names in `sessionId`'s worktree, as it stands now. */
function useFilePreview(sessionId: string, uri: string): Preview | null {
  const worktree = useMediaWorktree(sessionId)
  const worktreeKey = useMediaWorktreeKey(sessionId)
  const { node, instance } = useMediaTarget(sessionId)
  const [preview, setPreview] = useState<Preview | null>(null)
  useEffect(() => {
    const path = fileUriPath(uri)
    const tree = worktree()
    if (!path || !tree) return setPreview({ note: OUTSIDE_WORKTREE })
    const controller = new AbortController()
    void (async () => {
      const response = await mediaRequest(sourceUrl({ type: "file", path }, tree, node, instance), { signal: controller.signal })
      if (response.headers.get(BINARY_HEADER) === "true") return { note: BINARY_FILE }
      const { blob, truncated } = await boundedBlob(response, TEXT_PREVIEW_BYTES)
      return { text: await blob.text(), truncated }
    })()
      .catch((error: unknown) => ({ note: mediaError(error) }))
      .then((next) => {
        if (!controller.signal.aborted) setPreview(next)
      })
    return () => controller.abort()
  }, [uri, worktree, worktreeKey, node, instance])
  return preview
}

function FilePreview({ sessionId, uri, path }: { sessionId: string; uri: string; path: string }) {
  const preview = useFilePreview(sessionId, uri)
  if (!preview) return <p role="status" className="text-muted-foreground">{LOADING_FILE}</p>
  if ("note" in preview) return <p role="status" className="text-muted-foreground">{preview.note}</p>
  return (
    <>
      <PasteEditorBody key={uri} value={preview.text} label={path} path={path} />
      {preview.truncated && <p className="text-xs text-muted-foreground">{PREVIEW_CUT}</p>}
    </>
  )
}

/** What `attachment` sends, in a dialog: its text to edit, the file a link
 * names, or a PDF. A Save the draft refuses keeps the dialog open; closing
 * with unsaved edits asks first. */
export default function AttachmentInspectorDialog({ sessionId, attachment, save, remove, close }: AttachmentInspectorProps) {
  const original = attachmentText(attachment)
  const [text, setText] = useState(original ?? "")
  const [confirming, setConfirming] = useState(false)
  const view = useRef<EditorView | null>(null)
  const removed = useRef(false)
  const dirty = original !== null && text !== original
  const blank = text.trim() === ""
  const heading = sentHeading(attachment)
  const block = attachment.kind === "resource" ? attachment.block : null
  const link = block?.type === "resource_link" ? block : null
  const pdf = block?.type === "resource" && "blob" in block.resource && block.resource.mimeType === PDF_TYPE ? block.resource.blob : null
  const Icon = attachmentIcon(attachment)
  const meta = [
    origin(attachment),
    ...(original === null ? [] : [linesLabel(text), formatBytes(byteLength(text))]),
    ...(block?.type === "resource" && "blob" in block.resource ? [formatBytes(attachment.size)] : [])
  ].join(META_SEPARATOR)

  const store = () => {
    if (blank) return
    if (!dirty || save(withText(attachment, text))) close()
  }
  const keepEditing = () => {
    setConfirming(false)
    view.current?.focus()
  }

  return (
    <Dialog open onOpenChange={(open) => open || close()}>
      <DialogContent
        className="attachment-inspector"
        showCloseButton={false}
        data-testid="attachment-inspector"
        data-fill={original !== null || link !== null || pdf !== null ? "" : undefined}
        onOpenAutoFocus={(event) => {
          if (original !== null) event.preventDefault()
        }}
        onCloseAutoFocus={(event) => {
          if (!removed.current) return
          event.preventDefault()
          remove()
        }}
        onEscapeKeyDown={(event) => {
          if (event.target instanceof Element && event.target.closest(EDITOR_PANELS)) return event.preventDefault()
          if (!dirty && !confirming) return
          event.preventDefault()
          if (confirming) keepEditing()
          else setConfirming(true)
        }}
        onInteractOutside={(event) => {
          if (!dirty) return
          event.preventDefault()
          setConfirming(true)
        }}
        onKeyDown={(event) => {
          if (original === null || !(event.metaKey || event.ctrlKey) || event.altKey || event.key.toLowerCase() !== SAVE_KEY) return
          event.preventDefault()
          store()
        }}
      >
        <DialogHeader>
          <DialogTitle className="flex min-w-0 items-center gap-2">
            <Icon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
            <span className="truncate">{attachment.name}</span>
          </DialogTitle>
          <DialogDescription className="break-words">{meta}</DialogDescription>
        </DialogHeader>
        {heading && (
          <p className="text-xs text-muted-foreground" data-testid="attachment-heading">
            {SENT_UNDER} <code className="font-mono break-words text-foreground">{heading}</code>
          </p>
        )}
        {original !== null && (
          <PasteEditorBody value={original} onChange={setText} view={view} label={attachment.name} path={languagePath(attachment)} />
        )}
        {link && (
          <>
            <p className="text-muted-foreground">{LINK_NOTE}</p>
            <CopyValue value={link.name} what={PATH_WHAT} label={COPY_PATH} icon={FileIcon} />
            <FilePreview sessionId={sessionId} uri={link.uri} path={link.name} />
          </>
        )}
        {pdf !== null && (
          <div className="flex min-h-0 flex-1 flex-col overflow-hidden rounded-md border">
            <Suspense fallback={null}>
              <PdfViewer item={{ kind: "pdf", title: attachment.name, source: null, pages: 0 }} data={pdf} />
            </Suspense>
          </div>
        )}
        {confirming && <DiscardConfirm keep={keepEditing} discard={close} />}
        <DialogFooter>
          <Button
            variant="destructive"
            className="sm:me-auto"
            onClick={() => {
              removed.current = true
              close()
            }}
          >
            {REMOVE}
          </Button>
          {original === null ? (
            <Button variant="outline" autoFocus onClick={close}>
              {CLOSE}
            </Button>
          ) : (
            <>
              <Button variant="outline" onClick={close}>
                {CANCEL}
              </Button>
              <Button disabled={blank} onClick={store}>
                {SAVE}
              </Button>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
