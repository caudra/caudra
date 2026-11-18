import type { Capabilities } from "@/integrations/schema"

type Names = Pick<Capabilities, "change_request_noun" | "change_request_short_noun" | "change_request_sigil">
export function requestNames(capabilities?: Names | null) {
  return {
    noun: capabilities?.change_request_noun ?? "change request",
    short: capabilities?.change_request_short_noun ?? "CR",
    sigil: capabilities?.change_request_sigil ?? "#",
  }
}
