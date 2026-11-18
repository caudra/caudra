/** How often a link pings while its terminal shows, and while it does not. */
export const PING_SEEN_MS = 1000
export const PING_UNSEEN_MS = 10_000
/** The gains RFC 6298 gives the smoothed round trip and its variation. */
const SRTT_GAIN = 1 / 8
const RTTVAR_GAIN = 1 / 4

/** A link's round trip to the server, smoothed as TCP does. */
export interface Rtt {
  srtt: number
  rttvar: number
}

/** `rtt` with one more measured round trip, or the first. */
export function sampled(rtt: Rtt | null, sample: number): Rtt {
  if (rtt === null) {
    return { srtt: sample, rttvar: sample / 2 }
  }
  return {
    srtt: (1 - SRTT_GAIN) * rtt.srtt + SRTT_GAIN * sample,
    rttvar: (1 - RTTVAR_GAIN) * rtt.rttvar + RTTVAR_GAIN * Math.abs(rtt.srtt - sample),
  }
}
