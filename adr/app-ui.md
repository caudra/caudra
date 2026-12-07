# App UI: publish TSX, serve modules

Status: proposed, December 2026. Scope: optional web UI for agent-authored apps. Tool execution and durable state stay outside the frame.

## 1. Decision

Publish `ui/index.tsx` (default component) and its sibling modules as ES2022 JavaScript. Mount them with one production React instance and a versioned `@caudra/app-ui` kit. Use a URL-backed, opaque-origin iframe. No `srcdoc`, browser compiler, `new Function`, CDN or device token. The Executor design makes more npm packages and arbitrary utilities available immediately, at the cost of runtime compilation and a weaker style policy.

## 2. What the spike measured

Linux x86-64, Threadripper 1950X, Bun 1.4.5, React/DOM 19.3.1, Tailwind 4.3.3. Sizes in **bytes**. Gzip is level 9 per file, excluding HTML, headers and the app's own modules.

| Browser payload | Raw | Gzip |
| --- | ---: | ---: |
| React, JSX runtime, DOM client, split shared chunks, Card + Button | 221,323 | 70,025 |
| Prebuilt CSS: native tokens, preflight, kit and sample utility list | 9,894 | 2,707 |
| **Selected total** | **231,217** | **72,732** |
| Alternative CSS: also scan the app's two TSX files | 10,031 | 2,745 |
| Alternative `@tailwindcss/browser` script alone | 282,289 | 73,981 |

**Publish time.** Workcell's actual QuickJS/Wasmtime checker image ran `ts.transpileModule` with `fileName: "*.tsx"`, `jsx: ReactJSX`, `module: ESNext`, no snippet wrapper. A cold checker plus image took 312 ms. Median of seven fresh guest instances per file, including restore, emit and result decoding, excluding disk I/O: **109 ms** for the 124-byte greeting, **117 ms** for the 325-byte entry, **475 ms** for a 6,146-byte table. Malformed JSX produced diagnostics. The compiler never evaluated the app. A new Rust checker method is needed because `strip` hardcodes the snippet wrapper; no new compiler or Wasm ABI is needed.

**Type checks.** TS 5.9.3 successfully checked the fixture, including the `.js` import resolving to `.tsx`, with real React, JSX runtime, `csstype`, DOM and kit declarations. Cold host `tsc`: 9.02 s, 146,412 KiB reported by TS; `skipLibCheck`: 2.68 s, 98,240 KiB. These are not guest measurements. The existing guest language service wraps `/snippet.ts` in an async function, has no DOM lib and no package resolver. Defer semantic checks: a separate virtual TSX project, packaged declaration graph and guest memory/time benchmarks are needed. Transpile diagnostics catch syntax, not bad prop types.

**Modules and CSP.** Chromium 156 rendered `mount.js → ui/index.js → ./greeting.js` from the guest output. A nonced import map resolved `react`, `react/jsx-runtime`, `react-dom/client` and `@caudra/app-ui`. Hooks, both CSS themes and a fixture `window.caudra.call("greet", {})` worked. Omitting the map nonce blocked the map. Omitting asset CORS broke loading: the request origin is `null`, even on the same server. A nonce-only script policy worked, as did `'self'` with an unnonced external bootstrap and a nonced map. Neither confines scripts to the asset path.

Use the tested pair of enforced CSPs (`P` = absolute, trailing-slash asset capability prefix, no redirects):

```
sandbox allow-scripts allow-forms; default-src 'none'; script-src 'nonce-N' P; style-src P; connect-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'
script-src 'sha256-H' P
```

`N` is fresh per response; `H` hashes the exact import map text. The second policy restricts external scripts to the file route independently of the nonce. Serve manifest entries only, with JS/CSS MIME types, `nosniff`, no credentials and `Access-Control-Allow-Origin: *` **only on these read-only assets**. CORS is not authorization. Set `Referrer-Policy: no-referrer` and `Cache-Control: no-store` on private responses. Mirror the sandbox in the parent iframe attribute. No inline styles or JS eval are required.

**Classes.** Shared CSS cannot predict arbitrary app classes. The fixture's `p-4` worked in the curated build, `tracking-[.123em]` only in the scanned build. Tailwind CLI scanning took 0.69 s including process start on this host. It still needs complete literal candidates, not interpolated class fragments. A publish-time compiler could emit per-version CSS, but requires distributing a compiler/scanner and bounding inputs, output and imports; never run app-supplied Tailwind plugins/config. The browser package observed DOM classes, then wrote a non-nonced `<style>`: Chromium blocked the resulting CSS. Enabling inline **styles** in the control applied it without JS eval. Ship a documented list of layout, spacing, text and responsive variants in Phase 3; defer free-form utilities until there is demand for a bounded offline publish compiler.

## 3. Phase 3 implementation

1. **Compiler and publisher.** Add `Checker::transpile_tsx(path, source, progress) -> Result<ModuleEmit, Error>` (`js` or file/line/column diagnostics). Reuse the TypeScript image and checker budgets; no new guest-to-host calls. Bound file count, input/output bytes and total time. Publish atomically only after validating the entry, import/export graph and canonical paths. Require explicit relative `.js` specifiers; reject missing targets, absolute URLs, nonliteral dynamic imports and non-kit packages. Key immutable outputs by app revision and compiler/runtime ABI.
2. **Serve.** Authenticated `POST /api/apps/{id}/versions/{v}/frame-ticket`; single-use `GET /apps/frame/{ticket}`; read-only `GET /apps/files/{cap}/{path}` for that revision's compiled modules and approved shared assets. A redeemed document ticket cannot authorize its subrequests: mint a distinct expiring, revocable asset capability as a **path** segment (query parameters do not propagate to imports). Follow `media.rs` ticket scope and `browser/dom.rs` frame headers, including refused responses. Keep device auth in the parent.
3. **Web build.** Emit a frame-only manifest, production React/JSX/DOM ESM, kit, mount/bridge and static CSS in the stamped web dist. Extract shared `:root`, `.dark` and `@theme` tokens from `web/src/index.css`; do not import workbench layout. Ship kit/bridge declarations and the class list to authors. Budget about 73 KB compressed plus the mount/bridge and app, not an extra dependency in the main tab bundle.
4. **Parent and frame.** Mount the ticket URL, sync the host theme on load and change. Validate source window, opaque origin, schema, current app/revision and invocation IDs. Bind calls/replies to this frame lifetime, revoke on navigation, bound pending requests and authorize every tool call outside the frame. Use a render boundary plus load timeout, `error` and `unhandledrejection` reporting: a boundary alone misses module-load and asynchronous errors.
5. **Verification.** Exercise the real frame route with Chromium in CI and offer fixture-only preview when a browser is available. Chromium launched in 402 ms; fresh context to visible fixture reply took 598 ms median (448–1,099 ms, five contexts). A malformed reply triggered the boundary and reported the failure to its parent. Do not require this on publish: headless shell alone occupied 273 MiB, and one fixture cannot cover other replies or user interactions.

Reproduce on the spike branch: from the root, `make js-guest syntax-guest`, export the three `WORKCELL_*` paths per `AGENTS.md`, then `cargo test -p workcell-js-runtime --lib transpile_app_ui -- --ignored --nocapture`. In `spikes/app-ui`, run `bun install --frozen-lockfile`, `bun run tsc --extendedDiagnostics`, `bun build.ts`, then `bun smoke.ts` with Playwright's Chromium installed. Generated assets are ignored.
