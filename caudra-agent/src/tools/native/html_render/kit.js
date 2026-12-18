(() => {
  const keys = ["background", "foreground", "muted", "muted-foreground", "primary",
    "primary-foreground", "border", "accent", "accent-foreground"]
  function validColor(value) {
    return typeof value === "string" && /^[\w\s#.,%()+/-]{1,128}$/.test(value) && CSS.supports("color", value)
  }
  addEventListener("message", ({ source, data }) => {
    if (source !== parent || data?.type !== "caudra:theme" || data.version !== 1 ||
        !["dark", "light"].includes(data.theme) || !keys.every(key => validColor(data.colors?.[key]))) return
    const root = document.documentElement
    root.dataset.theme = data.theme
    root.style.colorScheme = data.theme
    for (const key of keys) root.style.setProperty("--" + key, data.colors[key])
  })

  if (parent === window) return
  addEventListener("DOMContentLoaded", () => {
    let lastHeight, viewport = innerHeight
    addEventListener("resize", () => {
      requestAnimationFrame(() => requestAnimationFrame(() => { viewport = innerHeight }))
    })
    new ResizeObserver(() => {
      // Measure content, not documentElement.scrollHeight (at least the viewport).
      const height = Math.min(1200, Math.max(200, Math.ceil(document.body.getBoundingClientRect().bottom)))
      // A vh-based layout can grow on every acknowledgement from the host.
      if ((!lastHeight || viewport === innerHeight) && height !== lastHeight) {
        parent.postMessage({ type: "caudra:height", version: 1, height }, "*")
        lastHeight = height
      }
    }).observe(document.body)
  })
})()
