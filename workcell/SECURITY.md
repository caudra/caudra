# Security Policy

## Reporting

Report suspected vulnerabilities privately through GitHub Security Advisories for
`caudra/caudra`. Do not open a public issue for an unpatched vulnerability or include live
credentials, private paths, or exploit data in public logs.

## Boundary

Workcell is a set of libraries that run inside the process that embeds them, which is Caudra. The
file and shell tools act with that process's operating-system identity, mounts, network, and
credentials. Workcell is not a sandbox. The embedding host owns authorization and isolation.

- The confining constructors (`FileToolGroup::new`, `ShellToolGroup::new`) confine file paths and
  the shell's starting workdir to a root. Shell commands can still reach anything the process can.
  The `_unconfined` constructors drop the path boundary, and the host then supplies the whole
  authorization layer.
- Preparation exposes the paths or command scopes the host can authorize before a mutation or a
  launch. It does not predict every later effect, such as what a launched command goes on to do. File mutation needs the `allow_write` constructor argument, and no tool argument
  can relax it.
- Outbound requests from the web tools go through `workcell-net`. It rejects non-public addresses
  unless the host allows them, pins DNS answers, validates every redirect, and bounds response
  bodies. A proxied request leaves address checks for a hostname to the proxy, so use a proxy that
  re-checks the resolved address before dialling.
- Source-icon lookup is off unless the host turns it on, and while off issues no icon requests.
- The `shell` tool passes the conventional proxy variables to every command, credentials included.
  Prefer a proxy that authorizes the source over one that requires a password in the URL.

## Known residual risks

- Shell command analysis is syntactic, not confinement. An allowed command may use absolute paths,
  change directories, use the network, run other executables, or interpret scripts that the visible
  command does not show.
- Shell output filtering changes what a model reads, not what ran. A rule can omit output a reader
  would have judged relevant. The unfiltered capture stays in the structured result.
- Filesystem authorization is path based and keeps a time-of-check to time-of-use window under
  malicious concurrent filesystem changes.
- Document, image, and PDF parsing and native source indexing run in process. Internal bounds reduce
  risk but do not replace process memory and CPU isolation.
- Credential-free Exa search sends queries outside the machine, and its results can hold inaccurate
  or malicious web content.
- The JavaScript runtime's isolation rests on WebAssembly memory safety, Wasmtime and Cranelift, and
  the poll and epoch limits. Wasmtime, Cranelift, and the QuickJS C sources bring third-party unsafe
  and native code. Workcell's own unsafe code lives in the guests and one host function: the
  JavaScript guest's `src/abi.rs` (`crates/js-guest`), the syntax guest's `src/exports.rs` and
  `src/allocator.rs` (`crates/syntax-guest`), and one `#[allow(unsafe_code)]` function in
  `crates/wasm-host`'s `src/lib.rs` that calls `Module::deserialize` on a module the build compiled
  with the same Wasmtime version. That artifact must only come from the build, never from a
  file or the network.
- The guest is isolated by what it is not given, not by a kernel boundary. A defect in Wasmtime or in
  Workcell's host functions could expose capability the design withholds. Do not rely on the
  JavaScript runtime as the only barrier protecting anything sensitive.
