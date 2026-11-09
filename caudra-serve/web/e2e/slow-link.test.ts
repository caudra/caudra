import { expect, test } from "bun:test"
import { createServer, connect, type AddressInfo } from "node:net"
import { once } from "node:events"

import { Bottleneck, PACKET_BYTES, parseLink, QUEUE_BYTES, startSlowLink, type LinkSpec } from "./slow-link"

const SPEC: LinkSpec = { oneWayMs: 150, bytesPerMs: 32, queueBytes: 4 * PACKET_BYTES }
/** More than the bottleneck and the sockets around it hold. */
const SENT_BYTES = 256 * 1024
/** Timers fire up to a millisecond early. */
const TIMER_SLACK_MS = 1
/** Later than two packets take to leave. */
const IDLE_AT_MS = 100

test.each([
  ["rtt=300,kbps=256", { oneWayMs: 150, bytesPerMs: 32, queueBytes: QUEUE_BYTES }],
  ["kbps=1000,rtt=0", { oneWayMs: 0, bytesPerMs: 125, queueBytes: QUEUE_BYTES }],
])("a link of %p", (text, spec) => {
  expect(parseLink(text)).toEqual(spec)
})

test.each(["rtt=300", "rtt=300,kbps=0", "rtt=300,kbps=256,loss=1", "rtt=fast,kbps=256"])("no link of %p", (text) => {
  expect(() => parseLink(text)).toThrow()
})

test("packets leave one after another at the cap, or at once on an idle link, then take the one-way delay", () => {
  const bottleneck = new Bottleneck(SPEC)

  const arrivals = [bottleneck.send(0, PACKET_BYTES), bottleneck.send(0, PACKET_BYTES), bottleneck.send(IDLE_AT_MS, PACKET_BYTES)]

  const sent = PACKET_BYTES / SPEC.bytesPerMs
  expect(arrivals).toEqual([sent + SPEC.oneWayMs, 2 * sent + SPEC.oneWayMs, IDLE_AT_MS + sent + SPEC.oneWayMs])
})

test("the buffer is full until its first packet leaves", () => {
  const bottleneck = new Bottleneck(SPEC)
  for (let packet = 0; packet < SPEC.queueBytes / PACKET_BYTES; packet++) bottleneck.send(0, PACKET_BYTES)
  const first = bottleneck.nextLeaves(0)

  expect([bottleneck.full(first - 1), bottleneck.full(first)]).toEqual([true, false])
})

test("a link carries every byte in order, no faster than its cap", async () => {
  const sent = Buffer.from(Array.from({ length: SENT_BYTES }, (_, index) => index % 251))
  const sink = createServer((socket) => socket.end(sent))
  sink.listen(0, "127.0.0.1")
  await once(sink, "listening")
  const link = await startSlowLink(new URL(`http://127.0.0.1:${(sink.address() as AddressInfo).port}`), { ...SPEC, bytesPerMs: 1024 })
  const started = performance.now()

  const client = connect({ host: "127.0.0.1", port: Number(new URL(link.origin).port) })
  const chunks: Buffer[] = []
  client.on("data", (chunk: Buffer) => chunks.push(chunk))
  await once(client, "end")
  const took = performance.now() - started
  await link.close()
  sink.close()

  expect(Buffer.concat(chunks).equals(sent)).toBe(true)
  expect(took).toBeGreaterThanOrEqual(SENT_BYTES / 1024 + SPEC.oneWayMs - TIMER_SLACK_MS)
})
