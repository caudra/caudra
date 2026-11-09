declare const __CAUDRA_VERSION__: string | undefined

/** The Caudra version this page was built for, which Vite writes in. Tests
 * and other builds that do not define it have none. */
export const BUNDLE_VERSION: string | null = typeof __CAUDRA_VERSION__ === "string" ? __CAUDRA_VERSION__ : null
