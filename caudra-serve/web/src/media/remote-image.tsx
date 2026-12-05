import { useEffect, useState, type ReactNode } from "react"

import { mediaError, mediaRequest } from "./client"

/** The hub route that fetches a remote image for the browser, which never reaches the image's
 * server itself. */
export const REMOTE_IMAGES_ROUTE = "/api/remote-images"
export const NOT_AN_IMAGE = "The server did not send an image."
/** How many remote images a page keeps fetched, the least recently asked for dropped first. */
export const MAX_CACHED_IMAGES = 64
/** How many remote images the browser asks the hub for at once. */
export const MAX_IMAGES_IN_FLIGHT = 4
const FETCHED_PROTOCOLS = new Set(["http:", "https:"])
const JSON_HEADERS = { "Content-Type": "application/json" }

const fetched = new Map<string, Promise<Blob>>()
const waiting: (() => void)[] = []
let inFlight = 0

/** Runs `work` once fewer than `MAX_IMAGES_IN_FLIGHT` fetches run, handing its slot to the next
 * waiting fetch when it settles. */
async function inSlot<T>(work: () => Promise<T>): Promise<T> {
  if (inFlight < MAX_IMAGES_IN_FLIGHT) inFlight++
  else await new Promise<void>((resolve) => waiting.push(resolve))
  try {
    return await work()
  } finally {
    const next = waiting.shift()
    if (next) next()
    else inFlight--
  }
}

/** Whether a preview fetches `url` through the hub: http and https addresses only. */
export function fetchable(url: string): boolean {
  try {
    return FETCHED_PROTOCOLS.has(new URL(url).protocol)
  } catch {
    return false
  }
}

/** The image at `url`, fetched once a page through the hub, which drops a failed fetch so a later
 * view asks again. */
export function remoteImage(url: string): Promise<Blob> {
  const cached = fetched.get(url)
  if (cached) {
    fetched.delete(url)
    fetched.set(url, cached)
    return cached
  }
  const image = inSlot(async () => {
    const response = await mediaRequest(REMOTE_IMAGES_ROUTE, { method: "POST", headers: JSON_HEADERS, body: JSON.stringify({ url }) })
    const blob = await response.blob()
    if (!blob.type.startsWith("image/")) throw new Error(NOT_AN_IMAGE)
    return blob
  })
  fetched.set(url, image)
  if (fetched.size > MAX_CACHED_IMAGES) fetched.delete(fetched.keys().next().value!)
  image.catch(() => {
    if (fetched.get(url) === image) fetched.delete(url)
  })
  return image
}

type Shown = { url: string; src: string } | { url: string; error: string }

/** A remote image a Markdown file's preview loads through the hub, since the person allowed it:
 * `fallback`, as the image shows when blocked, until it loads, and beside why when it fails. */
export function ProxiedImage({ url, alt, fallback }: { url: string; alt: string | undefined; fallback: ReactNode }) {
  const [shown, setShown] = useState<Shown | null>(null)
  const allowed = fetchable(url)
  useEffect(() => {
    if (!allowed) return
    let current = true
    let objectUrl: string | null = null
    remoteImage(url).then(
      (blob) => {
        if (!current) return
        objectUrl = URL.createObjectURL(blob)
        setShown({ url, src: objectUrl })
      },
      (error: unknown) => {
        if (current) setShown({ url, error: mediaError(error) })
      }
    )
    return () => {
      current = false
      if (objectUrl !== null) URL.revokeObjectURL(objectUrl)
    }
  }, [url, allowed])
  const now = shown?.url === url ? shown : null
  if (now && "src" in now)
    return (
      <img
        src={now.src}
        alt={alt ?? ""}
        referrerPolicy="no-referrer"
        decoding="async"
        className="inline-block max-h-60 max-w-[min(320px,100%)] rounded align-middle"
      />
    )
  return (
    <>
      {fallback}
      {now && "error" in now && <span className="ml-1 text-xs text-muted-foreground">({now.error})</span>}
    </>
  )
}
