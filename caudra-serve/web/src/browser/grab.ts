import { z } from "zod"
import { MAX_CONTEXT_BYTES, type Context } from "@/composer/draft"

export const GRAB_UNREADABLE = "Could not read the element the page returned. Try another element."
export const MAX_GRAB_LABEL_CHARS = 60
export const MAX_NAME_CHARS = 40
export const MAX_FIELD_CHARS = 200
const MAX_STYLES_CHARS = 600
const MAX_HTML_CHARS = 2000
export const MAX_URL_CHARS = 2048
const MIN_FENCE = 3
const ELLIPSIS = "…"
const NO_BORDER = /^0px none\b/
const UNPRINTABLE = /[\s\p{Cc}\p{Cf}]+/gu
const BOX_STYLES = new Set(["width", "height"])
const DEFAULT_STYLES: Record<string, string> = {
  display: "inline",
  position: "static",
  margin: "0px",
  padding: "0px",
  color: "rgb(0, 0, 0)",
  "background-color": "rgba(0, 0, 0, 0)",
  "font-size": "16px",
  "font-weight": "400",
  "line-height": "normal",
  "border-radius": "0px",
  gap: "normal",
  "flex-direction": "row",
  "justify-content": "normal",
  "align-items": "normal",
  "z-index": "auto",
  opacity: "1"
}

export const grabPayloadSchema = z.object({
  url: z.string(),
  tag: z.string(),
  selector: z.string(),
  text: z.string(),
  html: z.string(),
  styles: z.record(z.string(), z.string()),
  rect: z.object({ x: z.number(), y: z.number(), width: z.number(), height: z.number() }),
  react: z
    .object({
      component: z.string().nullable(),
      stack: z.array(z.string()),
      source: z
        .object({ file: z.string(), line: z.number().nullish(), column: z.number().nullish() })
        .nullable()
    })
    .nullable()
})
export type GrabPayload = z.input<typeof grabPayloadSchema>

const encoder = new TextEncoder()
const decoder = new TextDecoder()

export function clip(text: string, max: number) {
  return text.length > max
    ? text.slice(0, max - 1).replace(/[\uD800-\uDBFF]$/, "") + ELLIPSIS
    : text
}

export function oneLine(text: string, max: number) {
  return clip(text.replace(UNPRINTABLE, " ").trim(), max)
}

export function clipBytes(text: string, max: number) {
  const bytes = encoder.encode(text)
  if (bytes.length <= max) return text
  const kept = bytes.subarray(0, max - encoder.encode(ELLIPSIS).length)
  return decoder.decode(kept).replace(/\uFFFD$/, "") + ELLIPSIS
}

function fence(code: string) {
  const longest = Math.max(0, ...Array.from(code.matchAll(/`+/g), (run) => run[0].length))
  return "`".repeat(Math.max(MIN_FENCE, longest + 1))
}

function changedStyles(styles: Record<string, string>) {
  return Object.entries(styles)
    .filter(
      ([key, value]) =>
        value &&
        !BOX_STYLES.has(key) &&
        DEFAULT_STYLES[key] !== value &&
        !(key === "border" && NO_BORDER.test(value))
    )
    .map(([key, value]) => `${oneLine(key, MAX_NAME_CHARS)}: ${oneLine(value, MAX_FIELD_CHARS)}`)
    .join("; ")
}

type Source = { file: string; line?: number | null; column?: number | null }

export function sourceText({ file, line, column }: Source) {
  return `${oneLine(file, MAX_FIELD_CHARS)}${line ? `:${line}` : ""}${line && column ? `:${column}` : ""}`
}

/** What the model learns of a grabbed element. Every field comes from the page, so each one is
 * flattened and clipped. */
export function grabLines(payload: GrabPayload): string[] {
  const { tag, rect, react } = payload
  const element = `<${oneLine(tag, MAX_NAME_CHARS)}>`
  const text = oneLine(payload.text, MAX_FIELD_CHARS)
  const styles = changedStyles(payload.styles)
  const html = clip(payload.html, MAX_HTML_CHARS)
  const htmlFence = fence(html)
  const lines = [
    `Selector: ${oneLine(payload.selector, MAX_FIELD_CHARS)}`,
    `Element: ${element}, ${Math.round(rect.width)}×${Math.round(rect.height)} px at (${Math.round(rect.x)}, ${Math.round(rect.y)})`,
    text && `Text: ${text}`,
    react?.stack.length &&
      `React: ${react.stack.map((name) => oneLine(name, MAX_NAME_CHARS)).join(" inside ")}`,
    react?.source && `Source: ${sourceText(react.source)}`,
    styles && `Styles: ${clip(styles, MAX_STYLES_CHARS)}`,
    `HTML:\n${htmlFence}html\n${html}\n${htmlFence}`
  ]
  return lines.filter((line): line is string => !!line)
}

export function grabContext(payload: GrabPayload): Context {
  const { tag, react } = payload
  const name = react?.component ? oneLine(react.component, MAX_NAME_CHARS) : `<${oneLine(tag, MAX_NAME_CHARS)}>`
  return {
    label: clip(`${name} ${oneLine(payload.selector, MAX_FIELD_CHARS)}`, MAX_GRAB_LABEL_CHARS),
    text: clipBytes(["Element picked in the built-in browser", ...grabLines(payload)].join("\n"), MAX_CONTEXT_BYTES),
    source: { kind: "browser", uri: oneLine(payload.url, MAX_URL_CHARS) }
  }
}

/** Text the user selected in the page, which comes from the page too. */
export function selectionContext(text: string, url: string): Context {
  return {
    label: clip(`Selection: ${oneLine(text, MAX_GRAB_LABEL_CHARS)}`, MAX_GRAB_LABEL_CHARS),
    text: clipBytes(`Text selected in the built-in browser:\n${text}`, MAX_CONTEXT_BYTES),
    source: { kind: "browser", uri: oneLine(url, MAX_URL_CHARS) }
  }
}

export type GrabOutcome = { added: string } | { error: string } | null

/** Null when the composer refused the chip, since it already said why. */
export function receiveGrab(
  payload: unknown,
  error: string | null,
  add: (context: Context) => boolean
): GrabOutcome {
  if (error) return { error }
  const parsed = grabPayloadSchema.safeParse(payload)
  if (!parsed.success) return { error: GRAB_UNREADABLE }
  const context = grabContext(parsed.data)
  return add(context) ? { added: context.label } : null
}
