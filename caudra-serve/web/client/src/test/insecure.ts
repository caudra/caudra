export const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/

/** Runs `body` the way a page served over plain HTTP from a non-loopback address does: without
 * `crypto.randomUUID`, which only a secure origin has. */
export async function insecureOrigin<T>(body: () => T | Promise<T>): Promise<T> {
  const randomUUID = crypto.randomUUID
  Object.defineProperty(crypto, "randomUUID", { value: undefined, configurable: true })
  try {
    return await body()
  } finally {
    Object.defineProperty(crypto, "randomUUID", { value: randomUUID, configurable: true })
  }
}
