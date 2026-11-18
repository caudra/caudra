declare const __CAUDRA_VERSION__: string | undefined

/** The meta tag where the server writes the stamp of the web UI build it serves. */
export const BUILD_META = "caudra-web-ui"
const PLACEHOLDER = /^__.*__$/

/** The Caudra version this page was built for, which Vite writes in. Tests
 * and other builds that do not define it have none. */
export const BUNDLE_VERSION: string | null = typeof __CAUDRA_VERSION__ === "string" ? __CAUDRA_VERSION__ : null

/** The build a page's {@link BUILD_META} content names: none when it is empty,
 * or still the placeholder, as the Vite dev server serves it. */
export function pageBuild(content: string | null | undefined): string | null {
  return !content || PLACEHOLDER.test(content) ? null : content
}
