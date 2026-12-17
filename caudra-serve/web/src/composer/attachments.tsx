import { FileTextIcon, GlobeIcon, ImageIcon, LinkIcon, PencilIcon, TextQuoteIcon, XIcon, type LucideIcon } from "lucide-react"
import { useEffect, useRef } from "react"

import { WITH_MARKS, type Attachment, type ImageAttachment } from "@/composer/draft"
import { inspectLabel, tokensLabel } from "@/composer/inspect"
import { useAttachmentTokens } from "@/headless/use-attachment-tokens"
import { Button } from "#web/components/ui/button"

const THUMBNAIL_SIZE = 40
const QUOTE_PREVIEW_CHARS = 120
const TOKENS_SEPARATOR = "·"
export const KEPT_IN_TAB = "Attachments stay in this tab until sent."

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

/** The icon a chip and its inspector show for `attachment`. */
export function attachmentIcon(attachment: Attachment): LucideIcon {
  if (attachment.kind === "image") return ImageIcon
  if (attachment.kind === "context") return attachment.source?.kind === "browser" ? GlobeIcon : TextQuoteIcon
  return attachment.kind === "resource" && attachment.block.type === "resource_link" ? LinkIcon : FileTextIcon
}

function ChipLabel({ sessionId, attachment }: { sessionId: string; attachment: Attachment }) {
  const tokens = useAttachmentTokens(sessionId, attachment)
  const detail =
    attachment.kind === "context"
      ? attachment.source?.kind === "browser"
        ? attachment.source.uri
        : attachment.text.slice(0, QUOTE_PREVIEW_CHARS)
      : attachment.kind === "resource" && attachment.block.type === "resource_link"
        ? "File mention"
        : `${Math.max(1, Math.round(attachment.size / 1024))} KiB${attachment.kind === "image" && attachment.marks?.list.length ? WITH_MARKS : ""}`
  return (
    <span className="min-w-0">
      <span className="block max-w-36 truncate text-xs">{attachment.name}</span>
      <span className="flex max-w-48 gap-1 text-xs text-muted-foreground">
        <span className="truncate">{detail}</span>
        {tokens !== null && (
          <span className="shrink-0" data-testid="attachment-tokens">
            {TOKENS_SEPARATOR} {tokensLabel(tokens)}
          </span>
        )}
      </span>
    </span>
  )
}

export function Attachments({
  sessionId,
  attachments,
  remove,
  annotate,
  inspect
}: {
  sessionId: string
  attachments: Attachment[]
  remove: (id: string) => void
  annotate: (image: ImageAttachment) => void
  inspect: (attachment: Attachment) => void
}) {
  if (!attachments.length) return null
  return (
    <div className="flex max-h-32 flex-wrap items-center gap-2 overflow-y-auto overscroll-contain px-2 pt-2">
      <ul className="flex min-w-0 flex-wrap gap-2" aria-label="Attachments">
        {attachments.map((attachment) => {
          const Icon = attachmentIcon(attachment)
          return (
            <li
              key={attachment.id}
              className="flex max-w-full items-center gap-1 rounded-lg border"
              data-testid={attachment.kind === "context" ? "context-chip" : "attachment-chip"}
              title={attachment.kind === "context" ? attachment.text.slice(0, QUOTE_PREVIEW_CHARS) : attachment.kind === "image" ? attachment.note : undefined}
            >
              {attachment.kind === "image" ? (
                <span className="flex min-w-0 items-center gap-2 pl-1">
                  <Thumbnail attachment={attachment} />
                  <ChipLabel sessionId={sessionId} attachment={attachment} />
                </span>
              ) : (
                <button
                  type="button"
                  className="flex min-w-0 cursor-pointer items-center gap-2 self-stretch rounded-l-lg pe-1 text-start transition-colors outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset active:bg-accent motion-reduce:transition-none"
                  aria-label={inspectLabel(attachment)}
                  onClick={() => inspect(attachment)}
                >
                  <Icon aria-hidden className="m-2 me-0 size-5 shrink-0 text-muted-foreground" />
                  <ChipLabel sessionId={sessionId} attachment={attachment} />
                </button>
              )}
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
          )
        })}
      </ul>
      {attachments.some((item) => item.kind !== "context") && <p className="text-xs text-muted-foreground">{KEPT_IN_TAB}</p>}
    </div>
  )
}
