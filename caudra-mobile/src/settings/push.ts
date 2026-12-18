import { Platform } from "react-native"
import { useStore } from "zustand"

import { usePush } from "~/push/provider"
import type { PushStatus } from "~/push/registration"
import { serverPushSummary } from "~/settings/summary"
import { applePush, push } from "../../modules/push"

/** Whether this platform has a push module: UnifiedPush on Android, APNs on iOS. */
export const SUPPORTED = !!(push ?? applePush)
export const NOT_SUPPORTED = "Push is not available on this platform yet."
const STATUS: Record<PushStatus, string> = {
  off: "Notifications off",
  starting: "Registering with the push service…",
  on: "Notifications on",
  unavailable: "Push could not start on this server. Check its output, then restart caudra serve.",
  permission: Platform.select({
    ios: "Notifications are blocked. Allow them in iOS Settings, then try again.",
    default: "Notifications are blocked or no push service was selected. Check Android settings, then try again.",
  }),
  error: "Push registration failed",
}

/** Paired server `id`'s push registration, what to tell about it, and its one-line summary. */
export function useServerPush(id: string) {
  const manager = usePush()
  const allowed = useStore(manager.device, (device) => device.allowed)
  const registration = manager.registration(id)
  const state = useStore(registration.state)
  const notice = !SUPPORTED ? NOT_SUPPORTED : !allowed && state.enabled ? STATUS.permission : state.detail ?? STATUS[state.status]
  const summary = serverPushSummary({ supported: SUPPORTED, allowed, enabled: state.enabled === true, status: state.status })
  return { manager, registration, state, allowed, notice, summary }
}
