import { useEffect, useRef, useState } from "react"

import { WorkbenchError, type workbenchClient } from "@/workbench/client"
import { errorMessage } from "@/lib/error-message"
import type { DiffQuery, FileDiff } from "@/workbench/schema"
import { fallbackStructure, type DiffStructure } from "./model"

/** How long an edit rests before the server compares the draft again, and how long a refused
 * preview waits before it asks again. */
export const PREVIEW_DELAY = 300
const TOO_MANY_REQUESTS = 429

type Shown = { base: FileDiff; text: string; structure: DiffStructure; exact: boolean }

/** The structure of `text`, a draft of `base`'s new side, for a view that edits it. The
 * server compares the draft again once edits rest; a reply for an older draft is dropped.
 * Until the first reply, a draft that differs from `base` shows a line diff made here.
 * `updating` holds while the server is comparing a draft. */
export function useLiveStructure(client: ReturnType<typeof workbenchClient>, query: DiffQuery, base: FileDiff | null, text: string | null) {
  const [shown, setShown] = useState<Shown | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [updating, setUpdating] = useState(false)
  const version = useRef(0)
  if (base?.structure && text !== null && shown?.base !== base) {
    const exact = text === base.new
    setShown({ base, text, structure: exact ? base.structure : fallbackStructure(base.old, text), exact })
  }
  const key = JSON.stringify(query)
  useEffect(() => {
    if (!shown || text === null || (shown.exact && shown.text === text)) return
    const request = ++version.current
    const send = () => {
      setUpdating(true)
      return client.previewDiff({ ...JSON.parse(key) as DiffQuery, text }).then(answered, refused)
    }
    const answered = (structure: DiffStructure) => {
      if (request !== version.current) return
      setUpdating(false)
      setError(null)
      setShown({ base: shown.base, text, structure, exact: true })
    }
    const refused = (failure: unknown) => {
      if (request !== version.current) return
      if (failure instanceof WorkbenchError && failure.status === TOO_MANY_REQUESTS) timer = setTimeout(send, PREVIEW_DELAY)
      else {
        setUpdating(false)
        setError(errorMessage(failure))
      }
    }
    let timer = setTimeout(send, PREVIEW_DELAY)
    return () => { version.current++; clearTimeout(timer); setUpdating(false) }
  }, [client, key, shown, text])
  return { structure: shown && text !== null ? shown.structure : null, error, updating }
}
