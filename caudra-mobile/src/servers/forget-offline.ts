import type { AppStore } from "@/store"
import type { ServerFiles } from "~/servers/server-files"

const SIGNED_OUT = "signed-out"

/** Forgets what the app keeps of the server offline once it signs this device
 * out, as a revoke from the computer does: the files, as signing out here
 * deletes them, and their copies in memory. Only the server refusing the
 * device counts, never a connection it cannot reach. */
export function forgetWhenSignedOut(store: AppStore, files: Pick<ServerFiles, "wipe">) {
  store.subscribe((state, previous) => {
    if (state.connection !== SIGNED_OUT || previous.connection === SIGNED_OUT) return
    files.wipe()
    state.forgetOffline()
  })
}
