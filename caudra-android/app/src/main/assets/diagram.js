const deferredStyle = "data-pele-style"
const unsafeStyle = /url\(\s*(?!['"]?#)|@import|\\/i
const limit = 16 * 1024
const outputLimit = 1024 * 1024

function diagram({ source, width, colors, large }) {
  if (!DOMPurify.isSupported || source.length > limit) throw Error()
  const { svg } = pele.render(source, {
    idPrefix: "diagram", maxWidth: width, fontFamily: "sans-serif", fontSize: 16,
    links: false, images: false, limit, maxEdges: 500, outputLimit
  })
  if (svg.length > outputLimit) throw Error()
  const deferred = svg.replace(/<[^<>]*>/g, tag => tag.replace(/(\s)style="/g, `$1${deferredStyle}="`))
  const fragment = DOMPurify.sanitize(deferred, {
    USE_PROFILES: { svg: true, svgFilters: true },
    FORBID_TAGS: ["foreignObject", "a", "image", "use", "script", "style"],
    FORBID_ATTR: ["href", "xlink:href", "style"], RETURN_DOM_FRAGMENT: true
  })
  for (const element of fragment.querySelectorAll(`[${deferredStyle}]`)) {
    const style = element.getAttribute(deferredStyle)
    element.removeAttribute(deferredStyle)
    if (!unsafeStyle.test(style)) element.style.cssText = style
  }
  const node = fragment.firstElementChild
  if (!(node instanceof SVGSVGElement)) throw Error()
  for (const [key, color] of Object.entries(colors)) node.style.setProperty(`--pele-${key}`, color)
  const { width: w, height: h } = node.viewBox.baseVal
  if (!(w > 0 && h > 0)) throw Error()
  const scale = Math.min(large ? 6 : 3, (large ? 4096 : 1280) / Math.max(w, h), Math.sqrt((large ? 4194304 : 524288) / (w * h)))
  const canvas = document.createElement("canvas")
  canvas.width = Math.max(1, Math.floor(w * scale))
  canvas.height = Math.max(1, Math.floor(h * scale))
  node.style.removeProperty("max-width")
  node.style.removeProperty("height")
  node.setAttribute("width", canvas.width)
  node.setAttribute("height", canvas.height)
  const drawing = new XMLSerializer().serializeToString(node)
  if (drawing.length > outputLimit) throw Error()
  return { canvas, drawing }
}

async function raster(request) {
  const { canvas, drawing } = diagram(request)
  const image = new Image()
  const url = URL.createObjectURL(new Blob([drawing], { type: "image/svg+xml" }))
  try {
    image.src = url
    await image.decode()
    const context = canvas.getContext("2d")
    context.fillStyle = request.colors.bg
    context.fillRect(0, 0, canvas.width, canvas.height)
    context.drawImage(image, 0, 0)
    return canvas.toDataURL("image/png").split(",")[1]
  } finally {
    URL.revokeObjectURL(url)
  }
}

addEventListener("message", event => {
  if (event.source || event.ports.length !== 1) return
  const port = event.ports[0]
  port.onmessage = async ({ data }) => {
    try { port.postMessage(await raster(JSON.parse(data))) }
    catch { port.postMessage("") }
  }
  port.postMessage("ready")
}, { once: true })
