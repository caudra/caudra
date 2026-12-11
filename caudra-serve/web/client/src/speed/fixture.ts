import { SPEED_PARAMETERS, type SpeedEndpoint, type SpeedPoint } from "@/speed/api"

export const speedPoint: SpeedPoint = {
  at_ms: 1700000000000, outcome: "completed", purpose: "chat", effort: null, buffered: false, in_flight: 1,
  reasoning: 0, responses: 1, visible_span_s: 1.05, uncached: 100, cached: 250, context: 350, decode_context: 361, output: 22, ttft_s: 0.75, decode_tps: 20, total_s: 1.85, predicted_total_s: 2,
}
export const speedEndpoint: SpeedEndpoint = {
  id: 12, kind: "chat", provider: "local", origin: "http://localhost:9000", model: "test-model", fast: false, local: true,
  last_used_ms: speedPoint.at_ms, samples: 1, status: "measured", buffered: false, decodes: true, confidence: 0.8, effective_samples: 1, reference_context: 350, reference_reasoning: 0,
  theta: { overhead: 0.2, prefill: 0.002, prefill_context: 0.001, cached: 0.0001, decode: 0.05, decode_context: 0.005, reasoning: 0.05, queue: 0, shared_decode: 0 },
  spread: { p10: 0.8, p90: 1.4 }, reasoning_spread: { p10: 0.6, p90: 1.9 }, bytes_per_token: 4, rates: { prefill_tps: 300, decode_tps: 42 }, ttft_s: 0.65,
  covariance: Array.from({ length: SPEED_PARAMETERS }, (_, i) => Array.from({ length: SPEED_PARAMETERS }, (_, j) => i === j ? 1e-6 : 0)),
  bands: { prefill_tps: { low: 285, high: 315 }, decode_tps: { low: 38, high: 47 }, overhead_s: { low: 0.1, high: 0.4 }, ttft_s: { low: 0.55, high: 0.77 } },
}
export const decisionEndpoint: SpeedEndpoint = {
  ...speedEndpoint, id: 13, kind: "decision", decodes: false,
  rates: { prefill_tps: 310, decode_tps: null }, ttft_s: 0.4,
  bands: { prefill_tps: { low: 120, high: 900 }, decode_tps: null, overhead_s: { low: 0.15, high: 0.27 }, ttft_s: { low: 0.3, high: 0.55 } },
}
export const decisionPoint: SpeedPoint = {
  ...speedPoint, purpose: "decision", visible_span_s: null, decode_tps: null, ttft_s: null, total_s: 0.4, predicted_total_s: 0.5, in_flight: 2,
}
