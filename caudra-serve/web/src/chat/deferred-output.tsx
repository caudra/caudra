import { useContext, useEffect, useRef, useState } from "react"

import {
  type DeferredOutput,
  toolOutputSchema,
  toolPreviewSchema,
  structuredEventSchema
} from "@/acp/structured"
import { StructuredOutput } from "@/chat/cards"
import { ServicesContext } from "@/chat/transcript"
import { Button } from "@/components/ui/button"
import { BoundedText } from "@/chat/tool-card"

const MAX_OUTPUT_BYTES = 32 * 1024 * 1024

export function DeferredBody({ id, deferred }: { id: string; deferred: DeferredOutput }) {
  const { outputPage } = useContext(ServicesContext)
  const parts = useRef<string[]>([])
  const busy = useRef(false)
  const alive = useRef(true)
  const [offset, setOffset] = useState<number | null>(0)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [value, setValue] = useState<unknown>(null)
  const load = async () => {
    if (!outputPage || offset === null || busy.current || deferred.bytes > MAX_OUTPUT_BYTES) return
    busy.current = true
    setLoading(true)
    setError(null)
    try {
      const page = await outputPage(id, deferred.handle, offset)
      if (!alive.current) return
      if (
        page.handle !== deferred.handle ||
        page.bytes !== deferred.bytes ||
        page.offset !== offset ||
        (page.nextOffset !== null &&
          (page.nextOffset <= offset || page.nextOffset > deferred.bytes))
      )
        throw new Error("The output changed. Close and reopen this card.")
      if (new TextEncoder().encode(page.text).length !== (page.nextOffset ?? page.bytes) - offset)
        throw new Error("The output page is incomplete. Retry loading it.")
      const received = [...parts.current, page.text]
      if (page.nextOffset === null) {
        setValue(JSON.parse(received.join("")))
        parts.current = []
      } else parts.current = received
      setOffset(page.nextOffset)
    } catch (error) {
      if (alive.current)
        setError(error instanceof Error ? error.message : "Could not load this output.")
    } finally {
      busy.current = false
      if (alive.current) setLoading(false)
    }
  }
  useEffect(() => {
    alive.current = true
    void load()
    return () => {
      alive.current = false
    }
  }, [])
  const parsed = toolOutputSchema.safeParse(value)
  const preview = toolPreviewSchema.safeParse(value)
  const event = structuredEventSchema.safeParse(value)
  return (
    <div className="flex flex-col gap-2 text-xs" data-testid="deferred-output">
      {parsed.success ? (
        <StructuredOutput output={parsed.data} />
      ) : preview.success ? (
        <BoundedText
          text={preview.data.body ?? preview.data.preview ?? "Preview loaded."}
          className="max-h-96 overflow-auto whitespace-pre-wrap"
        />
      ) : event.success ? (
        <BoundedText
          text={JSON.stringify(event.data, null, 2)}
          className="max-h-96 overflow-auto whitespace-pre-wrap"
        />
      ) : (
        offset === null && <p>This output format is not supported by this browser.</p>
      )}
      {offset !== null && (
        <p>
          {offset.toLocaleString()} / {deferred.bytes.toLocaleString()} bytes loaded. The card
          appears when the complete output arrives.
        </p>
      )}
      {deferred.bytes > MAX_OUTPUT_BYTES ? (
        <p>
          This output exceeds the browser's 32 MiB limit. Read it with tool_output in the session.
        </p>
      ) : (
        offset !== null && (
          <Button
            size="sm"
            variant="outline"
            disabled={loading || !outputPage}
            onClick={() => void load()}
          >
            {loading ? "Loading…" : error ? "Retry loading" : "Load next page"}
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
