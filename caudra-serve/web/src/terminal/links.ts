import type { ILinkHandler } from "@xterm/xterm"

const WEB_PROTOCOLS = new Set(["http:", "https:"])
export const NEW_TAB = "_blank"
/** The page a link opens gets no handle on this one, nor learns it came from it. */
export const NO_OPENER = "noopener,noreferrer"

export type OpenWindow = (url: string, target: string, features: string) => unknown

/** Opens a link a program printed (OSC 8) only when it is a web page, in a
 * new tab. Anything else, as a `javascript:` or `file:` link, does nothing. */
export function webLinkHandler(open: OpenWindow): ILinkHandler {
  return {
    activate: (_event, uri) => {
      if (URL.canParse(uri) && WEB_PROTOCOLS.has(new URL(uri).protocol)) {
        open(uri, NEW_TAB, NO_OPENER)
      }
    },
  }
}
