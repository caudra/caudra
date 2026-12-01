import { useEffect, useMemo, useRef, useState } from "react"

import { useResolvedTheme } from "#web/components/theme"
import { cyrb53 } from "@/lib/hash"
import type { Skeleton } from "@/sheet/draft"
import { CARD_PIXELS, draftPicture, pictureKey, usePicture } from "./drawing-render"

const DRAFT_PREFIX = "draft:"

/** A picture of the elements `skeletons` describe, alone, drawn again only once they change, which
 * keeps showing the last picture until the next one loads, and shows none while they do not draw. */
export default function DrawingDraftPicture({ skeletons, alt }: { skeletons: readonly Skeleton[]; alt: string }) {
  const theme = useResolvedTheme()
  const hash = useMemo(() => `${DRAFT_PREFIX}${cyrb53(JSON.stringify(skeletons))}`, [skeletons])
  const key = pictureKey(hash, { theme, pixels: CARD_PIXELS })
  const next = usePicture(key)
  const [shownKey, setShownKey] = useState<string | null>(null)
  const shown = usePicture(shownKey)
  const drawn = useRef(skeletons)
  drawn.current = skeletons
  useEffect(() => {
    if (next !== undefined) return
    const controller = new AbortController()
    draftPicture(hash, drawn.current, { theme, pixels: CARD_PIXELS }, controller.signal).catch(() => undefined)
    return () => controller.abort()
  }, [hash, theme, next])
  return (
    <>
      {shown !== undefined && <img src={shown} alt={alt} decoding="async" draggable={false} />}
      {next !== undefined && key !== shownKey && <img src={next} alt="" hidden onLoad={() => setShownKey(key)} />}
    </>
  )
}
