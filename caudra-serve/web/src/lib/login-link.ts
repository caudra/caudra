import { loginCode } from "@/lib/login-code"

/**
 * Takes the one-time code a `caudra serve` link carries in its fragment, and
 * strips it from the address bar and history so it is never shown or reused.
 */
export function takeLoginCode(): string | null {
  const code = loginCode(location.hash)
  if (code !== null) {
    history.replaceState(null, "", location.pathname + location.search)
  }
  return code
}
