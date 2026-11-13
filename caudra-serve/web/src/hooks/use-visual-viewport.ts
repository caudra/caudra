import { useEffect } from "react"

// Below this visible height an on-screen keyboard is open (or the phone is in landscape), so the
// chat header gives its rows to the timeline while the composer has focus.
const SHORT_VIEWPORT_PX = 600

export function useVisualViewport() {
  useEffect(() => {
    const viewport = window.visualViewport
    if (!viewport) return
    const update = () => {
      if (viewport.scale !== 1) return
      document.documentElement.style.setProperty("--viewport-height", `${viewport.height}px`)
      document.documentElement.style.setProperty("--viewport-top", `${viewport.offsetTop}px`)
      // How far the keyboard covers the layout viewport, where `bottom: 0` lands. iOS keeps that
      // viewport behind its keyboard; Android resizes it, so the inset stays 0 there.
      const covered = document.documentElement.clientHeight - viewport.offsetTop - viewport.height
      document.documentElement.style.setProperty("--keyboard-inset", `${Math.max(0, covered)}px`)
      document.documentElement.toggleAttribute(
        "data-short-viewport",
        viewport.height < SHORT_VIEWPORT_PX
      )
    }
    update()
    viewport.addEventListener("resize", update)
    viewport.addEventListener("scroll", update)
    return () => {
      viewport.removeEventListener("resize", update)
      viewport.removeEventListener("scroll", update)
      document.documentElement.style.removeProperty("--viewport-height")
      document.documentElement.style.removeProperty("--viewport-top")
      document.documentElement.style.removeProperty("--keyboard-inset")
      document.documentElement.removeAttribute("data-short-viewport")
    }
  }, [])
}
