import { BUILD_META, pageBuild } from "@/lib/version"

export const RELOADED_KEY = "caudra-stale-build-reloaded"
export const RELOAD_COOLDOWN_MS = 30_000
/** What Vite's preload helper dispatches on `window` when a lazy import fails. */
export const PRELOAD_ERROR = "vite:preloadError"
const PAGE_PATH = "/"
const SERVED_BUILD = new RegExp(`<meta name="${BUILD_META}" content="([^"]*)"`)

export interface StaleBuildDeps {
  target: Pick<EventTarget, "addEventListener">
  fetch: (path: string, init?: RequestInit) => Promise<Response>
  storage: Pick<Storage, "getItem" | "setItem">
  now: () => number
  reload: () => void
  /** The build this page came from, `null` when it names none. */
  pageBuild: string | null
}

/** The build the page `html` names, as the server writes it. */
export function servedBuild(html: string): string | null {
  return pageBuild(SERVED_BUILD.exec(html)?.[1])
}

/** Reloads the page when the server now serves another build than the page
 * came from, whose chunks have other names, unless it reloaded for that less
 * than {@link RELOAD_COOLDOWN_MS} ago. Answers whether it reloaded. */
export async function reloadIfStale(deps: StaleBuildDeps): Promise<boolean> {
  const reloadedLately = () => deps.now() - Number(deps.storage.getItem(RELOADED_KEY) ?? -Infinity) < RELOAD_COOLDOWN_MS
  if (deps.pageBuild === null || reloadedLately()) return false
  let served: string | null
  try {
    const response = await deps.fetch(PAGE_PATH, { cache: "no-store" })
    if (!response.ok) return false
    served = servedBuild(await response.text())
  } catch {
    return false
  }
  if (served === null || served === deps.pageBuild || reloadedLately()) return false
  deps.storage.setItem(RELOADED_KEY, String(deps.now()))
  deps.reload()
  return true
}

/** A chunk that fails to load lazily is most often one an older build named,
 * after the server restarted on a new one, so the page loads the new build. */
export function recoverStaleBuild(deps: StaleBuildDeps) {
  deps.target.addEventListener(PRELOAD_ERROR, () => void reloadIfStale(deps))
}
