import type { ErrorInfo } from "react"
import type { RootOptions } from "react-dom/client"

import { BUNDLE_VERSION } from "@/lib/version"

/** What starts the console line of every error that broke a part of the page. The browser specs fail on it. */
export const CRASH_PREFIX = "Caudra page crash:"
const componentStacks = new WeakMap<object, string>()

function logCrash(error: unknown, { componentStack }: ErrorInfo) {
  if (error instanceof Error && componentStack) componentStacks.set(error, componentStack)
  console.error(CRASH_PREFIX, error, componentStack)
}

/** Has the page's root log what it catches and what it does not. What nothing catches still reaches `window` too, as
 * React would send it. */
export const LOG_CRASHES: RootOptions = {
  onCaughtError: logCrash,
  onUncaughtError: (error, info) => {
    logCrash(error, info)
    reportError(error)
  },
}

/** What a report of the crash `error` needs. `scripts/where.ts` finds the places it names in the sources. */
export function crashDetails(error: unknown): string {
  const [stack, components] = error instanceof Error ? [error.stack ?? error.message, componentStacks.get(error)] : [String(error)]
  return [
    `Caudra ${BUNDLE_VERSION ?? "development"} at ${location.pathname}`,
    navigator.userAgent,
    "",
    stack,
    ...(components ? ["", "Components:", components.trim()] : []),
  ].join("\n")
}
