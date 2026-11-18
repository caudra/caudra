const CODE_PARAMETER = "code"
const SUPPORTED_PROTOCOLS = ["http:", "https:"]

export const NOT_A_LINK = "Paste the whole sign-in link, starting with http:// or https://"
export const NO_CODE = "The link has no sign-in code"

/** A sign-in link `caudra serve pair` and `caudra connect` print: the server's origin and a one-time code. */
export interface PairingLink {
  origin: string
  code: string
}

/** Reads `https://<host>/#code=<code>`, as a QR code or a pasted link gives it. */
export function parsePairingLink(text: string): PairingLink {
  const trimmed = text.trim()
  if (!URL.canParse(trimmed)) throw new Error(NOT_A_LINK)
  const url = new URL(trimmed)
  if (!SUPPORTED_PROTOCOLS.includes(url.protocol)) throw new Error(NOT_A_LINK)
  const code = new URLSearchParams(url.hash.slice(1)).get(CODE_PARAMETER)
  if (!code) throw new Error(NO_CODE)
  return { origin: url.origin, code }
}
