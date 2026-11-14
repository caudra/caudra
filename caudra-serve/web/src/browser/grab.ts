import { z } from "zod"
import { MAX_CONTEXT_BYTES, type Context } from "@/composer/draft"
import { clip, clipBytes, oneLine } from "@/lib/clip"

export const GRAB_UNREADABLE = "Could not read the element the page returned. Try another element."
export const MAX_GRAB_LABEL_CHARS = 60
export const MAX_NAME_CHARS = 40
export const MAX_FIELD_CHARS = 200
const MAX_STYLES_CHARS = 600
const MAX_HTML_CHARS = 2000
export const MAX_URL_CHARS = 2048
const MIN_FENCE = 3
const NO_BORDER = /^0px none\b/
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

/** As many of each as the server lists: `MAX_CREATION_FRAMES`, `MAX_LISTENERS` and `MAX_RULES`
 * in `caudra-browser/src/origin/mod.rs`, and `MAX_STACK` in `caudra-browser/assets/grab.js`. */
const MAX_CREATED = 3
const MAX_LISTENERS = 5
const MAX_RULES = 5
const MAX_STACK = 8
/** Seven lines: `SNIPPET_RADIUS` in `caudra-browser/src/origin/map.rs` on each side of the focus. */
const MAX_SNIPPET_LINES = 7
/** `MAX_SNIPPET_LINE_CHARS` in `caudra-browser/src/origin/map.rs`, and an ellipsis at each end. */
const MAX_SNIPPET_LINE_CHARS = 202
const LINE_BREAKS = /[\r\n\u2028\u2029]/g
const FRAMEWORK_NAMES: Record<string, string> = {
  react: "React",
  vue: "Vue",
  svelte: "Svelte",
  angular: "Angular",
  astro: "Astro",
  attribute: "source attribute"
}
const LANGUAGES: Record<string, string> = {
  ts: "ts",
  mts: "ts",
  cts: "ts",
  tsx: "tsx",
  js: "js",
  mjs: "js",
  cjs: "js",
  jsx: "jsx",
  vue: "vue",
  svelte: "svelte",
  astro: "astro",
  css: "css",
  scss: "scss",
  sass: "sass",
  less: "less",
  html: "html",
  htm: "html"
}
const HTML_LANGUAGE = "html"

const locationSchema = z.object({
  file: z.string(),
  line: z.number().nullish(),
  column: z.number().nullish(),
  function: z.string().nullish()
})
export const frameworkSchema = z.object({
  name: z.string(),
  component: z.string().nullish(),
  stack: z.array(z.string()).nullish(),
  file: z.string().nullish()
})
const originsSchema = z.object({
  primary: locationSchema.nullish(),
  created: z.array(locationSchema).nullish(),
  listeners: z.array(z.object({ event: z.string(), at: locationSchema })).nullish(),
  rules: z.array(z.object({ selector: z.string(), at: locationSchema })).nullish(),
  document: locationSchema.nullish(),
  snippet: z
    .object({ file: z.string(), start: z.number(), focus: z.number(), lines: z.array(z.string()) })
    .nullish()
})
export const grabPayloadSchema = z.object({
  url: z.string(),
  tag: z.string(),
  selector: z.string(),
  text: z.string(),
  html: z.string(),
  styles: z.record(z.string(), z.string()),
  rect: z.object({ x: z.number(), y: z.number(), width: z.number(), height: z.number() }),
  framework: frameworkSchema.nullish(),
  origins: originsSchema.nullish()
})
export type GrabPayload = z.input<typeof grabPayloadSchema>
type Location = z.input<typeof locationSchema>
type Framework = z.input<typeof frameworkSchema>
type Origins = z.input<typeof originsSchema>
type Snippet = NonNullable<Origins["snippet"]>

function fence(code: string) {
  const longest = Math.max(0, ...Array.from(code.matchAll(/`+/g), (run) => run[0].length))
  return "`".repeat(Math.max(MIN_FENCE, longest + 1))
}

export function frameworkName(name: string) {
  return FRAMEWORK_NAMES[name] ?? oneLine(name, MAX_NAME_CHARS)
}

function componentLine(framework: Framework) {
  const stack = (framework.stack ?? []).slice(0, MAX_STACK).map((name) => oneLine(name, MAX_NAME_CHARS))
  if (!stack.length) return null
  const file = framework.file ? `, ${oneLine(framework.file, MAX_FIELD_CHARS)}` : ""
  return `Component: ${stack.join(" inside ")} (${frameworkName(framework.name)}${file})`
}

function locationText(at: Location) {
  const fn = at.function ? ` in ${oneLine(at.function, MAX_NAME_CHARS)}` : ""
  return `${sourceText(at)}${fn}`
}

function sameLocation(a: Location, b: Location) {
  return a.file === b.file && a.line === b.line && a.column === b.column
}

function languageOf(file: string, origins: Origins) {
  const extension = file.split(/[?#]/)[0].split(".").pop()?.toLowerCase() ?? ""
  if (LANGUAGES[extension]) return LANGUAGES[extension]
  return origins.document?.file === file ? HTML_LANGUAGE : ""
}

function snippetLines(snippet: Snippet, origins: Origins) {
  const lines = snippet.lines.slice(0, MAX_SNIPPET_LINES)
  const width = String(snippet.start + lines.length - 1).length
  const code = lines
    .map((line, index) => {
      const number = snippet.start + index
      const marker = number === snippet.focus ? ">" : " "
      return `${marker} ${String(number).padStart(width)} | ${clip(line.replace(LINE_BREAKS, " "), MAX_SNIPPET_LINE_CHARS)}`
    })
    .join("\n")
  const codeFence = fence(code)
  const last = snippet.start + lines.length - 1
  return `Source lines ${oneLine(snippet.file, MAX_FIELD_CHARS)}:${snippet.start}-${last}:\n${codeFence}${languageOf(snippet.file, origins)}\n${code}\n${codeFence}`
}

/** Where the element comes from in the page's source, as the server read it. */
function originLines(origins: Origins) {
  const { primary, document } = origins
  const created = (origins.created ?? []).slice(0, MAX_CREATED)
  const listeners = (origins.listeners ?? []).slice(0, MAX_LISTENERS)
  const rules = (origins.rules ?? []).slice(0, MAX_RULES)
  return [
    primary && `Source: ${locationText(primary)}`,
    created.length > 0 && `Created at: ${created.map(locationText).join(" ← ")}`,
    listeners.length > 0 &&
      `Listeners: ${listeners.map(({ event, at }) => `${oneLine(event, MAX_NAME_CHARS)} → ${locationText(at)}`).join("; ")}`,
    rules.length > 0 &&
      `CSS rules: ${rules.map(({ selector, at }) => `${oneLine(selector, MAX_FIELD_CHARS)} → ${sourceText(at)}`).join("; ")}`,
    document && !(primary && sameLocation(primary, document)) && `Document: ${sourceText(document)}`
  ]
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
  const { tag, rect, framework, origins } = payload
  const element = `<${oneLine(tag, MAX_NAME_CHARS)}>`
  const text = oneLine(payload.text, MAX_FIELD_CHARS)
  const styles = changedStyles(payload.styles)
  const html = clip(payload.html, MAX_HTML_CHARS)
  const htmlFence = fence(html)
  const lines = [
    `Selector: ${oneLine(payload.selector, MAX_FIELD_CHARS)}`,
    `Element: ${element}, ${Math.round(rect.width)}×${Math.round(rect.height)} px at (${Math.round(rect.x)}, ${Math.round(rect.y)})`,
    text && `Text: ${text}`,
    framework && componentLine(framework),
    ...(origins ? originLines(origins) : []),
    styles && `Styles: ${clip(styles, MAX_STYLES_CHARS)}`,
    origins?.snippet && snippetLines(origins.snippet, origins),
    `HTML:\n${htmlFence}html\n${html}\n${htmlFence}`
  ]
  return lines.filter((line): line is string => !!line)
}

/** The file name and line of `at`, short enough for a chip label. */
function shortSource(at: Location) {
  const name = at.file.split(/[\\/]/).filter(Boolean).pop() ?? at.file
  return oneLine(`${name}${at.line ? `:${at.line}` : ""}`, MAX_NAME_CHARS)
}

export function grabContext(payload: GrabPayload): Context {
  const { tag, framework, origins } = payload
  const name = framework?.component
    ? oneLine(framework.component, MAX_NAME_CHARS)
    : origins?.primary
      ? shortSource(origins.primary)
      : `<${oneLine(tag, MAX_NAME_CHARS)}>`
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
