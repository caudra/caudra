/** The bytes xterm hands over as a string of one character per byte, as it reports mouse events. */
export function binaryBytes(data: string): Uint8Array<ArrayBuffer> {
  return Uint8Array.from(data, (char) => char.charCodeAt(0))
}
