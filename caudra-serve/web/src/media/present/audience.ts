/** The window the audience of a talk watches. */
const AUDIENCE_WINDOW = "caudra-audience"
const POPUP = "popup"
const WINDOW_MANAGEMENT = "window-management"
const GRANTED = "granted"

/** The part of a screen a window may fill, as the Window Management API reports it. */
export interface ScreenArea {
  availLeft: number
  availTop: number
  availWidth: number
  availHeight: number
}

/** The part of the audience's window the presenter's page moves and brings forward. */
export type AudienceWindow = Pick<Window, "closed" | "focus" | "moveTo" | "resizeTo">

/** The part of a window that opens the audience's: `getScreenDetails` exists only where the
 * browser offers the Window Management API. */
export interface Opener {
  open(url: string, target: string, features: string): AudienceWindow | null
  getScreenDetails?: () => Promise<{ screens: readonly ScreenArea[]; currentScreen: ScreenArea }>
  navigator: { permissions?: { query(descriptor: { name: string }): Promise<{ state: string }> } }
}

/** Where the audience's window went: over a screen of its own, into a window of its own, or nowhere,
 * as the browser blocked it. */
export type AudienceOpened = "placed" | "opened" | "blocked"

/** Opens `href` as the audience's window at once, while the click that asked for it still lets the
 * page open one, then moves it over a screen other than the page's when there is one and the person
 * already let the page see the screens. `placed` answers whether it moved. */
export function openAudience(href: string, opener: Opener): { shown: AudienceWindow | null; placed: Promise<boolean> } {
  const shown = opener.open(href, AUDIENCE_WINDOW, POPUP)
  return { shown, placed: shown ? place(shown, opener) : Promise.resolve(false) }
}

async function place(shown: AudienceWindow, opener: Opener): Promise<boolean> {
  try {
    if (!opener.getScreenDetails || (await opener.navigator.permissions?.query({ name: WINDOW_MANAGEMENT }))?.state !== GRANTED) return false
    const { screens, currentScreen } = await opener.getScreenDetails()
    const free = screens.find((screen) => screen !== currentScreen)
    if (!free || shown.closed) return false
    shown.moveTo(free.availLeft, free.availTop)
    shown.resizeTo(free.availWidth, free.availHeight)
    return true
  } catch {
    return false
  }
}
