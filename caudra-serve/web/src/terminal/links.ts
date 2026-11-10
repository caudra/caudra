import type { ILinkHandler } from "@xterm/xterm"

import type { FileRef } from "@/terminal/file-links"

const WEB_PROTOCOLS = new Set(["http:", "https:"])
const FILE_PROTOCOL = "file:"
export const NEW_TAB = "_blank"
/** The page a link opens gets no handle on this one, nor learns it came from it. */
export const NO_OPENER = "noopener,noreferrer"

export type OpenWindow = (url: string, target: string, features: string) => unknown

/** Opens a link a program printed (OSC 8): a web page in a new tab, and a
 * `file:` link, which names a file on the terminal's machine, as a tab of
 * the page. Anything else, as a `javascript:` link, does nothing. */
export function linkHandler(open: OpenWindow, openFile: (file: FileRef) => void): ILinkHandler {
  return {
    allowNonHttpProtocols: true,
    activate: (_event, uri) => {
      if (!URL.canParse(uri)) return
      const url = new URL(uri)
      if (WEB_PROTOCOLS.has(url.protocol)) {
        open(uri, NEW_TAB, NO_OPENER)
      } else if (url.protocol === FILE_PROTOCOL) {
        openFile({ path: decodeURIComponent(url.pathname) })
      }
    },
  }
}
