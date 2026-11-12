import { expect, test } from "bun:test"

import { highlight } from "@/chat/highlight"

test.each(["cuda", "cu", "cuh"])("%p code blocks get C++ colors", async (language) => {
  const [line] = await highlight("__global__ void k() {}", language)
  expect(line.length).toBeGreaterThan(1)
})
