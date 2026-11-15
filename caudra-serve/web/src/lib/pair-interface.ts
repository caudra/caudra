import { z } from "zod"

/** The localStorage key of the interface this browser last paired at. */
export const PAIR_INTERFACE_KEY = "caudra-pair-interface"
export const CONNECT_INTERFACE = "caudra connect"

/** An address the server answers at, and the network interface that has it. */
export const pairInterfaceSchema = z.object({ interface: z.string(), address: z.string() })

export type PairInterface = z.infer<typeof pairInterfaceSchema>

/** `address` without its port, and an IPv6 one without its brackets. */
export function hostOf(address: string): string {
  const host = address.slice(0, address.lastIndexOf(":"))
  return host.startsWith("[") ? host.slice(1, -1) : host
}

export function interfaceLabel(choice: PairInterface): string {
  return `${choice.interface} · ${hostOf(choice.address)}`
}

/** Which of `choices` to show: `remembered` by its address, else by its
 * interface's name, else the server's likeliest, which comes first. */
export function pickInterface(choices: PairInterface[], remembered: PairInterface | null): number {
  if (!remembered) return 0
  const byAddress = choices.findIndex((choice) => hostOf(choice.address) === hostOf(remembered.address))
  if (byAddress >= 0) return byAddress
  return Math.max(0, choices.findIndex((choice) => choice.interface === remembered.interface))
}

export function rememberedInterface(): PairInterface | null {
  try {
    const stored = localStorage.getItem(PAIR_INTERFACE_KEY)
    return stored === null ? null : pairInterfaceSchema.parse(JSON.parse(stored))
  } catch {
    return null
  }
}

/** Keeps `choice` for the next pairing, unless browser storage refuses. */
export function rememberInterface(choice: PairInterface) {
  try {
    localStorage.setItem(PAIR_INTERFACE_KEY, JSON.stringify({ interface: choice.interface, address: choice.address }))
  } catch {}
}
