import { lazy, Suspense, useEffect, useMemo, useState } from "react"

import { decode, defaultEncoding, type Encoding } from "#web/binary/encoding"
import { EncodingPicker, READING } from "#web/binary/text"
import { HexView } from "#web/hex/hex-view"
import { rangeSource } from "#web/hex/source"
import type { workbenchClient } from "@/workbench/client"
import { errorMessage } from "@/lib/error-message"
import { type Snapshot } from "@/workbench/model"

const CodeEditor = lazy(() => import("./code-editor"))

export const BINARY_FILE = "Binary or non-UTF-8 file"
export const VIEW_AS_TEXT = "View as text"
export const VIEW_AS_HEX = "View as hex"

type Props = {
  client: ReturnType<typeof workbenchClient>
  path: string
  includeIgnored: boolean
  snapshot: Extract<Snapshot, { kind: "binary" }>
}

/** A file that is not UTF-8 text: its size and type, then its bytes in the hex viewer, or
 * decoded as text in an encoding picked here, read-only either way. */
export default function BinaryFile({ client, path, includeIgnored, snapshot }: Props) {
  const [asText, setAsText] = useState(false)
  const [bytes, setBytes] = useState<Uint8Array | null>(null)
  const [error, setError] = useState("")
  const [chosen, setChosen] = useState<Encoding | null>(null)
  const hex = useMemo(() => rangeSource(client.readUrl(path, includeIgnored), snapshot.bytes, client.send), [client, path, includeIgnored, snapshot.bytes, snapshot.hash])
  useEffect(() => {
    setBytes(null)
    setError("")
    if (!asText) return
    const controller = new AbortController()
    client.read(path, { include_ignored: includeIgnored, signal: controller.signal }).then(read => {
      if (!controller.signal.aborted && read.status !== 304) setBytes(new Uint8Array(read.bytes))
    }, problem => { if (!controller.signal.aborted) setError(errorMessage(problem)) })
    return () => controller.abort()
  }, [asText, client, path, includeIgnored, snapshot.hash])
  const encoding = chosen ?? (bytes ? defaultEncoding(bytes) : null)
  const text = useMemo(() => bytes && encoding && decode(bytes, encoding), [bytes, encoding])
  return <>
    <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 border-b px-3 py-1 text-xs">
      <h3 className="font-medium">{BINARY_FILE}</h3>
      <span className="tabular-nums text-muted-foreground">{snapshot.bytes.toLocaleString()} bytes · {snapshot.contentType}</span>
      <button type="button" className="wb-action" onClick={() => setAsText(!asText)}>{asText ? VIEW_AS_HEX : VIEW_AS_TEXT}</button>
      <span className="flex-1" />
      {asText && encoding && <EncodingPicker value={encoding} onChange={setChosen} />}
    </div>
    {!asText ? <HexView source={hex} label={path} className="flex-1" />
      : error ? <p role="alert" className="wb-error">{error}</p>
      : text === null ? <p role="status" className="wb-empty">{READING}</p>
      : <Suspense fallback={<p role="status" className="wb-empty">{READING}</p>}><CodeEditor path={path} value={text} line={1} reveal={0} /></Suspense>}
  </>
}
