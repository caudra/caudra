import { useEffect, useRef, useState } from "react"

const IMAGE_TYPES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"])
const MAX_BASE64_CHARS = 4 * 1024 * 1024
const THUMBNAIL_WIDTH = 320

export function ImageThumbnail({
  data,
  mimeType,
  alt
}: {
  data: string
  mimeType: string
  alt: string
}) {
  const canvas = useRef<HTMLCanvasElement>(null)
  const [error, setError] = useState(false)
  useEffect(() => {
    let current = true
    setError(false)
    if (!IMAGE_TYPES.has(mimeType) || data.length > MAX_BASE64_CHARS) {
      setError(true)
      return
    }
    void Promise.resolve()
      .then(async () => {
        const bytes = Uint8Array.from(atob(data), (character) => character.charCodeAt(0))
        const bitmap = await createImageBitmap(new Blob([bytes], { type: mimeType }), {
          resizeWidth: THUMBNAIL_WIDTH
        })
        try {
          if (!current || !canvas.current) return
          canvas.current.width = bitmap.width
          canvas.current.height = bitmap.height
          canvas.current.getContext("2d")?.drawImage(bitmap, 0, 0)
        } finally {
          bitmap.close()
        }
      })
      .catch(() => {
        if (current) setError(true)
      })
    return () => {
      current = false
    }
  }, [data, mimeType])
  return error ? (
    <p>Image preview unavailable.</p>
  ) : (
    <canvas
      ref={canvas}
      role="img"
      aria-label={alt}
      className="max-h-64 max-w-full rounded-md object-contain"
    />
  )
}
