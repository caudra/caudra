import { Fragment } from "react"

import { serverTextSpans } from "#web/lib/server-text"

export function ServerText({ message }: { message: string }) {
  return serverTextSpans(message).map(({ text, code }, index) =>
    code ? (
      <code key={index} className="rounded bg-muted px-1 font-mono">
        {text}
      </code>
    ) : (
      <Fragment key={index}>{text}</Fragment>
    )
  )
}
