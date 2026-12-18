import type { AnyMessage } from "@agentclientprotocol/sdk"

import { connectAcp, type AcpChannel, type AcpEvents } from "@/acp/connection"

/** A page connected to a fake agent. */
export interface FakeAgent {
  channel: AcpChannel
  /** Delivers `message` from the agent to the page. */
  send: (message: AnyMessage) => void
  /** The first message the page writes to the agent. */
  firstWrite: Promise<AnyMessage>
}

/** Connects a page that hears `events` to a fake agent. Every other event is a no-op, except `optional`, which stays
 * missing unless `events` has it, so the page announces it only then. */
export function fakeAgent(events: Partial<AcpEvents>, optional: keyof AcpEvents): FakeAgent {
  let input!: ReadableStreamDefaultController<AnyMessage>
  let wrote!: (message: AnyMessage) => void
  const firstWrite = new Promise<AnyMessage>((resolve) => (wrote = resolve))
  const readable = new ReadableStream<AnyMessage>({ start: (controller) => void (input = controller) })
  const writable = new WritableStream<AnyMessage>({ write: (message) => wrote(message) })
  const handlers = new Proxy(events, { get: (target, key) => (key in target || key === optional ? target[key as keyof AcpEvents] : () => undefined) })
  const channel = connectAcp({ stream: { readable, writable }, closed: new Promise(() => {}), close: () => {} }, handlers as AcpEvents)
  return { channel, send: (message) => input.enqueue(message), firstWrite }
}

/** The client `_meta` that `message`, the page's `initialize`, announces. */
export function announced(message: AnyMessage): Record<string, unknown> {
  return (message as { params: { clientCapabilities: { _meta: Record<string, unknown> } } }).params.clientCapabilities._meta
}
