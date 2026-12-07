/** What the frame's sandbox or policy refused, as the app's error panel tells it. */

export const FORM_BLOCKED = "A form tried to submit to a URL, which an app's UI cannot do. Handle onSubmit and call event.preventDefault() in it."
const NO_URL = "a resource"

type Violation = Pick<SecurityPolicyViolationEvent, "effectiveDirective" | "blockedURI">

export function violation({ effectiveDirective, blockedURI }: Violation): string {
  switch (effectiveDirective) {
    case "form-action":
      return FORM_BLOCKED
    case "connect-src":
      return `The UI tried to reach ${blockedURI}, but an app's UI has no network access. Call one of the app's tools instead.`
    default:
      return `The frame's security policy blocked ${blockedURI || NO_URL} (${effectiveDirective}).`
  }
}

export function dialogBlocked(dialog: "alert" | "confirm" | "prompt"): string {
  return `${dialog}() does nothing in an app's UI. Show the message in the UI instead.`
}
