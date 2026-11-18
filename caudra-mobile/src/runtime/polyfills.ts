import "~/runtime/streams"

import { getRandomValues, randomUUID } from "expo-crypto"

type CryptoGlobal = { crypto?: Partial<Pick<Crypto, "getRandomValues" | "randomUUID">> }

/** Hermes has no Web Crypto, which the web's ids and the ACP SDK draw from. */
const host = globalThis as CryptoGlobal
host.crypto ??= {}
host.crypto.getRandomValues ??= getRandomValues as Crypto["getRandomValues"]
host.crypto.randomUUID ??= randomUUID as Crypto["randomUUID"]

/** Hermes lacks ES2023's change-array-by-copy methods, which the web's shared code uses. */
Array.prototype.toSorted ??= function toSorted<T>(this: T[], compare?: (a: T, b: T) => number) {
  return [...this].sort(compare)
}
Array.prototype.toReversed ??= function toReversed<T>(this: T[]) {
  return [...this].reverse()
}
Array.prototype.toSpliced ??= function toSpliced<T>(this: T[], ...splice: [start: number, deleteCount: number, ...items: T[]]) {
  const copy = [...this]
  copy.splice(...splice)
  return copy
}
Array.prototype.with ??= function withAt<T>(this: T[], index: number, value: T) {
  const copy = [...this]
  const at = index < 0 ? copy.length + index : index
  if (at < 0 || at >= copy.length) throw new RangeError(`Invalid index : ${index}`)
  copy[at] = value
  return copy
}

Promise.withResolvers ??= function withResolvers<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((settle, fail) => {
    resolve = settle
    reject = fail
  })
  return { promise, resolve, reject }
}
