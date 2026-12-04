/** The window the audience of a talk watches, which opening it again reuses. */
const AUDIENCE_WINDOW = "caudra-audience"
const POPUP = "popup"

/** The part of a screen a window may fill, as the Window Management API reports it. */
export interface ScreenArea {
  availLeft: number
  availTop: number
  availWidth: number
  availHeight: number
}

/** The part of a window that opens the audience's: `getScreenDetails` exists only where the
 * browser offers the Window Management API. */
export interface Opener {
  open(url: string, target: string, features: string): unknown
  getScreenDetails?: () => Promise<{ screens: readonly ScreenArea[]; currentScreen: ScreenArea }>
}

/** Where the audience's window went: over a screen of its own, into a window of its own, or nowhere,
 * as the browser blocked it. */
export type AudienceOpened = "placed" | "opened" | "blocked"

/** Opens `href` as the audience's window: over a screen other than the page's when the browser lets
 * the page see the screens and there is one, else as a window of its own. A browser that asks the
 * person first may block the window once they answer, as the click that asked is gone by then. */
export async function openAudience(href: string, opener: Opener): Promise<AudienceOpened> {
  const area = await freeScreen(opener)
  const features = area ? `${POPUP},left=${area.availLeft},top=${area.availTop},width=${area.availWidth},height=${area.availHeight}` : POPUP
  if (!opener.open(href, AUDIENCE_WINDOW, features)) return "blocked"
  return area ? "placed" : "opened"
}

async function freeScreen(opener: Opener): Promise<ScreenArea | null> {
  if (!opener.getScreenDetails) return null
  try {
    const { screens, currentScreen } = await opener.getScreenDetails()
    return screens.find((screen) => screen !== currentScreen) ?? null
  } catch {
    return null
  }
}
