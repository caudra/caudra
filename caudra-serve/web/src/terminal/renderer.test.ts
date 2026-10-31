import { expect, test } from "bun:test"

import { chooseRenderer, DEBUG_RENDERER_INFO, rendererChoice, type Renderer, type RendererProbe } from "@/terminal/renderer"

/** The parameter the fake context answers with its GPU's name. */
const UNMASKED_RENDERER = 0x9246

/** A WebGL context that names `gpu`, or hides it when `gpu` is null. */
function context(gpu: string | null): RendererProbe {
  return {
    getExtension: (name) => (name === DEBUG_RENDERER_INFO && gpu !== null ? { UNMASKED_RENDERER_WEBGL: UNMASKED_RENDERER } : null),
    getParameter: (name) => (name === UNMASKED_RENDERER ? gpu : null),
  }
}

test.each([
  "ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (Subzero) (0x0000C0DE)), SwiftShader driver)",
  "llvmpipe (LLVM 15.0.7, 256 bits)",
  "softpipe",
  "ANGLE (Microsoft, Microsoft Basic Render Driver Direct3D11 vs_5_0 ps_5_0, D3D11)",
  "Software Rasterizer",
])("%p draws on the CPU, so terminals use the DOM renderer", (gpu) => {
  expect(chooseRenderer(context(gpu))).toBe("dom")
})

test.each([
  "ANGLE (NVIDIA, NVIDIA GeForce RTX 3080 Direct3D11 vs_5_0 ps_5_0, D3D11)",
  "Apple M2",
  "Mesa Intel(R) UHD Graphics 620 (KBL GT2)",
  "AMD Radeon RX 6800 XT (radeonsi, navi21, LLVM 15.0.7, DRM 3.49)",
])("%p is a GPU, so terminals use WebGL", (gpu) => {
  expect(chooseRenderer(context(gpu))).toBe("webgl")
})

test("a browser that does not name its GPU keeps WebGL", () => {
  expect(chooseRenderer(context(null))).toBe("webgl")
})

test("a browser with no WebGL context uses the DOM renderer", () => {
  expect(chooseRenderer(null)).toBe("dom")
})

test("the page chooses once, and every terminal after WebGL failed uses the DOM renderer", () => {
  const probed: Renderer[] = []
  const choice = rendererChoice(() => {
    probed.push("webgl")
    return "webgl"
  })

  const first = choice.current()
  const second = choice.current()
  choice.failed()

  expect([first, second, choice.current()]).toEqual(["webgl", "webgl", "dom"])
  expect(probed).toHaveLength(1)
})
