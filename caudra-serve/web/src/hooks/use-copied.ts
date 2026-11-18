import { useState } from "react"
import { toast } from "sonner"

import { copiedLabel, copyText, couldNotCopy } from "#web/lib/clipboard"

/** A copy button's own feedback. After a copy, `said` tells what it copied,
 * as `copiedLabel` words it, for the button's title and accessible name
 * beside its "Copied". A failed copy says so in a toast. */
export function useCopied() {
  const [said, setSaid] = useState<string | null>(null)
  const copy = (text: string, what: string, sized = false) =>
    copyText(text).then(
      () => setSaid(copiedLabel(text, what, sized)),
      () => {
        setSaid(null)
        toast.error(couldNotCopy(what))
      }
    )
  return { said, copy }
}
