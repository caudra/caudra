import { config } from "zod"

/** The ACP SDK validates frames with zod, which probes for `eval` once and
 * compiles its parsers when it may. The page's CSP forbids `eval`, so the
 * probe only logs a violation: interpret instead. Import this before the SDK. */
config({ jitless: true })
