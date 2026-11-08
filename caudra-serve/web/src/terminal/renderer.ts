export type Renderer = "webgl" | "dom"

/** What browsers name a GPU they emulate on the CPU, in lower case. WebGL
 * drawn there is slower than the DOM renderer. */
export const SOFTWARE_RENDERERS = ["swiftshader", "llvmpipe", "softpipe", "microsoft basic render", "software"] as const
export const DEBUG_RENDERER_INFO = "WEBGL_debug_renderer_info"
/** xterm's WebGL renderer draws with WebGL 2. */
const WEBGL_CONTEXT = "webgl2"
const LOSE_CONTEXT = "WEBGL_lose_context"

/** What the choice reads off a WebGL context. */
export interface RendererProbe {
  getExtension(name: string): { UNMASKED_RENDERER_WEBGL: number } | null
  getParameter(name: number): unknown
}

/** WebGL on a GPU, and on a browser that does not say which GPU it has. The
 * DOM renderer where WebGL is missing or emulated on the CPU. */
export function chooseRenderer(probe: RendererProbe | null): Renderer {
  if (probe === null) {
    return "dom"
  }
  const info = probe.getExtension(DEBUG_RENDERER_INFO)
  if (info === null) {
    return "webgl"
  }
  const gpu = String(probe.getParameter(info.UNMASKED_RENDERER_WEBGL)).toLowerCase()
  return SOFTWARE_RENDERERS.some((name) => gpu.includes(name)) ? "dom" : "webgl"
}

export interface RendererChoice {
  /** The one choice, made when it is first asked for. */
  current: () => Renderer
  /** WebGL failed, so terminals opened from now on use the DOM renderer. */
  failed: () => void
}

export function rendererChoice(probe: () => Renderer): RendererChoice {
  let chosen: Renderer | null = null
  return {
    current: () => (chosen ??= probe()),
    failed: () => {
      chosen = "dom"
    },
  }
}

function probeBrowser(): Renderer {
  const context = document.createElement("canvas").getContext(WEBGL_CONTEXT)
  const renderer = chooseRenderer(context)
  context?.getExtension(LOSE_CONTEXT)?.loseContext()
  return renderer
}

/** Every terminal on the page draws with the renderer this chose. */
export const pageRenderer = rendererChoice(probeBrowser)
