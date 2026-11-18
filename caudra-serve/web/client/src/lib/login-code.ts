const CODE_PARAMETER = "code"

/** The one-time code a `caudra serve` sign-in link carries in its fragment,
 * from `hash` as `URL.hash` or `location.hash` spells it. */
export function loginCode(hash: string): string | null {
  return new URLSearchParams(hash.slice(1)).get(CODE_PARAMETER)
}
