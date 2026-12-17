import { useCallback, useEffect, useRef, useState } from "react"

import { errorMessage } from "@/lib/error-message"
import type { workbenchClient } from "@/workbench/client"
import type { GitGraph } from "@/workbench/schema"
import { graphItems, type GraphItem, type SourceKind } from "./model"

export const PAGE = 100

type Client = ReturnType<typeof workbenchClient>
export type GraphPages = {
  items: GraphItem[]
  lanes: number
  next: number | null
  head: GitGraph["head"]
  upstream: GitGraph["upstream"]
  shallow: boolean
  loading: boolean
  error: string | null
}

const FIRST: GraphPages = { items: [], lanes: 0, next: null, head: null, upstream: null, shallow: false, loading: true, error: null }

export function useGraphPages(client: Client, source: SourceKind) {
  const [pages, setPages] = useState(FIRST)
  const [reloads, setReloads] = useState(0)
  const request = useRef(0)
  const reading = useRef(true)

  useEffect(() => {
    const id = ++request.current
    reading.current = true
    setPages(FIRST)
    client.graph({ source, offset: 0, limit: PAGE }).then(page => {
      if (id !== request.current) return
      reading.current = false
      setPages({ items: graphItems(page), lanes: page.layout.max_lanes, next: page.next, head: page.head, upstream: page.upstream, shallow: page.shallow, loading: false, error: null })
    }, (error: unknown) => {
      if (id !== request.current) return
      reading.current = false
      setPages({ ...FIRST, loading: false, error: errorMessage(error) })
    })
  }, [client, source, reloads])

  const { next } = pages
  const more = useCallback(() => {
    if (next === null || reading.current) return
    const id = request.current
    reading.current = true
    setPages(previous => ({ ...previous, loading: true, error: null }))
    client.graph({ source, offset: next, limit: PAGE }).then(page => {
      if (id !== request.current) return
      reading.current = false
      setPages(previous => ({
        ...previous,
        items: [...previous.items, ...graphItems(page)],
        lanes: Math.max(previous.lanes, page.layout.max_lanes),
        next: page.next,
        shallow: page.shallow,
        loading: false,
      }))
    }, (error: unknown) => {
      if (id !== request.current) return
      reading.current = false
      setPages(previous => ({ ...previous, loading: false, error: errorMessage(error) }))
    })
  }, [client, source, next])

  const reload = useCallback(() => setReloads(count => count + 1), [])
  return { ...pages, more, reload }
}
