import { afterEach } from "bun:test"

/** What React logs in development about a component that threw into an error boundary, that draws again without end, or
 * that would as soon as its data changes. */
const CRASHES = /using the error boundary you provided|getSnapshot should be cached|Maximum update depth exceeded/

const logError = console.error
const crashes: string[] = []

console.error = (...logged: unknown[]) => {
  logError(...logged)
  const texts = logged.map((value) => (value instanceof Error ? value.message : value)).filter((value) => typeof value === "string")
  if (!texts.some((text) => CRASHES.test(text))) return
  crashes.push(texts.join("\n"))
  // React only warns about a loop of passive effects, which then goes on until something throws.
  if (CRASHES.test(String(logged[0]))) throw new Error(texts[0])
}

/** The crashes logged so far in the test, which then do not fail it, as one that breaks a component on purpose needs. */
export const takeCrashes = () => crashes.splice(0)

afterEach(() => {
  const [crash] = takeCrashes()
  if (crash !== undefined) throw new Error(crash)
})
