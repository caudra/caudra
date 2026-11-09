/** The largest input frame the server takes. */
export const MAX_INPUT_BYTES = 64 * 1024
/** The most input one frame carries, which leaves room for the tag every
 * frame starts with. */
export const MAX_INPUT_BODY = MAX_INPUT_BYTES - 1
/** The most input a link keeps until the server says the shell got it. */
export const MAX_PENDING_INPUT = 64 * 1024
/** How long input waits for a socket before the link drops it. */
export const PENDING_INPUT_TTL_MS = 60_000
/** The number of a link's first input. The server counts from zero, so it
 * takes only inputs past it. */
export const FIRST_INPUT = 1

/** One input frame the server has not said the shell got. */
export interface PendingInput {
  seq: number
  body: Uint8Array<ArrayBuffer>
  /** When it was typed. */
  at: number
  sent: boolean
}

/** `input` in frames the server takes. */
export function inputFrames(input: Uint8Array<ArrayBuffer>): Uint8Array<ArrayBuffer>[] {
  const frames: Uint8Array<ArrayBuffer>[] = []
  for (let at = 0; at < input.length; at += MAX_INPUT_BODY) {
    frames.push(input.subarray(at, at + MAX_INPUT_BODY))
  }
  return frames
}

/**
 * A link's input from the oldest the server has not acknowledged, numbered
 * in the order it goes to the shell. Input typed without a socket waits here
 * up to [`MAX_PENDING_INPUT`] and [`PENDING_INPUT_TTL_MS`]. Sent input stays
 * until acknowledged, the oldest going first past the cap, so a socket that
 * drops can resend it. What it keeps is always a run of numbers, so a socket
 * names its first input and counts on from there.
 */
export class InputQueue {
  private next = FIRST_INPUT
  private kept: PendingInput[] = []
  private bytes = 0

  /** The number of the first input a socket that opens now sends. */
  get first(): number {
    return this.kept[0]?.seq ?? this.next
  }

  get pending(): readonly PendingInput[] {
    return this.kept
  }

  /** Numbers `input`'s frames as the next inputs and returns them, or
   * `null`, keeping none of it, for unsent input past the cap. */
  take(input: Uint8Array<ArrayBuffer>, at: number, sent: boolean): PendingInput[] | null {
    if (!sent && this.bytes + input.length > MAX_PENDING_INPUT) {
      return null
    }
    const taken = inputFrames(input).map((body) => ({ seq: this.next++, body, at, sent }))
    this.kept.push(...taken)
    this.bytes += input.length
    while (this.bytes > MAX_PENDING_INPUT) {
      this.dropFirst()
    }
    return taken
  }

  /** The shell got every input up to `seq`. */
  acked(seq: number) {
    while (this.kept[0] !== undefined && this.kept[0].seq <= seq) {
      this.dropFirst()
    }
  }

  /** Drops input typed before `now` less [`PENDING_INPUT_TTL_MS`], and says
   * whether any of it never went out. */
  expire(now: number): boolean {
    let unsent = false
    while (this.kept[0] !== undefined && now - this.kept[0].at > PENDING_INPUT_TTL_MS) {
      unsent ||= !this.kept[0].sent
      this.dropFirst()
    }
    return unsent
  }

  /** Every kept input went out on the socket that opened. */
  sentAll() {
    for (const input of this.kept) {
      input.sent = true
    }
  }

  private dropFirst() {
    this.bytes -= this.kept.shift()?.body.length ?? 0
  }
}
