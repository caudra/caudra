import { GlobalRegistrator } from "@happy-dom/global-registrator"

/** Where the tests' page lives. A browser page before any test file loads,
 * so React's client sees a DOM whatever order the files run in. */
const TEST_PAGE = "http://127.0.0.1:4900/"
/** Streams the page would replace with its own, which never carry what the
 * runtime's `ReadableStream` sends, so a connection the store opens on a
 * fake socket would hear nothing. */
const RUNTIME_GLOBALS = ["TransformStream", "WritableStream"] as const

const runtime = RUNTIME_GLOBALS.map((name) => [name, globalThis[name]] as const)
GlobalRegistrator.register({ url: TEST_PAGE })
for (const [name, value] of runtime) {
  Object.assign(globalThis, { [name]: value })
}
