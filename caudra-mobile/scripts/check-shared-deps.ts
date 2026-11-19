import { join } from "node:path"

const SHARED = ["zod", "zustand", "@agentclientprotocol/sdk", "comark"]
const LOCKS = { mobile: join(import.meta.dir, "../bun.lock"), web: join(import.meta.dir, "../../caudra-serve/web/bun.lock") }

function resolved(lock: string, name: string): string | undefined {
  const escaped = name.replace(/[/.]/g, "\\$&")
  return lock.match(new RegExp(`\\n\\s*"${escaped}": \\["${escaped}@([^"]+)"`))?.[1]
}

const [mobile, web] = await Promise.all([Bun.file(LOCKS.mobile).text(), Bun.file(LOCKS.web).text()])
const mismatches = SHARED.flatMap((name) => {
  const versions = { mobile: resolved(mobile, name), web: resolved(web, name) }
  return versions.mobile && versions.mobile === versions.web ? [] : [`${name}: mobile ${versions.mobile ?? "missing"}, web ${versions.web ?? "missing"}`]
})

if (mismatches.length > 0) {
  console.error(`The app and the web must resolve the same version of each shared package:\n  ${mismatches.join("\n  ")}`)
  process.exit(1)
}
console.log(`Shared packages match: ${SHARED.join(", ")}`)
