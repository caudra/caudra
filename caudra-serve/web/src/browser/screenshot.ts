import { z } from "zod"
import {
  MAX_CONTEXT_BYTES,
  contextAttachment,
  type Context,
  type ContextAttachment,
  type ImageAttachment
} from "@/composer/draft"
import { randomId } from "@/lib/random-id"
import { clip, clipBytes, oneLine } from "@/lib/clip"
import {
  MAX_FIELD_CHARS,
  MAX_GRAB_LABEL_CHARS,
  MAX_NAME_CHARS,
  MAX_URL_CHARS,
  frameworkSchema,
  grabLines,
  grabPayloadSchema,
  sourceText
} from "./grab"
import type { ScreenshotMessage, ShotArea } from "@/browser/schema"

export const SHOT_FAILED = "The screenshot failed. Try again."
export const SHOT_WITHOUT_ELEMENTS =
  "The page did not list its elements, so only the image was added."
/** As many elements as the page's grab script lists: `MAX_ELEMENTS` in `caudra-browser/assets/grab.js`. */
const MAX_ELEMENTS = 20
const MAX_TEXT_CHARS = 120
const AREA_NAMES: Record<ShotArea["kind"], string> = {
  visible: "visible page",
  full: "full page",
  region: "selected area"
}

const rectSchema = z.object({ x: z.number(), y: z.number(), width: z.number(), height: z.number() })
const elementSchema = z.object({
  tag: z.string(),
  selector: z.string(),
  role: z.string().nullable(),
  text: z.string(),
  rect: rectSchema,
  framework: frameworkSchema.nullish(),
  source: z
    .object({ file: z.string(), line: z.number().nullish(), column: z.number().nullish() })
    .nullish()
})
const shotContextSchema = z.object({
  match: grabPayloadSchema.nullable(),
  elements: z.array(elementSchema),
  truncated: z.boolean()
})
export type ShotContext = z.input<typeof shotContextSchema>
type Shot = NonNullable<ScreenshotMessage["shot"]>

function hostOf(url: string) {
  try {
    return oneLine(new URL(url).host, MAX_NAME_CHARS) || "page"
  } catch {
    return "page"
  }
}

/** How many bytes base64 `data` decodes to. */
export function base64Bytes(data: string) {
  return Math.floor((data.length * 3) / 4) - (data.match(/=*$/)?.[0].length ?? 0)
}

/** What the model learns of the elements in a screenshot. Everything in `context` comes from
 * the page, so each field is flattened and clipped. */
export function shotContext(
  context: ShotContext,
  shot: Shot,
  area: ShotArea,
  url: string,
  title: string
): Context {
  const pixels = (css: number) => Math.round(css * shot.scale)
  const [x, y, width, height] = shot.clip
  const elements = context.elements.slice(0, MAX_ELEMENTS).map((element) => {
    const { rect } = element
    const text = oneLine(element.text, MAX_TEXT_CHARS)
    return [
      `- <${oneLine(element.tag, MAX_NAME_CHARS)}>`,
      element.framework?.component && oneLine(element.framework.component, MAX_NAME_CHARS),
      oneLine(element.selector, MAX_FIELD_CHARS),
      element.role && `role ${oneLine(element.role, MAX_NAME_CHARS)}`,
      text && `"${text}"`,
      `${pixels(rect.width)}×${pixels(rect.height)} at (${pixels(rect.x)}, ${pixels(rect.y)})`,
      element.source && `source ${sourceText(element.source)}`
    ]
      .filter(Boolean)
      .join(" ")
  })
  const lines = [
    `Screenshot of a page in the built-in browser: ${oneLine(title, MAX_FIELD_CHARS)} ${oneLine(url, MAX_URL_CHARS)}`,
    `Area: ${AREA_NAMES[area.kind]}, ${Math.round(width)}×${Math.round(height)} CSS px at (${Math.round(x)}, ${Math.round(y)}) of the page`,
    `Image: ${shot.width}×${shot.height} px, ${shot.scale} image px per CSS px. Positions below are image pixels from its top left.`,
    ...(context.match
      ? [
          "The selected area matches this element, with its position in viewport CSS pixels:",
          ...grabLines(context.match)
        ]
      : []),
    ...(elements.length ? ["Elements in the screenshot:", ...elements] : []),
    context.truncated && "The area holds more elements than listed."
  ]
  return {
    label: clip(`Screenshot elements: ${hostOf(url)}`, MAX_GRAB_LABEL_CHARS),
    text: clipBytes(lines.filter(Boolean).join("\n"), MAX_CONTEXT_BYTES),
    source: { kind: "browser", uri: oneLine(url, MAX_URL_CHARS) }
  }
}

/** A screenshot for the user to mark before adding it: the image, which keeps its elements in
 * image pixels, and the chip that describes them. */
export type ReceivedShot = {
  image: ImageAttachment
  context: ContextAttachment | null
  added: string
  warning: string | null
}

/** The page `url` titled `title` was shown when the screenshot was taken. */
export function receiveScreenshot(
  message: ScreenshotMessage,
  url: string,
  title: string
): ReceivedShot | { error: string } {
  const { shot, area } = message
  if (message.error || !shot) return { error: message.error ?? SHOT_FAILED }
  const name = `Screenshot of ${hostOf(url)}, ${AREA_NAMES[area.kind]}`
  const parsed = shotContextSchema.safeParse(message.context)
  const pixels = (css: number) => css * shot.scale
  const image: ImageAttachment = {
    id: randomId(),
    kind: "image",
    name,
    size: base64Bytes(shot.data),
    mimeType: shot.mime,
    data: shot.data,
    elements: (parsed.data?.elements ?? []).slice(0, MAX_ELEMENTS).map(({ tag, selector, text, rect }) => ({
      tag,
      selector,
      text,
      box: { x: pixels(rect.x), y: pixels(rect.y), width: pixels(rect.width), height: pixels(rect.height) }
    }))
  }
  const context =
    parsed.success && (parsed.data.match || parsed.data.elements.length)
      ? contextAttachment(shotContext(parsed.data, shot, area, url, title))
      : null
  return {
    image,
    context,
    added: context ? `${name} with its elements` : name,
    warning: parsed.success ? null : SHOT_WITHOUT_ELEMENTS
  }
}
