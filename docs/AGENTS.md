# Canonical docs

This directory owns the user documentation consumed by the binary and the website.

## Docs style

Audience: competent devs. Every line earns its place. No hand-holding, no fluff.

## Voice

- Warm, simple, concise; easy for non-native English readers.
- No em-dashes, emojis, contractions, or hedging ("it's worth noting", "generally speaking").
- Plain words over clever idioms: "sends data only to the endpoint you configure", not "never phones home".
- State facts and why they matter; never perform emphasis.
- Vary sentence length; uniform 18-24 word cadence reads machine-made.
- Use Mermaid when a diagram communicates structure more clearly than prose.

## Banned AI mannerisms

- Rule-of-three lists for rhythm instead of content.
- "not X, but Y" / "not just X, it's Y" flips; use "rather than" or state the fact once.
- Balanced antithesis ("everything X, nothing Y").
- Emphatic negation tails ("nowhere else", "nothing more").
- Punchy fragment openers ("Nothing blocks.") and tidy end-of-paragraph summations.
- Parallel negation pairs ("does not X and does not Y").
- Stock vocab: delve, robust, seamless, leverage, landscape, moreover, furthermore.
- Semicolons. Split the sentence or join with "and".

Fine when genuine: anaphora in scannable checklists ("No prompt text / No model output"), contrasts carrying real information ("`session.id` is on by default, `app.version` is not").

## Terminology

A *provider account* is a named entry Caudra uses for provider requests: a subscription sign-in, a saved API key, an environment key, or one a hub lends. Under a provider, say *account* ("Anthropic's accounts", "the `work` account"). Where the word stands alone, say *provider account*, so a bare *account* stays free for the future Caudra account. *Account* also names the user at a provider ("your Claude account") and third-party service accounts such as GitHub or ACME. Use *credential* only for secrets in general: MCP credentials, integration credentials, git credentials, and Env & secrets values.

## Structure

- [Diátaxis](https://diataxis.fr/): guides for goals, reference for lookup, concepts for understanding.
- One canonical home per topic; link instead of duplicating.
- Keep a page under about 8,000 words. Give a section that runs past about 1,500 words H3s. Split a larger page into subpages.
- A subpage lives at `content/<parent>/<child>.md`, and its slug and URL are `<parent>/<child>`. Nesting goes one level deep, and `<parent>.md` must exist. `navigation.json` lists each subpage as `"<parent>/<child>"` directly after its parent and its earlier subpages, in the parent's group.
- The parent page is the overview. When an H2 moves to a subpage, the parent keeps a short H2 under the same anchor, with one or two sentences and a link to the subpage, so old `/docs/<parent>/#<anchor>` links still land on the topic. H3 anchors move with their text, so update the links that point at them.
- A subpage title stands on its own, such as "Built-in browser" rather than "Serve: browser".
- A product surface with its own command takes the title "Caudra <Name>": Caudra Serve, Caudra Connect, Caudra Mobile.
- The docs are for people who use Caudra. How to build, test, or develop Caudra itself (Cargo features, `make` targets, bun, source paths, dev servers) belongs in `README.md` or `CONTRIBUTING.md`; a page may link there in one sentence.
- Generated pages (tools, providers, configuration, reference-configs, lua-api, plugins, keybindings, commands) come from `caudra-docgen`: edit the source, run `make gen-docs`, never edit output by hand. The release-notes page is not checked in: Caudra builds it from `release-notes/*.md` at load time, and the website builds its own from the same files. Edit the notes, never a page.
- Hand-written pages can hold generated regions between `<!-- caudra-docgen:NAME -->` and `<!-- /caudra-docgen:NAME -->`. Write around the markers, never between them. The `*.example.toml` files in `examples/` are generated too.

## Canonical format

- Every page under `content/` is compiled into Caudra. The agent reads it through the builtin `caudra-docs` skill, and users read it in the `/docs` modal. Rust reads the sources directly and must not require JavaScript tooling or a website build.
- Pages use YAML `title` and `description` metadata. Do not repeat the title as an H1 in the body. Rust supplies it for terminal/model rendering, and the website supplies it for the browser.
- `navigation.json` owns navigation groups and ordering for both consumers. List each non-index page exactly once. `index.md` is the plain-Markdown overview, not an HTML navigation manifest.
- Keep shared content ordinary Markdown. Do not use MDX imports, Astro components, or Starlight-only directives in bundled pages. The website adds its own site-only presentation.
- Tests resolve every `/docs/<page>/#<anchor>` and `#<anchor>` link against the page headings, so renaming a heading means updating its links. Moving a source does not change its public URL or anchors. Example downloads remain at `/docs/<stem>.example.toml`.
- Search corrects a misspelt word only while that word appears nowhere in the docs. Never write a misspelling as an example.
- The TUI renders no inline HTML. It keeps the text inside a tag, shows a `badge` span as inline code and `<br>` as a space, and prints blockquotes as plain lines.
- An HTML comment on lines of its own, such as a `caudra-docgen` region marker, is dropped before the modal or the model sees the page. A comment inside a paragraph is not dropped, so never put one there.

## Product identity

- The brand line "The agent harness and meta harness for developers, knowledge workers, and agents" serves titles and metadata. The README's built-in-breadth headline is "Stop assembling your harness." Never show the two side by side.
- Caudra is more than a coding agent. The harness is what turns a model into an agent in one session: the loop, tools, permissions, context, and memory. The meta harness runs many sessions and agents across machines, lets agents hand each other work, and gives one place to watch and steer them. Name all three audiences when positioning: developers, knowledge workers, and agents.
- Lead with what arrives in one native binary, designed, tested, and released together: steerable subagents, built-in token savings, a workbench, and a history you can revert, kept under user control. Prove completeness with built-in capabilities and the way they connect, rather than adjectives. Prefer concrete actions and outcomes over claims about intelligence. Never imply the agent always knows the right answer.
- "Complete" describes what ships in the binary. It never claims correctness or an advantage over a named product. Do not use "batteries included", "just works", "ever need", or "ultimate", and never call Caudra or a part of it "the best". Never claim that Caudra has no plugins, because Lua extensions, MCP servers, and skills exist. Say there are no plugins to assemble, or that a capability is built in.
- Brain references belong only in the name story (README "Why the name"), which cites its sources. The analogy is limited: never imply consciousness, biological equivalence, or goals of its own.
- State that Caudra is an independent fork when project provenance is relevant.
- Use `Caudra` for the product and `caudra` for commands, paths, packages, APIs, and the lowercase wordmark.
- Use only `https://caudra.ai` for the site, docs, and installer origin. An unrelated apparel business owns `caudra.com`, so never imply any connection to it.
- Use `github.com/caudra/caudra` for source. Link configuration examples to `https://caudra.ai/docs/reference-configs/`. Workcell source lives at `https://github.com/caudra/caudra/tree/main/workcell`.
- Telemetry names use the `caudra.*` namespace.
- Mark every experimental capability as experimental. Never present one as a default.
- Claude subscription sign-in is not experimental. Wherever it appears, show that Anthropic's terms limit Pro and Max subscriptions to official clients. Present ChatGPT, Copilot, and xAI sign-in plainly.
- Never call the `code` tool's JavaScript runtime a sandbox. Tool claims follow the generated Tools page.
