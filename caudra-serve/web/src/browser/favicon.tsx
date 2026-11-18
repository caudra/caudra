import { useEffect, useRef, useState } from "react"
import { GlobeIcon } from "lucide-react"

import { fromBase64 } from "@/lib/base64"

const MAX_ICON_BYTES = 65_536
const MAX_DATA_URL_LENGTH = 90_000
const ICON_PIXELS = 32
const RASTER_DATA =
  /^data:(image\/(?:png|x-icon|vnd\.microsoft\.icon|gif|jpeg|webp));base64,([A-Za-z0-9+/]*={0,2})$/i

export function faviconBlob(source: string | null): Blob | null {
  if (!source || source.length >= MAX_DATA_URL_LENGTH) return null
  const match = source.match(RASTER_DATA)
  if (!match) return null
  try {
    const bytes = fromBase64(match[2])
    if (!bytes.length || bytes.length > MAX_ICON_BYTES) return null
    return new Blob([bytes], {
      type: match[1].toLowerCase()
    })
  } catch {
    return null
  }
}

export function Favicon({ source }: { source: string | null }) {
  const canvas = useRef<HTMLCanvasElement>(null)
  const [loaded, setLoaded] = useState<string | null>(null)
  useEffect(() => {
    const blob = faviconBlob(source)
    if (!blob) return
    let disposed = false
    void createImageBitmap(blob, { resizeWidth: ICON_PIXELS, resizeHeight: ICON_PIXELS })
      .then((bitmap) => {
        if (!disposed) {
          const context = canvas.current?.getContext("2d")
          context?.clearRect(0, 0, ICON_PIXELS, ICON_PIXELS)
          context?.drawImage(bitmap, 0, 0)
          setLoaded(source)
        }
        bitmap.close()
      })
      .catch(() => {})
    return () => {
      disposed = true
    }
  }, [source])
  const visible = !!source && loaded === source
  return (
    <>
      <canvas
        ref={canvas}
        width={ICON_PIXELS}
        height={ICON_PIXELS}
        aria-hidden
        className={visible ? "size-4 shrink-0" : "hidden"}
      />
      {!visible && <GlobeIcon />}
    </>
  )
}
