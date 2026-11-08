import { TriangleAlertIcon } from "lucide-react"

export const REFUSED_TITLE = "The browser cannot start"
export const UNSANDBOXED = "Running without Chromium's sandbox:"

/** Why the server refuses to start the browser: Chromium's sandbox cannot run there. */
export function SandboxRefused({ reason }: { reason: string }) {
  return (
    <div className="browser-install" role="alert">
      <TriangleAlertIcon className="size-8 text-destructive" />
      <h2>{REFUSED_TITLE}</h2>
      <p>{reason}</p>
    </div>
  )
}

/** Shown for as long as the browser runs without its sandbox, which the user opted into. */
export function UnsandboxedNotice({ cause }: { cause: string }) {
  return (
    <p className="browser-sandbox-notice" role="status">
      <TriangleAlertIcon aria-hidden />
      <span>
        {UNSANDBOXED} {cause}
      </span>
    </p>
  )
}
