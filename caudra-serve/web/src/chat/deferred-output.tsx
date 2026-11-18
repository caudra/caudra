import { useContext, useEffect, useRef, useState } from "react"

import { type DeferredOutput, type OutputPage, toolOutputSchema, toolPreviewSchema, structuredEventSchema } from "@/acp/structured"
import { BoundedText } from "#web/chat/show-more"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
import { byteSize, Caption, ExitInHeader } from "#web/chat/tools/bodies/kit"
import { OutputBody } from "#web/chat/tools/bodies/output"
import { ServicesContext } from "@/chat/transcript"
import { Button } from "#web/components/ui/button"

const MAX_OUTPUT_BYTES = 32 * 1024 * 1024
/** How much of the first page a preview reads out. */
const PREVIEW_CHARS = 4096
export const LOAD_FULL = "Load full output"
const PREVIEW_OF = "Preview"
/** A JSON string literal, closed or cut off where the page ends. */
const STRING_LITERAL = /"((?:[^"\\]|\\.)*)("?)/g
const PARTIAL_ESCAPE = /\\(?:u[0-9a-fA-F]{0,3})?$/
const KEY_FOLLOWS = /^\s*:/

function decoded(body: string): string {
  try {
    return JSON.parse(`"${body.replace(PARTIAL_ESCAPE, "")}"`) as string
  } catch {
    return body
  }
}

/** The start of a JSON value of which only the first page arrived, as its
 * readers would read it: the text of its string values, the last one perhaps
 * cut short, never parsed whole and never more than `PREVIEW_CHARS` long. */
export function readablePreview(json: string): string {
  let preview = ""
  for (const match of json.matchAll(STRING_LITERAL)) {
    const closed = match[2] === "\""
    if (closed && KEY_FOLLOWS.test(json.slice(match.index + match[0].length))) continue
    const text = decoded(match[1])
    if (text === "") continue
    preview += preview === "" ? text : `\n${text}`
    if (preview.length >= PREVIEW_CHARS) return preview.slice(0, PREVIEW_CHARS)
  }
  return preview
}

/** What a preview says it shows: how many characters, of how large an output. */
export function previewCaption(characters: number, bytes: number): string {
  return `${PREVIEW_OF} · the first ${characters.toLocaleString()} characters of ${byteSize(bytes)}`
}

/** A stored output too large to send with its call: a preview read from its
 * first page, and the whole of it, parsed and drawn by its body, once the
 * reader asks for it. */
export function DeferredBody({ id, deferred }: { id: string; deferred: DeferredOutput }) {
  const { outputPage } = useContext(ServicesContext)
  const pages = useRef<string[]>([])
  const busy = useRef(false)
  const alive = useRef(true)
  const [offset, setOffset] = useState<number | null>(0)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [value, setValue] = useState<unknown>(undefined)
  const [preview, setPreview] = useState<string | null>(null)
  const tooLarge = deferred.bytes > MAX_OUTPUT_BYTES
  const check = (page: OutputPage, start: number) => {
    if (page.handle !== deferred.handle || page.bytes !== deferred.bytes || page.offset !== start || (page.nextOffset !== null && (page.nextOffset <= start || page.nextOffset > deferred.bytes)))
      throw new Error("The output changed. Close and reopen this card.")
    if (new TextEncoder().encode(page.text).length !== (page.nextOffset ?? page.bytes) - start) throw new Error("The output page is incomplete. Retry loading it.")
  }
  const load = async (whole: boolean) => {
    if (!outputPage || offset === null || busy.current || tooLarge) return
    busy.current = true
    setLoading(true)
    setError(null)
    let at: number | null = offset
    try {
      do {
        const page: OutputPage = await outputPage(id, deferred.handle, at)
        if (!alive.current) return
        check(page, at)
        pages.current.push(page.text)
        if (pages.current.length === 1) setPreview(readablePreview(page.text))
        at = page.nextOffset
        setOffset(at)
      } while (whole && at !== null)
      if (at === null) setValue(JSON.parse(pages.current.join("")))
    } catch (error) {
      if (alive.current) setError(error instanceof Error ? error.message : "Could not load this output.")
    } finally {
      busy.current = false
      if (alive.current) setLoading(false)
    }
  }
  useEffect(() => {
    alive.current = true
    void load(false)
    return () => {
      alive.current = false
    }
  }, [])
  const parsed = toolOutputSchema.safeParse(value)
  const previewed = toolPreviewSchema.safeParse(value)
  const event = structuredEventSchema.safeParse(value)
  return (
    <div className="flex flex-col gap-2 text-xs" data-testid="deferred-output">
      {parsed.success ? (
        <ExitInHeader value={false}>
          <OutputBody output={parsed.data} scope={`${id}:${deferred.handle}`} />
        </ExitInHeader>
      ) : previewed.success ? (
        <BoundedText text={previewed.data.body ?? previewed.data.preview ?? "Preview loaded."} className="tool-text" />
      ) : event.success ? (
        <JsonTree value={event.data} />
      ) : value !== undefined ? (
        <p>This output format is not supported by this browser.</p>
      ) : (
        preview !== null && (
          <>
            <Caption>
              {previewCaption(preview.length, deferred.bytes)}
            </Caption>
            <pre className="tool-text" data-testid="deferred-preview">{preview}</pre>
          </>
        )
      )}
      {tooLarge ? (
        <p>This output exceeds the browser's 32 MiB limit. Read it with tool_output in the session.</p>
      ) : (
        offset !== null && (
          <Button size="sm" variant="outline" className="self-start" disabled={loading || !outputPage} onClick={() => void load(true)}>
            {loading ? "Loading…" : error ? "Retry loading" : LOAD_FULL}
          </Button>
        )
      )}
      {error && (
        <p role="alert" className="text-destructive">
          {error}
        </p>
      )}
    </div>
  )
}
