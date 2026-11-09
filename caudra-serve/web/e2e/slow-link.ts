import { connect, createServer, type AddressInfo, type Server, type Socket } from "node:net"
import { once } from "node:events"

/** The environment variable that puts the page's terminal sockets behind a
 * slow link, as in `rtt=300,kbps=256`. */
export const LINK_VARIABLE = "CAUDRA_E2E_LINK"
/** What one packet carries, as TCP over Ethernet does. */
export const PACKET_BYTES = 1448
/** What each direction's bottleneck buffer holds. */
export const QUEUE_BYTES = 64 * 1024
const BITS_PER_BYTE = 8
const LOOPBACK = "127.0.0.1"

/** One direction of a link. */
export interface LinkSpec {
  oneWayMs: number
  /** Bytes per millisecond, which is kilobits per second over eight. */
  bytesPerMs: number
  queueBytes: number
}

/** A link from `rtt=<ms>,kbps=<kbit/s>`, both required and nothing else. */
export function parseLink(text: string): LinkSpec {
  const fields = new Map(text.split(",").map((field) => field.split("=", 2) as [string, string]))
  const rtt = Number(fields.get("rtt"))
  const kbps = Number(fields.get("kbps"))
  if (fields.size !== 2 || !(rtt >= 0) || !(kbps > 0)) {
    throw new Error(`${LINK_VARIABLE} takes rtt=<ms>,kbps=<kbit/s>, not ${JSON.stringify(text)}`)
  }
  return { oneWayMs: rtt / 2, bytesPerMs: kbps / BITS_PER_BYTE, queueBytes: QUEUE_BYTES }
}

/**
 * The buffer in front of one direction's bandwidth cap, shared by every
 * connection over the link, after herdr's network simulator and the Rust
 * `slow_link` the server's tests use.
 */
export class Bottleneck {
  /** When each packet still in the buffer leaves it, and its size. */
  private queued: { leaves: number; size: number }[] = []
  private queuedBytes = 0
  private busyUntil = 0
  private readonly spec: LinkSpec

  constructor(spec: LinkSpec) {
    this.spec = spec
  }

  /** Whether the buffer is full at `now`, so the link stops reading. */
  full(now: number): boolean {
    while (this.queued.length > 0 && this.queued[0].leaves <= now) {
      this.queuedBytes -= this.queued.shift()!.size
    }
    return this.queuedBytes >= this.spec.queueBytes
  }

  /** When the next packet leaves the buffer. */
  nextLeaves(now: number): number {
    return this.queued[0]?.leaves ?? now
  }

  /** When a packet of `size` bytes that enters the buffer at `now` arrives. */
  send(now: number, size: number): number {
    const leaves = Math.max(now, this.busyUntil) + size / this.spec.bytesPerMs
    this.busyUntil = leaves
    this.queued.push({ leaves, size })
    this.queuedBytes += size
    return leaves + this.spec.oneWayMs
  }
}

/** Moves `source`'s bytes to `sink` through `bottleneck`, pausing `source`
 * while the buffer is full or `sink` has more than it takes, as TCP waits on
 * a full bottleneck or a closed window. TCP loses no bytes inside a stream,
 * so neither does the link. */
function carry(source: Socket, sink: Socket, bottleneck: Bottleneck) {
  const arriving: { at: number; bytes: Buffer | null }[] = []
  let delivering: ReturnType<typeof setTimeout> | null = null
  let checking: ReturnType<typeof setTimeout> | null = null
  const deliver = () => {
    delivering = null
    const now = performance.now()
    while (arriving.length > 0 && arriving[0].at <= now) {
      const { bytes } = arriving.shift()!
      if (bytes === null) sink.end()
      else sink.write(bytes)
    }
    if (arriving.length > 0) delivering = setTimeout(deliver, arriving[0].at - now)
  }
  const arrive = (at: number, bytes: Buffer | null) => {
    arriving.push({ at, bytes })
    delivering ??= setTimeout(deliver, at - performance.now())
  }
  const gate = () => {
    checking = null
    const now = performance.now()
    if (sink.writableNeedDrain) {
      source.pause()
    } else if (bottleneck.full(now)) {
      source.pause()
      checking = setTimeout(gate, bottleneck.nextLeaves(now) - now)
    } else {
      source.resume()
    }
  }
  source.on("data", (chunk: Buffer) => {
    const now = performance.now()
    for (let start = 0; start < chunk.length; start += PACKET_BYTES) {
      const packet = chunk.subarray(start, start + PACKET_BYTES)
      arrive(bottleneck.send(now, packet.length), packet)
    }
    if (checking === null) gate()
  })
  sink.on("drain", () => {
    if (checking === null) gate()
  })
  source.on("end", () => arrive(bottleneck.send(performance.now(), 0), null))
}

/** A loopback port whose connections reach `target` over a slow link. */
export async function startSlowLink(target: URL, spec: LinkSpec): Promise<{ origin: string; close: () => Promise<void> }> {
  const up = new Bottleneck(spec)
  const down = new Bottleneck(spec)
  const open = new Set<Socket>()
  const server: Server = createServer({ allowHalfOpen: true }, (client) => {
    const upstream = connect({ host: target.hostname, port: Number(target.port), allowHalfOpen: true })
    const end = () => {
      client.destroy()
      upstream.destroy()
    }
    for (const socket of [client, upstream]) {
      socket.setNoDelay(true)
      socket.on("error", end)
      open.add(socket)
      socket.once("close", () => open.delete(socket))
    }
    carry(client, upstream, up)
    carry(upstream, client, down)
  })
  server.listen(0, LOOPBACK)
  await once(server, "listening")
  const { port } = server.address() as AddressInfo
  return {
    origin: `http://${LOOPBACK}:${port}`,
    close: async () => {
      const closed = new Promise<void>((resolve) => server.close(() => resolve()))
      for (const socket of open) socket.destroy()
      await closed
    },
  }
}
