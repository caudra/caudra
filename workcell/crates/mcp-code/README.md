# workcell-mcp-code

`workcell-mcp-code` implements Workcell's `code` MCP tool. It runs a bounded JavaScript or
TypeScript snippet in a fresh QuickJS guest under wasmtime (`workcell-js-runtime`), returns the value
the snippet returns as JSON alongside its console output, and reports failures as a structured
outcome with guidance aimed at an agent.

## Isolation

Isolation is the absence of capability, not a kernel boundary. The guest imports a virtual clock, a
seeded random source and a `console` printer, and nothing else:

- There is no filesystem, network, environment, subprocess, `require`, or `import`.
- `Date.now()` returns the time the call started and stays there for the whole run. The timezone is
  UTC.
- Every call restores a fresh guest from one snapshot, so nothing crosses calls.

Bounds are constants and are never accepted as tool input: 64 KiB of source, a caller-selected
timeout capped at 30 seconds, the runtime's default limits (an interrupt-poll compute budget, 64 MiB
of linear memory, 30 seconds of guest wall time, a QuickJS stack limit), 256 KiB of captured output
per stream, and four runs at once. A limit stops the run uncatchably and the call reports it as
`limited`.

With type checking on (the default), the snippet is checked as strict TypeScript against the
ES2022 lib and a `console` declaration, then stripped to JavaScript. The checker restores a
snapshot of TypeScript, prepared at build time, once per process when the group is built. With type checking off, snippets are plain JavaScript and
only their syntax is checked before they run.

## Verification

```bash
cargo clippy -p workcell-mcp-code --all-targets --features mcp -- -D warnings
cargo nextest run -p workcell-mcp-code --features mcp
```

Building needs the guest artifacts: run `make js-guest` at the repository root once. Make targets
export `WORKCELL_JS_GUEST_WASM` and `WORKCELL_TYPESCRIPT_JS_GZ`; plain cargo needs them exported to
the files under `target/js-guest/`.

## License

Apache-2.0, consistent with the workspace.
