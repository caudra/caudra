import { relative } from "node:path"

import { core, web } from "./core-program"

const CORE = relative(web, core)
const COMPILED = "**/*.compiled.test.tsx"

function run(args: string[]) {
  const run = Bun.spawnSync([process.execPath, ...args], { cwd: web, stdio: ["inherit", "inherit", "inherit"] })
  if (run.exitCode !== 0) process.exit(run.exitCode ?? 1)
}

// The shared core's tests run without the DOM, as the app runs that code; the rest keep it.
run(["--config=bunfig.core.toml", "test", `./${CORE}/`])
run(["test", `--path-ignore-patterns=${CORE}/**`, `--path-ignore-patterns=${COMPILED}`])
// Tests of what the React Compiler memoizes load it as a Bun plugin, which changes when lazy imports
// settle for every file after it, so they run on their own.
run(["test", ".compiled.test."])
