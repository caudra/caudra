# workcell-mcp-shell

`workcell-mcp-shell` implements Workcell's `shell` tool. It starts commands in a canonical workdir
beneath the configured root, applies immutable deny-first command policy, streams ordered output
chunks to a `ShellProgressSink`, applies command, time, and output bounds, and terminates process
groups on cancellation where supported. Policy denials carry actionable messages.

The crate does not sandbox commands. A command can change directories, use absolute paths, access the
network, and reach any resource visible to the process that embeds it.

## Verification

```bash
cargo clippy -p workcell-mcp-shell --all-targets -- -D warnings
cargo test -p workcell-mcp-shell
```
