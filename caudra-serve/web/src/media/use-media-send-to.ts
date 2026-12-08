import { useMemo } from "react"

import { mediaKey, type MediaItem } from "@/media/model"
import { MADE_THIS, type Linked } from "@/sessions/send-to"
import type { Source } from "@/sessions/source"
import { useSendTo, type SendTo } from "#web/sessions/use-send-to"
import { useMediaSession } from "./context"

const NOT_LINKED: readonly Linked[] = []

/** Where what a viewer of `item` adds goes: `source` names the file it shows, else the item does,
 * and the session whose chat shows the item ranks first. */
export function useMediaSendTo(item: MediaItem, source?: Source): SendTo {
  const session = useMediaSession()
  const linked = useMemo(() => (session === undefined ? NOT_LINKED : [{ id: session, reason: MADE_THIS }]), [session])
  return useSendTo(source ?? { kind: "other", key: `media:${mediaKey(item)}` }, linked)
}
