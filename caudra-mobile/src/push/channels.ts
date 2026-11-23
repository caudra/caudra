import type { PushChannel } from "../../modules/push"

/** The user picks among several installed distributors, as none of them is the obvious one. */
export const ASK = "ask"

/**
 * The channel to register with when none was chosen by hand: the saved one while the phone still offers it, else the
 * one installed distributor, else Google. A distributor the user installed wins over Google, since installing one is
 * a choice.
 */
export function defaultChannel(channels: readonly PushChannel[]): PushChannel | typeof ASK | null {
  const saved = channels.find((channel) => channel.saved)
  if (saved) return saved
  const distributors = channels.filter((channel) => channel.kind === "unifiedpush")
  if (distributors.length > 1) return ASK
  return distributors[0] ?? channels.find((channel) => channel.kind === "google") ?? null
}

/** The `kind` a server stores with the subscription. */
export function subscriptionKind(channel: PushChannel | null): "fcm" | "unifiedpush" {
  return channel?.kind === "google" ? "fcm" : "unifiedpush"
}
