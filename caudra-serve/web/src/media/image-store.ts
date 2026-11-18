import { fetchImage, type ImageRead, type ImageTarget } from "./client"
import { mediaKey, type ImageSource } from "@/media/model"

const MAX_IMAGES = 200
const MAX_BYTES = 64 * 1024 * 1024
const ABORTED = "The image read was cancelled."

/** Reads `key`'s bytes, or null when the copy tagged `etag` is still current. */
export type ImageLoad = (signal: AbortSignal, etag: string | null) => Promise<ImageRead | null>
type Entry = ImageRead & { url: string | null; revalidating: boolean }
type Flight = { promise: Promise<Blob>; controller: AbortController; waiting: number }
export type ImageStore = ReturnType<typeof imageStore>
const aborted = () => new DOMException(ABORTED, "AbortError")

/** Image bytes read once and kept, least recently read dropped first past
 * `maxImages` or `maxBytes`, except the ones a mounted view holds. Readers of
 * one key share its read; the read stops once every reader gave up. */
export function imageStore({ maxImages = MAX_IMAGES, maxBytes = MAX_BYTES } = {}) {
  const entries = new Map<string, Entry>()
  const flights = new Map<string, Flight>()
  const listeners = new Map<string, Set<() => void>>()
  const holds = new Map<string, number>()
  let bytes = 0

  const notify = (key: string) => {
    for (const listener of listeners.get(key) ?? []) listener()
  }
  const drop = (key: string) => {
    const entry = entries.get(key)
    if (!entry) return
    entries.delete(key)
    bytes -= entry.blob.size
    if (entry.url) URL.revokeObjectURL(entry.url)
  }
  const evict = (kept?: string) => {
    for (const key of [...entries.keys()]) {
      if (entries.size <= maxImages && bytes <= maxBytes) return
      if (key !== kept && !holds.has(key)) drop(key)
    }
  }
  const keep = (key: string, read: ImageRead) => {
    drop(key)
    entries.set(key, { ...read, url: null, revalidating: false })
    bytes += read.blob.size
    evict(key)
    notify(key)
    return read.blob
  }
  const revalidate = (key: string, entry: Entry, load: ImageLoad) => {
    entry.revalidating = true
    load(new AbortController().signal, entry.etag)
      .then((read) => {
        if (read && entries.get(key) === entry && read.etag !== entry.etag) keep(key, read)
      })
      .catch(() => undefined)
      .finally(() => {
        entry.revalidating = false
      })
  }
  const wait = (key: string, flight: Flight, signal?: AbortSignal): Promise<Blob> => {
    flight.waiting++
    if (!signal) return flight.promise
    return new Promise((resolve, reject) => {
      const leave = () => {
        reject(signal.reason ?? aborted())
        if (--flight.waiting === 0 && flights.get(key) === flight) {
          flights.delete(key)
          flight.controller.abort()
        }
      }
      if (signal.aborted) return leave()
      signal.addEventListener("abort", leave, { once: true })
      flight.promise.then(
        (blob) => {
          signal.removeEventListener("abort", leave)
          resolve(blob)
        },
        (error) => {
          signal.removeEventListener("abort", leave)
          reject(error)
        }
      )
    })
  }

  return {
    peek: (key: string): Blob | undefined => entries.get(key)?.blob,
    /** An object URL of `key`'s bytes, the same one until they change or leave. */
    url(key: string): string | undefined {
      const entry = entries.get(key)
      if (!entry) return undefined
      entry.url ??= URL.createObjectURL(entry.blob)
      return entry.url
    },
    subscribe(key: string, listener: () => void) {
      const set = listeners.get(key) ?? new Set()
      listeners.set(key, set.add(listener))
      return () => {
        set.delete(listener)
        if (set.size === 0) listeners.delete(key)
      }
    },
    /** Keeps `key` from eviction until the returned release runs. */
    hold(key: string) {
      holds.set(key, (holds.get(key) ?? 0) + 1)
      return () => {
        const count = (holds.get(key) ?? 1) - 1
        if (count > 0) holds.set(key, count)
        else holds.delete(key)
        evict()
      }
    },
    /** `key`'s bytes, kept or read with `load`. With `revalidate`, a kept
     * copy answers at once and is swapped once `load` finds newer bytes. */
    read(key: string, load: ImageLoad, { signal, revalidate: stale = false }: { signal?: AbortSignal; revalidate?: boolean } = {}): Promise<Blob> {
      const entry = entries.get(key)
      if (entry) {
        entries.delete(key)
        entries.set(key, entry)
        if (stale && !entry.revalidating) revalidate(key, entry, load)
        return Promise.resolve(entry.blob)
      }
      let flight = flights.get(key)
      if (!flight) {
        const controller = new AbortController()
        const started: Flight = {
          controller,
          waiting: 0,
          promise: load(controller.signal, null).then(
            (read) => {
              const current = flights.get(key) === started
              if (current) flights.delete(key)
              if (!current || controller.signal.aborted || !read) throw aborted()
              return keep(key, read)
            },
            (error: unknown) => {
              if (flights.get(key) === started) flights.delete(key)
              throw error
            }
          )
        }
        flight = started
        flights.set(key, flight)
      }
      return wait(key, flight, signal)
    },
    /** Stops every read and drops every image, as signing out does. */
    clear() {
      for (const flight of flights.values()) flight.controller.abort()
      flights.clear()
      for (const key of [...entries.keys()]) {
        drop(key)
        notify(key)
      }
    }
  }
}

/** The images every view of this page shares. */
export const images = imageStore()

const hashes = new WeakMap<object, string>()

/** The 53-bit cyrb53 hash of `text`, kept per source object so a render never hashes it twice. */
function hashOf(source: object, text: string): string {
  let hash = hashes.get(source)
  if (hash !== undefined) return hash
  let h1 = 0xdeadbeef
  let h2 = 0x41c6ce57
  for (let index = 0; index < text.length; index++) {
    const code = text.charCodeAt(index)
    h1 = Math.imul(h1 ^ code, 2654435761)
    h2 = Math.imul(h2 ^ code, 1597334677)
  }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507) ^ Math.imul(h2 ^ (h2 >>> 13), 3266489909)
  h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507) ^ Math.imul(h1 ^ (h1 >>> 13), 3266489909)
  hash = (4294967296 * (2097151 & h2) + (h1 >>> 0)).toString(36)
  hashes.set(source, hash)
  return hash
}

/** Where a view reads images from: its target, and the key of the worktree
 * its file paths resolve in. */
export type ImageScope = ImageTarget & { treeKey?: string }

/** The store key of `source`: a worktree file or diff side also names the
 * node it is read from, and a file the worktree `treeKey` resolves it in;
 * inline bytes go by length and hash. */
export function imageKey(source: ImageSource, { treeKey = "", node }: ImageScope = {}): string {
  switch (source.type) {
    case "base64":
      return `base64:${source.media_type}:${source.data.length}:${hashOf(source, source.data)}`
    case "file":
      return `file:${source.node ?? node ?? ""}:${treeKey}:${mediaKey({ kind: "image", title: "", source })}`
    case "revision":
      return `${source.node ?? node ?? ""}:${mediaKey({ kind: "image", title: "", source })}`
    case "media":
      return mediaKey({ kind: "image", title: "", source })
  }
}

/** Stored and inline images never change; a file, or one side of a diff,
 * is checked again each time a view asks for it. */
export function readImage(
  source: ImageSource,
  target: ImageScope,
  signal?: AbortSignal,
  store: ImageStore = images
): Promise<Blob> {
  return store.read(
    imageKey(source, target),
    (inner, etag) => fetchImage(source, inner, target, etag),
    { signal, revalidate: source.type === "file" || source.type === "revision" }
  )
}
