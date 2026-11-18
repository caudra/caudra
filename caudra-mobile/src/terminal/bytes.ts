/** How many bytes go through one `String.fromCharCode` call, under every engine's argument limit. */
const CHUNK_BYTES = 0x8000

/** Terminal output as base64, the only form binary data crosses into a DOM component in. */
export function toBase64(bytes: Uint8Array): string {
  let binary = ""
  for (let start = 0; start < bytes.length; start += CHUNK_BYTES) {
    binary += String.fromCharCode(...bytes.subarray(start, start + CHUNK_BYTES))
  }
  return btoa(binary)
}

export function fromBase64(text: string): Uint8Array {
  return Uint8Array.from(atob(text), (char) => char.charCodeAt(0))
}

/** The bytes xterm hands over as a string of one character per byte, as it reports mouse events. */
export function binaryBytes(data: string): Uint8Array<ArrayBuffer> {
  return Uint8Array.from(data, (char) => char.charCodeAt(0))
}
