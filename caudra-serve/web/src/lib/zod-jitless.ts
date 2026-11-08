import { config } from "zod"

/** Vite keeps this in Zod's chunk so imported schemas see it before constructing parsers.
 * Zod's caught eval probe still emits a CSP violation without this setting. */
config({ jitless: true })
