import { ReadableStream, TransformStream, WritableStream } from "web-streams-polyfill"

const STREAMS = { ReadableStream, WritableStream, TransformStream }

/** The stream globals Hermes lacked at startup and this module installed. */
export const polyfilledStreams: string[] = []

for (const [name, implementation] of Object.entries(STREAMS)) {
  if (!(name in globalThis)) {
    Object.defineProperty(globalThis, name, { value: implementation, configurable: true, writable: true })
    polyfilledStreams.push(name)
  }
}
