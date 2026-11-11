/** How this browser draws: on a GPU, on the CPU emulating one, or with no WebGL at all, which
 * mostly means the GPU is turned off or blocklisted. */
export type Gpu = "hardware" | "software" | "none"

/** What browsers name a GPU they emulate on the CPU, in lower case. */
export const SOFTWARE_RENDERERS = ["swiftshader", "llvmpipe", "softpipe", "microsoft basic render", "software"] as const
export const DEBUG_RENDERER_INFO = "WEBGL_debug_renderer_info"
/** `gl.RENDERER`, which Firefox answers with the GPU's name since it deprecated the extension. */
export const RENDERER = 0x1f01
const WEBGL_CONTEXT = "webgl2"
const LOSE_CONTEXT = "WEBGL_lose_context"

/** What the check reads off a WebGL context. */
export interface GpuProbe {
  getExtension(name: string): { UNMASKED_RENDERER_WEBGL: number } | null
  getParameter(name: number): unknown
}

/** `context` is any WebGL context the browser made, and `fast` whether it also made one with
 * `failIfMajorPerformanceCaveat`, which it refuses where it would draw on the CPU. A browser
 * that makes the fast one and names no GPU counts as having one. */
export function classifyGpu(context: GpuProbe | null, fast: boolean): Gpu {
  if (context === null) {
    return "none"
  }
  if (!fast) {
    return "software"
  }
  const info = context.getExtension(DEBUG_RENDERER_INFO)
  const names = [RENDERER, ...(info === null ? [] : [info.UNMASKED_RENDERER_WEBGL])].map((name) =>
    String(context.getParameter(name)).toLowerCase()
  )
  return names.some((gpu) => SOFTWARE_RENDERERS.some((software) => gpu.includes(software))) ? "software" : "hardware"
}

const webgl = (attributes?: WebGLContextAttributes) => document.createElement("canvas").getContext(WEBGL_CONTEXT, attributes)

function probeBrowser(): Gpu {
  const fast = webgl({ failIfMajorPerformanceCaveat: true })
  const context = fast ?? webgl()
  const gpu = classifyGpu(context, fast !== null)
  context?.getExtension(LOSE_CONTEXT)?.loseContext()
  return gpu
}

let probed: Gpu | null = null

/** How this page draws, checked the first time it is asked. */
export const pageGpu = (): Gpu => (probed ??= probeBrowser())
