import { pageGpu, type Gpu } from "#web/lib/gpu"

export type Renderer = "webgl" | "dom"

/** WebGL on a GPU. The DOM renderer where WebGL is missing or emulated on the CPU, where it is
 * the slower of the two. */
export const rendererFor = (gpu: Gpu): Renderer => (gpu === "hardware" ? "webgl" : "dom")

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

/** Every terminal on the page draws with the renderer this chose. */
export const pageRenderer = rendererChoice(() => rendererFor(pageGpu()))
