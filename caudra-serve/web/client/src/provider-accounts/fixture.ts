import type { ProviderAccountPool } from "@/provider-accounts/api"

export const PROVIDER: ProviderAccountPool = {
  provider: "anthropic", name: "Anthropic", auto: true, overridden: false, switch_below: 5, prefer_below: 20,
  accounts: [{
    name: "work", kind: "subscription", state: "low", pinned: false, fallback: false, plan: "max", left_percent: 12,
    windows: [{ label: "5h", used_percent: 88, resets_at: "2026-11-18T15:00:00Z" }],
    observed_at: "2026-11-18T12:00:00Z", reading_age_secs: 90, rate_limited_until: null,
  }],
}
