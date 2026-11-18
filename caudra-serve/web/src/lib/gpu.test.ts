import { expect, test } from "bun:test"

import { classifyGpu, DEBUG_RENDERER_INFO, RENDERER, type GpuProbe } from "#web/lib/gpu"

/** The parameter the fake context answers with its GPU's unmasked name. */
const UNMASKED_RENDERER = 0x9246
/** What Chrome answers for `gl.RENDERER`. */
const MASKED = "WebKit WebGL"

/** A WebGL context that names `unmasked` through the debug extension, which it lacks when
 * `unmasked` is null, and `renderer` through `gl.RENDERER`. */
function context(unmasked: string | null, renderer = MASKED): GpuProbe {
  return {
    getExtension: (name) => (name === DEBUG_RENDERER_INFO && unmasked !== null ? { UNMASKED_RENDERER_WEBGL: UNMASKED_RENDERER } : null),
    getParameter: (name) => (name === UNMASKED_RENDERER ? unmasked : name === RENDERER ? renderer : null),
  }
}

test.each([
  "ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (Subzero) (0x0000C0DE)), SwiftShader driver)",
  "llvmpipe (LLVM 15.0.7, 256 bits)",
  "softpipe",
  "ANGLE (Microsoft, Microsoft Basic Render Driver Direct3D11 vs_5_0 ps_5_0, D3D11)",
  "Software Rasterizer",
])("%p draws on the CPU", (gpu) => {
  expect(classifyGpu(context(gpu), true)).toBe("software")
})

test.each([
  "ANGLE (NVIDIA, NVIDIA GeForce RTX 3080 Direct3D11 vs_5_0 ps_5_0, D3D11)",
  "Apple M2",
  "Mesa Intel(R) UHD Graphics 620 (KBL GT2)",
  "AMD Radeon RX 6800 XT (radeonsi, navi21, LLVM 15.0.7, DRM 3.49)",
])("%p is a GPU", (gpu) => {
  expect(classifyGpu(context(gpu), true)).toBe("hardware")
})

test("a browser that names its GPU only through gl.RENDERER is read there", () => {
  expect(classifyGpu(context(null, "llvmpipe, or similar"), true)).toBe("software")
})

test("a browser that refuses a context without a performance caveat draws on the CPU, whatever it names", () => {
  expect(classifyGpu(context(null), false)).toBe("software")
})

test("a browser that names no GPU and makes a fast context has one", () => {
  expect(classifyGpu(context(null, "Apple GPU"), true)).toBe("hardware")
})

test("a browser with no WebGL context has no GPU to draw on", () => {
  expect(classifyGpu(null, false)).toBe("none")
})
