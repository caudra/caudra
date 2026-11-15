import { z } from "zod"

import { signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store/shell"

export const CONNECT_PATH = "/api/connect"
export const CONNECT_DISABLE_PATH = `${CONNECT_PATH}/disable`

export const connectStatusSchema = z.object({
  state: z.enum(["unavailable", "off", "registering", "connecting", "online"]),
  relay: z.string().nullable(),
  host: z.string().nullable(),
  certificate_valid_until: z.number().int().nonnegative().nullable(),
  tunnel_error: z.string().nullable(),
  certificate_error: z.string().nullable(),
})

export type ConnectStatus = z.infer<typeof connectStatusSchema>
export type ConnectAction = "enable" | "disable" | "forget"

export function connectApi(fetch: Fetch, storage: TokenStorage) {
  const send = signedIn(fetch, storage)
  async function call(path: string, method: string) {
    return connectStatusSchema.parse(await (await send(path, { method })).json())
  }
  return {
    status: () => call(CONNECT_PATH, "GET"),
    change: (action: ConnectAction) => call(
      action === "disable" ? CONNECT_DISABLE_PATH : CONNECT_PATH,
      action === "forget" ? "DELETE" : "POST"
    ),
  }
}
