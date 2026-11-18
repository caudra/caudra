import { FileTextIcon, GlobeIcon, LinkIcon, PencilIcon, TextQuoteIcon, XIcon } from "lucide-react"
import { useEffect, useRef } from "react"

import { WITH_MARKS, type Attachment, type ImageAttachment } from "@/composer/draft"
import { Button } from "#web/components/ui/button"

const THUMBNAIL_SIZE = 40
const QUOTE_PREVIEW_CHARS = 120

function Thumbnail({ attachment }: { attachment: ImageAttachment }) {
  const canvas = useRef<HTMLCanvasElement>(null)
  useEffect(() => {
    let cancelled = false
    const bytes = Uint8Array.from(atob(attachment.data), (char) => char.charCodeAt(0))
    void createImageBitmap(new Blob([bytes], { type: attachment.mimeType }))
      .then((bitmap) => {
        if (!cancelled) {
          const scale = Math.min(THUMBNAIL_SIZE / bitmap.width, THUMBNAIL_SIZE / bitmap.height)
          const width = bitmap.width * scale
          const height = bitmap.height * scale
          canvas.current
            ?.getContext("2d")
            ?.drawImage(bitmap, (THUMBNAIL_SIZE - width) / 2, (THUMBNAIL_SIZE - height) / 2, width, height)
        }
        bitmap.close()
      })
      .catch(() => undefined)
    return () => {
      cancelled = true
    }
  }, [attachment])
  return (
    <canvas
      ref={canvas}
      width={THUMBNAIL_SIZE}
      height={THUMBNAIL_SIZE}
      role="img"
      aria-label={attachment.name}
      className="shrink-0 rounded bg-muted"
    />
  )
}

export function Attachments({
  attachments,
  remove,
  annotate
}: {
  attachments: Attachment[]
  remove: (id: string) => void
  annotate: (image: ImageAttachment) => void
}) {
  if (!attachments.length) return null
  return (
    <ul
      className="flex max-h-32 flex-wrap gap-2 overflow-y-auto overscroll-contain px-2 pt-2"
      aria-label="Attachments"
    >
      {attachments.map((attachment) => (
        <li
          key={attachment.id}
          className="flex max-w-full items-center gap-2 rounded-lg border pl-1"
          data-testid={attachment.kind === "context" ? "context-chip" : "attachment-chip"}
          title={attachment.kind === "context" ? attachment.text.slice(0, QUOTE_PREVIEW_CHARS * 4) : undefined}
        >
          {attachment.kind === "image" ? (
            <Thumbnail attachment={attachment} />
          ) : attachment.kind === "context" ? (
            attachment.source?.kind === "browser" ? (
              <GlobeIcon className="m-2 size-5 shrink-0 text-muted-foreground" />
            ) : (
              <TextQuoteIcon className="m-2 size-5 shrink-0 text-muted-foreground" />
            )
          ) : attachment.kind === "resource" && attachment.block.type === "resource_link" ? (
            <LinkIcon className="m-2 size-5 shrink-0 text-muted-foreground" />
          ) : (
            <FileTextIcon className="m-2 size-5 shrink-0 text-muted-foreground" />
          )}
          <span className="min-w-0">
            <span className="block max-w-36 truncate text-xs">{attachment.name}</span>
            {attachment.kind === "context" ? (
              <span className="block max-w-48 truncate text-xs text-muted-foreground">
                {attachment.source?.kind === "browser"
                  ? attachment.source.uri
                  : attachment.text.slice(0, QUOTE_PREVIEW_CHARS)}
              </span>
            ) : (
              <span className="text-xs text-muted-foreground">
                {attachment.kind === "resource" && attachment.block.type === "resource_link"
                  ? "File mention"
                  : `${Math.max(1, Math.round(attachment.size / 1024))} KiB`}
                {attachment.kind === "image" && attachment.marks?.list.length ? WITH_MARKS : ""}
              </span>
            )}
          </span>
          {attachment.kind === "image" && (
            <Button
              type="button"
              size="icon"
              variant="ghost"
              className="size-11 shrink-0"
              aria-label={`Annotate ${attachment.name}`}
              onClick={() => annotate(attachment)}
            >
              <PencilIcon />
            </Button>
          )}
          <Button
            type="button"
            size="icon"
            variant="ghost"
            className="size-11 shrink-0"
            aria-label={`Remove ${attachment.name}`}
            data-keeps-keyboard
            onClick={() => remove(attachment.id)}
          >
            <XIcon />
          </Button>
        </li>
      ))}
    </ul>
  )
}
