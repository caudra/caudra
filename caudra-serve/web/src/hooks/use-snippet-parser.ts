import type { Parser } from "@lezer/common"
import { useEffect, useState } from "react"

import { SNIPPET_LANGUAGE } from "@/chat/tools/nested"
import { loadedParser, loadParser } from "@/highlight/languages"

/** The parser snippets are written for, once it has loaded. A parser that fails to load drafts
 * nothing. */
export function useSnippetParser(): Parser | undefined {
  const [parser, setParser] = useState(() => loadedParser(SNIPPET_LANGUAGE))
  useEffect(() => {
    if (parser) return
    let current = true
    loadParser(SNIPPET_LANGUAGE).then(
      () => {
        if (current) setParser(loadedParser(SNIPPET_LANGUAGE))
      },
      () => {}
    )
    return () => {
      current = false
    }
  }, [parser])
  return parser
}
