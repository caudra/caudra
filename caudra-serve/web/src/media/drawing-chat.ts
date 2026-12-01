import { byteLength, imageRefusal, MAX_IMAGE_BYTES, textAttachment, type Attachment } from "@/composer/draft"
import { openDrawing } from "@/drawing/scene"
import { drawingBlock, selectionBlock, selectionFile } from "@/drawing/selection"
import { toBase64 } from "@/lib/base64"
import { randomId } from "@/lib/random-id"
import { fittedPicture, NotDrawn, slideCamera } from "./drawing-render"
import type { Slide } from "@/drawing/slides"
import { NOTHING_SELECTED, pictureNote, selectionName, slideName } from "./drawing-words"

const PICTURE_EXTENSION = ".png"

/** What a prompt takes about the drawing file `path`, titled `title`, as `file` holds it: a picture of
 * the whole drawing, or of the elements `ids` name, and a block that names the file for the drawing
 * module, and each element by id for a selection. With `slide`, the ids are what the slide shows, and
 * the picture is the slide, titled `slide.title`. Throws `NotDrawn` when the picture does not draw. */
export async function drawingAttachments(
  path: string,
  title: string,
  file: { text: string; hash: string },
  ids: readonly string[] | null,
  slide?: { frame: Slide; title: string }
): Promise<Attachment[]> {
  const selection = ids && selectionFile(file.text, new Set(ids))
  if (ids && !selection) throw new Error(NOTHING_SELECTED)
  const text = selection?.text ?? file.text
  const drawing = openDrawing(text, byteLength(text))
  if ("refused" in drawing) throw new NotDrawn(drawing.refused)
  const framing = slide && { camera: slideCamera(slide.frame), frame: slide.frame.id }
  const { blob, omitted } = await fittedPicture(ids ? `${file.hash}:${JSON.stringify([...ids].sort())}` : file.hash, drawing, MAX_IMAGE_BYTES, framing)
  const refusal = imageRefusal(blob)
  if (refusal) throw new Error(refusal)
  const name = slide ? slideName(title, slide.title) : ids ? selectionName(title) : title
  const picture: Attachment = {
    id: randomId(),
    kind: "image",
    name: `${name}${PICTURE_EXTENSION}`,
    size: blob.size,
    mimeType: blob.type,
    data: toBase64(new Uint8Array(await blob.arrayBuffer())),
    ...(omitted.length > 0 && { note: pictureNote(omitted) }),
  }
  return [picture, { ...textAttachment(selection ? selectionBlock(path, selection.elements) : drawingBlock(path)), name }]
}
