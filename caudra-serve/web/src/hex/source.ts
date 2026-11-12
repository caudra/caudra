import { signedIn, type Send } from "@/lib/api"
import { CHUNK_SIZE, chunkRange, chunksFor } from "./model"

export const SHORT_READ = "The file ended before the requested bytes were received."
export const RANGE_FAILED = "Could not read file bytes"
const CACHE_CAPACITY = 16

export type HexSource = {
  size: number
  read(offset: number, length: number, signal: AbortSignal): Promise<Uint8Array>
}

export function bytesSource(bytes: Uint8Array): HexSource {
  return { size: bytes.length, async read(offset, length, signal) {
    signal.throwIfAborted()
    return bytes.slice(offset, offset + length)
  } }
}

export function rangeSource(url: string, size: number, send?: Send): HexSource {
  return { size, async read(offset, length, signal) {
    signal.throwIfAborted()
    const count = Math.max(0, Math.min(length, size - offset))
    if (!count) return new Uint8Array()
    const request = send ?? signedIn(globalThis.fetch.bind(globalThis), localStorage)
    const response = await request(url, { signal, headers: { Range: `bytes=${offset}-${offset + count - 1}` } })
    if (response.status !== 206 && response.status !== 200) throw new Error(`${RANGE_FAILED} (${response.status}).`)
    const body = new Uint8Array(await response.arrayBuffer())
    const bytes = response.status === 200 ? body.slice(offset, offset + count) : body.slice(0, count)
    if (bytes.length !== count) throw new Error(SHORT_READ)
    return bytes
  } }
}

export class ChunkCache {
  readonly source: HexSource
  private capacity: number
  private chunks = new Map<number, Uint8Array>()
  private pending = new Map<number, { controller: AbortController; promise: Promise<Uint8Array> }>()

  constructor(source: HexSource, capacity = CACHE_CAPACITY) {
    this.source = source
    this.capacity = capacity
  }

  peek(offset: number): number | undefined {
    const index = Math.floor(offset / CHUNK_SIZE)
    const bytes = this.chunks.get(index)
    if (!bytes) return undefined
    this.chunks.delete(index)
    this.chunks.set(index, bytes)
    return bytes[offset % CHUNK_SIZE]
  }

  slice(offset: number, length: number) {
    const bytes: number[] = []
    for (let index = offset; index < Math.min(this.source.size, offset + length); index++) {
      const byte = this.peek(index)
      if (byte === undefined) break
      bytes.push(byte)
    }
    return new Uint8Array(bytes)
  }

  load(index: number): Promise<Uint8Array> {
    const cached = this.chunks.get(index)
    if (cached) {
      this.chunks.delete(index)
      this.chunks.set(index, cached)
      return Promise.resolve(cached)
    }
    const pending = this.pending.get(index)
    if (pending) return pending.promise
    const controller = new AbortController()
    const { offset, length } = chunkRange(index, this.source.size)
    const promise = Promise.resolve().then(() => {
      controller.signal.throwIfAborted()
      return this.source.read(offset, length, controller.signal)
    }).then(bytes => {
      controller.signal.throwIfAborted()
      if (bytes.length !== length) throw new Error(SHORT_READ)
      this.chunks.set(index, bytes)
      while (this.chunks.size > Math.max(1, this.capacity)) this.chunks.delete(this.chunks.keys().next().value!)
      return bytes
    }).finally(() => {
      if (this.pending.get(index)?.controller === controller) this.pending.delete(index)
    })
    this.pending.set(index, { controller, promise })
    return promise
  }

  retain(indices: Iterable<number>) {
    const wanted = new Set(indices)
    for (const [index, pending] of this.pending) {
      if (wanted.has(index)) continue
      pending.controller.abort()
      this.pending.delete(index)
    }
  }

  dispose() {
    this.retain([])
    this.chunks.clear()
  }
}

export async function readSelection(source: HexSource, offset: number, length: number, signal: AbortSignal) {
  const result = new Uint8Array(length)
  for (const index of chunksFor(offset, length, source.size)) {
    signal.throwIfAborted()
    const start = Math.max(offset, index * CHUNK_SIZE)
    const end = Math.min(offset + length, (index + 1) * CHUNK_SIZE, source.size)
    const bytes = await source.read(start, end - start, signal)
    signal.throwIfAborted()
    if (bytes.length !== end - start) throw new Error(SHORT_READ)
    result.set(bytes, start - offset)
  }
  return result
}
