import { useContext, useLayoutEffect, useMemo } from "react"
import katex from "katex"
import "katex/dist/katex.min.css"
import { FollowOutput } from "#web/chat/follow-output"

const MAX_MATH_CHARS = 8192
const MAX_MATH_EM = 50

export default function MathText({ text, display = false }: { text: string; display?: boolean }) {
  const follow = useContext(FollowOutput)
  useLayoutEffect(follow, [follow, text, display])
  const html = useMemo(
    () =>
      text.length > MAX_MATH_CHARS
        ? null
        : katex.renderToString(text, {
            displayMode: display,
            throwOnError: false,
            trust: false,
            strict: "ignore",
            maxSize: MAX_MATH_EM,
            maxExpand: 1000,
            output: "mathml"
          }),
    [text, display]
  )
  return html === null ? (
    <code>{text}</code>
  ) : (
    <span
      className={display ? "block overflow-x-auto py-2" : undefined}
      dangerouslySetInnerHTML={{ __html: html }}
    />
  )
}
