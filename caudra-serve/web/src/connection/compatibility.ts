import type { Feature } from "@/sessions/meta"

export const MINIMUM_SERVER_VERSION = "0.2.0-preview.17"
const UPDATE = "Update Caudra on the computer."
const RELEASE = /^(\d+)\.(\d+)\.(\d+)(?:-(preview)\.(\d+))?(?:\+[\w.-]+)?$/

/** Caudra publishes numbered previews followed by the stable release. */
function releaseParts(version: string): number[] | null {
  const match = RELEASE.exec(version)
  return match && [Number(match[1]), Number(match[2]), Number(match[3]), match[4] ? Number(match[5]) : Infinity]
}

const minimum = releaseParts(MINIMUM_SERVER_VERSION)!

export function versionNotice(version: string | undefined): string | null {
  const parts = version && releaseParts(version)
  if (!parts) return null
  const difference = parts.findIndex((part, index) => part !== minimum[index])
  return difference >= 0 && parts[difference]! < minimum[difference]!
    ? `This app needs Caudra ${MINIMUM_SERVER_VERSION} or later. The server is running ${version}. ${UPDATE}`
    : null
}

export function featureNotice(advertised: readonly string[], feature: Feature, label: string): string | null {
  return advertised.includes(feature) ? null : `This server is too old for ${label}. ${UPDATE}`
}
