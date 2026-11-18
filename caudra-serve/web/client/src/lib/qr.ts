import { z } from "zod"

/** A QR code the server encoded: `size` modules a side, without the quiet
 * zone, and SVG path data that fills the dark ones. */
export const qrSchema = z.object({ size: z.number().int().positive(), path: z.string() })

export type Qr = z.infer<typeof qrSchema>
