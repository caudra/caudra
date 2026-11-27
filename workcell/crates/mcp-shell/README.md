# workcell-mcp-shell

`workcell-mcp-shell` implements Workcell's `shell` tool. It starts commands in a canonical workdir
beneath the configured root, applies immutable deny-first command policy, streams ordered output
chunks to a `ShellProgressSink`, applies command, time, and output bounds, and terminates process
groups on cancellation where supported. Policy denials carry actionable messages.

The MCP adapter lives in `workcell-mcp` (`src/adapters/shell.rs`). It turns calls and their argument
errors into MCP tool results and publishes each chunk as an MCP progress notification, with a bounded
single-line message whose terminal controls and bidirectional formatting characters are escaped. The
exact text stays in the notification metadata.

The crate does not sandbox commands. A command can change directories, use absolute paths, access the
network, and reach any resource visible to the server process. Deploy Workcell inside the operating
system boundary intended for shell execution.

## Verification

```bash
cargo clippy -p workcell-mcp-shell --all-targets -- -D warnings
cargo test -p workcell-mcp-shell
```
