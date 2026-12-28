import { useState, type ReactNode } from "react"
import { DownloadIcon, EllipsisVerticalIcon, FolderInputIcon } from "lucide-react"
import { toast } from "sonner"

import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { usePanel } from "#web/router"
import { SendToSession } from "#web/sessions/send-to-session"
import { SaveToDialog } from "#web/workbench/save-as-dialog"
import { worktreeRefOf } from "#web/workbench/use-worktree"
import { MAX_IMAGE_BYTES, MAX_TEXT_BYTES, imageRefusal, textAttachment, type Attachment } from "@/composer/draft"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { toBase64 } from "@/lib/base64"
import { randomId } from "@/lib/random-id"
import { artifactFileName } from "@/media/artifacts"
import { MEDIA_CAPABILITIES, type MediaItem, type MediaSource } from "@/media/model"
import { previewText } from "@/media/sheet"
import { sourceUrl } from "@/media/source"
import type { Made } from "@/sessions/send-to"
import type { Source } from "@/sessions/source"
import { useApp } from "@/store"
import { mediaError, mediaRequest } from "./client"
import { useMediaTarget, useMediaWorktree } from "./context"
import { useDownload } from "./download"
import { attachedPicture, NotDrawn } from "./drawing-render"
import { notDrawn, pictureNote } from "./drawing-words"
import { boundedBlob } from "./resource"
import { useMediaSendTo } from "./use-media-send-to"

export const SAVE_TO_PROJECT = "Save to project"
export const MORE_ACTIONS = "More actions"
/** The most a project copy holds, as the workbench writes files; a drawing may hold more. */
export const SAVE_BYTES = 8 * 1024 * 1024
const MIB = 1024 * 1024
const TOO_LARGE_TO_ATTACH = "This file is too large to attach. Download it instead."
const PICTURE_EXTENSION = ".png"

type Saving = { item: MediaItem; blob: Blob }

/** Adding `item` to a session, `children`, and a menu that downloads it or saves it to a project, as
 * far as its kind allows. `sentFrom` names the artifact, as what it adds to a session came from. */
export function ArtifactActions({ item, sentFrom, children }: { item: MediaItem; sentFrom?: Source; children?: ReactNode }) {
  const { source } = item
  return source && source.type !== "base64" ? <SourceActions item={item} source={source} sentFrom={sentFrom}>{children}</SourceActions> : children
}

function SourceActions({ item, source, sentFrom, children }: { item: MediaItem; source: MediaSource; sentFrom?: Source; children?: ReactNode }) {
  const capabilities = MEDIA_CAPABILITIES[item.kind]
  const { sessionId } = usePanel()
  const worktree = useMediaWorktree(sessionId)
  const { node } = useMediaTarget(sessionId)
  const sendTo = useMediaSendTo(item, sentFrom)
  const openFile = useApp((state) => state.openFile)
  const [saving, setSaving] = useState<Saving | null>(null)
  const [busy, setBusy] = useState(false)
  const shownCells = item.kind === "sheet" ? previewText(item) : undefined
  const { busy: downloading, download } = useDownload({ source, title: artifactFileName(item), failed: (message) => toast.error(message) })
  const read = async (limit: number, tooLarge: string) => {
    const { blob, truncated } = await boundedBlob(await mediaRequest(sourceUrl(source, worktree(), node)), limit)
    if (truncated) throw new Error(tooLarge)
    return blob
  }
  const run = (action: () => Promise<unknown>) => () => {
    setBusy(true)
    action()
      .catch((error: unknown) => toast.error(error instanceof NotDrawn ? notDrawn(error.message) : mediaError(error)))
      .finally(() => setBusy(false))
  }
  const attach = async (): Promise<Made> => {
    if (shownCells) return { attachments: [{ ...textAttachment(shownCells), name: artifactFileName(item) }] }
    const limit = capabilities.attach === "image" ? MAX_IMAGE_BYTES : MAX_TEXT_BYTES
    const { blob, omitted } =
      item.kind === "drawing"
        ? await attachedPicture(item, { tree: worktree(), node, session: sessionId ?? undefined }, limit)
        : { blob: await read(limit + 1, TOO_LARGE_TO_ATTACH), omitted: [] }
    const name = item.kind === "drawing" ? `${artifactFileName(item)}${PICTURE_EXTENSION}` : artifactFileName(item, blob.type)
    let attachment: Attachment
    if (capabilities.attach === "image") {
      const refusal = imageRefusal(blob)
      if (refusal) throw new Error(refusal)
      const data = toBase64(new Uint8Array(await blob.arrayBuffer()))
      attachment = { id: randomId(), kind: "image", name, size: blob.size, mimeType: blob.type, data, ...(omitted.length > 0 && { note: pictureNote(omitted) }) }
    } else {
      attachment = { ...textAttachment(await blob.text()), name }
    }
    return { attachments: [attachment] }
  }
  const prepare = () => {
    setBusy(true)
    return attach()
      .catch((error: unknown) => ({ refused: error instanceof NotDrawn ? notDrawn(error.message) : mediaError(error) }))
      .finally(() => setBusy(false))
  }
  return (
    <>
      {capabilities.attach && shownCells !== null && <SendToSession media sendTo={sendTo} build={prepare} disabled={busy} />}
      {children}
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <button className="media-action" aria-label={MORE_ACTIONS} title={MORE_ACTIONS}>
            <EllipsisVerticalIcon className="size-4" />
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          <DropdownMenuItem disabled={downloading} onSelect={download}>
            <DownloadIcon />
            Download
          </DropdownMenuItem>
          {capabilities.save && source.type === "media" && (
            <DropdownMenuItem
              disabled={busy}
              onSelect={run(async () => setSaving({ item, blob: await read(saveBytes(item.kind), tooLargeToSave(item.kind)) }))}
            >
              <FolderInputIcon />
              {SAVE_TO_PROJECT}
            </DropdownMenuItem>
          )}
        </DropdownMenuContent>
      </DropdownMenu>
      {saving && (
        <SaveToDialog
          title={SAVE_TO_PROJECT}
          description={`Pick where a copy of ${saving.item.title} goes. Caudra makes any missing folders.`}
          suggested={artifactFileName(saving.item, saving.blob.type)}
          write={(client, path, hash) => client.writeBytes(path, saving.blob, hash)}
          saved={(target, path) => {
            setSaving(null)
            toast.success(`Saved ${path}`, { action: { label: "Open", onClick: () => openFile(worktreeRefOf(target), path) } })
          }}
          close={() => setSaving(null)}
        />
      )}
    </>
  )
}

/** The most a project copy of media of `kind` may hold, as the workbench writes it. */
function saveBytes(kind: MediaItem["kind"]): number {
  return kind === "drawing" ? DRAWING_LIMITS.bytes : SAVE_BYTES
}

/** Why media of `kind` has no project copy once it is over `saveBytes`. */
export function tooLargeToSave(kind: MediaItem["kind"]): string {
  return `This file is over the ${saveBytes(kind) / MIB} MiB a project copy can hold.`
}
