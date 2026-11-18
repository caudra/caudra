import { existsSync } from "node:fs"

import { corePrograms, web } from "./core-program"

// A core unit test has the same directory and stem as a shared .ts or .tsx
// implementation. Component (.test.tsx) and browser integration tests keep the DOM.
const tests = new Set<string>()
for (const { files } of corePrograms()) {
  for (const file of files) {
    const test = file.fileName.slice(web.length + 1).replace(/\.tsx?$/, ".test.ts")
    if (existsSync(`${web}/${test}`)) tests.add(test)
  }
}

function run(args: string[]) {
  const run = Bun.spawnSync([process.execPath, ...args], { cwd: web, stdio: ["inherit", "inherit", "inherit"] })
  if (run.exitCode !== 0) process.exit(run.exitCode ?? 1)
}

if (tests.size) run(["--config=bunfig.core.toml", "test", ...Array.from(tests, (file) => `./${file}`)])
run(["test", ...Array.from(tests, (file) => `--path-ignore-patterns=${file}`)])
