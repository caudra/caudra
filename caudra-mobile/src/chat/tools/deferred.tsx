import { useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react"
import { Text, View } from "react-native"

import { structuredEventSchema, toolOutputSchema, toolPreviewSchema, type DeferredOutput, type ToolOutput, type ToolPreview } from "@/acp/structured"
import { checkPage, LOAD_FULL, MAX_OUTPUT_BYTES, previewCaption, readablePreview } from "@/chat/deferred-output"
import { copyValue } from "@/chat/tools/model"
import { ServicesContext } from "@/chat/transcript"
import { outputMedia } from "@/media/model"
import { MediaList } from "~/chat/media"
import { BodyButton, Caption, ExitInHeader, TextBlock } from "~/chat/tools/kit"
import { OutputView } from "~/chat/tools/output"

const LOADING = "Loading…"
const RETRY = "Retry loading"
const LOAD_FAILED = "Could not load this output."
const PREVIEW_LOADED = "Preview loaded."
const UNSUPPORTED = "This output format is not supported by this app."
const TOO_LARGE = "This output exceeds the app's 32 MiB limit. Read it with tool_output in the session."

/** What a stored output turns out to be once it loads: a call's output, or the preview of one. */
export type Loaded = { output: ToolOutput } | { preview: ToolPreview }

/** A stored output too large to send with its call `id`: a preview read from
 * its first page, and the whole of it, once the reader asks for it, drawn by
 * `show` as the call it belongs to draws it, else by its body, with the media
 * it holds as the row of a call sent whole shows it. The session around it
 * reads the pages. */
export function DeferredBody({ id, deferred, show }: { id: string; deferred: DeferredOutput; show?: (loaded: Loaded) => ReactNode }) {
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
  const load = async (whole: boolean) => {
    if (!outputPage || offset === null || busy.current || tooLarge) return
    busy.current = true
    setLoading(true)
    setError(null)
    let at: number | null = offset
    try {
      do {
        const page = await outputPage(id, deferred.handle, at)
        if (!alive.current) return
        checkPage(page, deferred, at)
        pages.current.push(page.text)
        if (pages.current.length === 1) setPreview(readablePreview(page.text))
        at = page.nextOffset
        setOffset(at)
      } while (whole && at !== null)
      if (at === null) setValue(JSON.parse(pages.current.join("")))
    } catch (failure) {
      if (alive.current) setError(failure instanceof Error ? failure.message : LOAD_FAILED)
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
  const { parsed, previewed, event } = useMemo(
    () => ({ parsed: toolOutputSchema.safeParse(value), previewed: toolPreviewSchema.safeParse(value), event: structuredEventSchema.safeParse(value) }),
    [value]
  )
  return (
    <View testID="deferred-output" className="gap-2">
      {parsed.success ? (
        <ExitInHeader value={false}>
          {show?.({ output: parsed.data }) ?? <OutputView output={parsed.data} depth={0} />}
          <MediaList items={outputMedia(parsed.data).filter((item) => !deferred.renders || !("render" in item))} />
        </ExitInHeader>
      ) : previewed.success ? (
        (show?.({ preview: previewed.data }) ?? <TextBlock text={previewed.data.body ?? previewed.data.preview ?? PREVIEW_LOADED} />)
      ) : event.success ? (
        <TextBlock text={copyValue(event.data)} />
      ) : value !== undefined ? (
        <Text className="text-sm text-muted-foreground">{UNSUPPORTED}</Text>
      ) : (
        preview !== null && (
          <View testID="deferred-preview" className="gap-1">
            <Caption>{previewCaption(preview.length, deferred.bytes)}</Caption>
            <TextBlock text={preview} />
          </View>
        )
      )}
      {tooLarge ? (
        <Text className="text-sm text-muted-foreground">{TOO_LARGE}</Text>
      ) : (
        offset !== null && <BodyButton label={loading ? LOADING : error ? RETRY : LOAD_FULL} disabled={loading || !outputPage} onPress={() => void load(true)} />
      )}
      {error && (
        <Text accessibilityRole="alert" className="text-sm text-destructive">
          {error}
        </Text>
      )}
    </View>
  )
}
