import { FileLink } from "#web/chat/file-link"
import type { BodyProps, OutputOf } from "#web/chat/tools/bodies/kit"
import { captionLine, savedImageNote } from "#web/media/caption"
import { useMedia } from "#web/media/context"
import { outputMedia, type MediaItem } from "@/media/model"
import { MediaRow } from "#web/media/row"

/** The path the call that made an image named, as `view_image` takes it. */
function inputPath(input: unknown): string | undefined {
  if (typeof input !== "object" || input === null || !("path" in input)) return undefined
  return typeof input.path === "string" ? input.path : undefined
}

/** An image's name, size and note on one muted line that opens the viewer,
 * its full path and the tool's own text on hover, and `note` on a quiet line
 * under it; else `text` as the tool wrote it. */
function ImageFigcaption({
  item,
  text,
  path,
  note
}: {
  item: MediaItem
  text: string
  path?: string
  note?: string | null
}) {
  const media = useMedia()
  const caption = captionLine({ text, stored: item.source?.type === "media" ? item.source : undefined, path })
  if (!caption) return text ? <figcaption>{text}</figcaption> : null
  const title = [...new Set([caption.path, text.trim()])].filter((part) => part).join("\n") || undefined
  return (
    <figcaption className="tool-caption">
      {media ? (
        <button type="button" className="text-left hover:underline" title={title} onClick={() => media.open(item)}>
          {caption.line}
        </button>
      ) : (
        <span title={title}>{caption.line}</span>
      )}
      {note && <span className="block font-normal">{note}</span>}
    </figcaption>
  )
}

export function ImageBody({ value, input }: BodyProps<OutputOf<"Image">>) {
  const item = outputMedia({ Image: value })[0]
  return (
    <figure>
      <MediaRow item={item} />
      <ImageFigcaption item={item} text={value.text} path={inputPath(input)} />
    </figure>
  )
}

export function SavedImageBody({ value }: BodyProps<OutputOf<"SavedImage">>) {
  const item = outputMedia({ SavedImage: value })[0]
  return (
    <>
      <figure>
        <MediaRow item={item} />
        <ImageFigcaption item={item} text={value.text} path={value.path} note={savedImageNote(value.text)} />
      </figure>
      <FileLink path={value.path} />
      {value.generated && <p>Generated with {value.generated.model}</p>}
    </>
  )
}

export function HtmlBody({ value }: BodyProps<OutputOf<"HtmlRender">>) {
  return <MediaRow item={outputMedia({ HtmlRender: value })[0]} />
}
