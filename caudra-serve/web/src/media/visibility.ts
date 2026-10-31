import { useEffect, useRef, useState } from "react"

export function useNearMedia() {
  const ref = useRef<HTMLDivElement>(null)
  const [near, setNear] = useState(false)
  useEffect(() => {
    const element = ref.current
    if (!element) return
    const observer = new IntersectionObserver(([entry]) => setNear(entry.isIntersecting), {
      rootMargin: "600px"
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [])
  return { ref, near }
}
