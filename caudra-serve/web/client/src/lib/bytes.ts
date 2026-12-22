const BYTE_UNITS = [["gigabyte", 1024 ** 3], ["megabyte", 1024 ** 2], ["kilobyte", 1024], ["byte", 1]] as const
const BYTES = BYTE_UNITS.length - 1

/** `bytes` in the largest unit it fills, signed when `signed` and not zero. */
export function formatBytes(bytes: number, signed = false): string {
  const [unit, size] = BYTE_UNITS.find(([, size]) => Math.abs(bytes) >= size) ?? BYTE_UNITS[BYTES]
  return new Intl.NumberFormat(undefined, {
    style: "unit", unit, unitDisplay: unit === "byte" ? "long" : "short", maximumFractionDigits: unit === "byte" ? 0 : 1,
    signDisplay: signed ? "exceptZero" : "auto",
  }).format(bytes / size)
}
