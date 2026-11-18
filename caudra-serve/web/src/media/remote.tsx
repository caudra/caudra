import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from "react"
import { z } from "zod"
import { useNear } from "#web/chat/near"
import { DEVICE_TOKEN } from "@/store/shell"

export const MEDIA_UNAVAILABLE = "Media unavailable"
export const MEDIA_TOO_LARGE = "This image is larger than 25 MiB"
export const MEDIA_UNSUPPORTED = "This media format is not supported"
export const MEDIA_BUSY = "Too much media is loading. Try again in a moment."
export const MEDIA_RETRY_MS = 500
export const TICKET_LIFETIME_MS = 60 * 60 * 1000
const BATCH_SIZE = 50
const ticketPathSchema = z.string().regex(/^\/remote-media\/[A-Za-z0-9_-][A-Za-z0-9_.-]*$/).nullable()
const ticketsSchema = z.object({ tickets: z.record(z.string(), ticketPathSchema) })
export type MediaSource = Readonly<Record<string, string> & { kind: string }>
type Fetch = (url: string, init?: RequestInit) => Promise<Response>
type Ticket = { path: string | null; expires: number }
type Pending = { resolve: (path: string | null) => void; reject: (error: unknown) => void; promise: Promise<string | null> }
export interface MediaResolver {
  source: MediaSource
  resolve: (url: string) => string | null
  ticket: (url: string, renew?: boolean) => Promise<string | null>
  fetch: Fetch
}
export const MediaResolver = createContext<MediaResolver | null>(null)

function mediaUrl(input: string, base?: string): string | null {
  try {
    const url = new URL(input, base)
    return ["https:", "http:"].includes(url.protocol) && !url.username && !url.password ? url.href : null
  } catch { return null }
}

export function createMediaResolver(source: MediaSource, options: { base?: string; fetch?: Fetch; token?: () => string | null; now?: () => number } = {}): MediaResolver {
  const fetch = options.fetch ?? ((url, init) => globalThis.fetch(url, init))
  const now = options.now ?? Date.now
  const cache = new Map<string, Ticket>()
  const pending = new Map<string, Pending>()
  const queued = new Set<string>()
  const flush = async () => {
    const urls = [...queued]
    queued.clear()
    for (let start = 0; start < urls.length; start += BATCH_SIZE) {
      const batch = urls.slice(start, start + BATCH_SIZE)
      try {
        const token = (options.token ?? (() => localStorage.getItem(DEVICE_TOKEN)))()
        const response = await fetch("/api/remote-media/tickets", { method: "POST", redirect: "error", headers: { "Content-Type": "application/json", ...(token ? { Authorization: `Bearer ${token}` } : {}) }, body: JSON.stringify({ source, urls: batch }) })
        if (!response.ok) throw new Error(MEDIA_UNAVAILABLE)
        const { tickets } = ticketsSchema.parse(await response.json())
        for (const url of batch) {
          const path = tickets[url] ?? null
          cache.set(url, { path, expires: now() + TICKET_LIFETIME_MS })
          pending.get(url)?.resolve(path)
        }
      } catch (error) { for (const url of batch) pending.get(url)?.reject(error) }
      finally { for (const url of batch) pending.delete(url) }
    }
  }
  return {
    source, fetch,
    resolve: input => mediaUrl(input, options.base),
    ticket: (url, renew = false) => {
      const entry = cache.get(url)
      if (!renew && entry && entry.expires > now()) return Promise.resolve(entry.path)
      const running = pending.get(url)
      if (running) return running.promise
      let resolve!: Pending["resolve"]
      let reject!: Pending["reject"]
      const promise = new Promise<string | null>((yes, no) => { resolve = yes; reject = no })
      pending.set(url, { resolve, reject, promise })
      if (!queued.size) queueMicrotask(() => { void flush() })
      queued.add(url)
      return promise
    },
  }
}

export type MediaRetryBudget = { expired: boolean; busy: boolean }
function backoff(signal: AbortSignal) {
  return new Promise<void>((resolve, reject) => {
    if (signal.aborted) { reject(signal.reason); return }
    const aborted = () => { clearTimeout(timer); reject(signal.reason) }
    const timer = setTimeout(() => { signal.removeEventListener("abort", aborted); resolve() }, MEDIA_RETRY_MS)
    signal.addEventListener("abort", aborted, { once: true })
  })
}

export async function inspectRemoteMedia(resolver: MediaResolver, url: string, signal: AbortSignal, budget: MediaRetryBudget, wait = backoff): Promise<{ path: string; type: string } | null> {
  let path = ticketPathSchema.parse(await resolver.ticket(url))
  while (path) {
    if (signal.aborted) throw signal.reason
    const response = await resolver.fetch(path, { headers: { Range: "bytes=0-0" }, signal, redirect: "error" })
    await response.body?.cancel()
    if (response.status === 404 && !budget.expired) { budget.expired = true; path = ticketPathSchema.parse(await resolver.ticket(url, true)); continue }
    if (response.status === 503 && !budget.busy) { budget.busy = true; await wait(signal); continue }
    if (response.status === 413) throw new Error(MEDIA_TOO_LARGE)
    if (response.status === 415) throw new Error(MEDIA_UNSUPPORTED)
    if (response.status === 503) throw new Error(MEDIA_BUSY)
    if (!response.ok && response.status !== 304) throw new Error(MEDIA_UNAVAILABLE)
    return { path, type: response.headers.get("Content-Type") ?? "" }
  }
  return null
}

function RemoteElement({ url, alt, kind, linked, fallback }: { url: string; alt?: string; kind: "image" | "video"; linked?: boolean; fallback?: ReactNode }) {
  const resolver = useContext(MediaResolver)
  const safe = resolver?.resolve(url) ?? mediaUrl(url)
  const { ref, near } = useNear<HTMLSpanElement>()
  const [activated, setActivated] = useState(false)
  useEffect(() => { if (near) setActivated(true) }, [near])
  const budget = useRef<MediaRetryBudget>({ expired: false, busy: false })
  const failures = useRef(0)
  const [media, setMedia] = useState<{ path: string; type: string } | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    if (!activated || !resolver || !safe) return
    const controller = new AbortController()
    setMedia(null)
    setError(null)
    void inspectRemoteMedia(resolver, safe, controller.signal, budget.current).then(result => {
      if (!controller.signal.aborted) setMedia(result?.type.startsWith(`${kind}/`) ? result : null)
    }, error => { if (!controller.signal.aborted) setError(error instanceof Error && [MEDIA_TOO_LARGE, MEDIA_UNSUPPORTED, MEDIA_BUSY].includes(error.message) ? error.message : MEDIA_UNAVAILABLE) })
    return () => controller.abort()
  }, [resolver, safe, activated, attempt, kind])
  const failed = () => { if (failures.current++ === 0) setAttempt(attempt => attempt + 1); else { setMedia(null); setError(MEDIA_UNAVAILABLE) } }
  const loaded = () => { failures.current = 0; budget.current.expired = false }
  return <span ref={ref} className="my-2 inline-block max-w-full">
    {media && !error ? kind === "image" ? <img src={media.path} alt={alt ?? ""} loading="lazy" className="max-h-[32rem] max-w-full rounded object-contain" onLoad={loaded} onError={failed} /> : <video src={media.path} controls preload="metadata" className="max-h-[32rem] max-w-full rounded" aria-label={alt ?? "Attached video"} onLoadedMetadata={loaded} onError={failed} /> : <>
      {fallback ?? (linked || !safe ? <span>{alt || url}</span> : <a href={safe} target="_blank" rel="noopener noreferrer" className="text-primary underline underline-offset-2">{alt || url}</a>)}
      {error && <span className="ml-2 text-xs text-muted-foreground">{error}</span>}
    </>}
  </span>
}

export function RemoteImage(props: { url: string; alt?: string; linked?: boolean }) { return <RemoteElement key={props.url} {...props} kind="image" /> }
export function RemoteVideo(props: { url: string; alt?: string; fallback?: ReactNode }) { return <RemoteElement key={props.url} {...props} kind="video" /> }
