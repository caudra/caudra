---
title: "Markdown"
description: "How replies render: tables, code, maths and Mermaid flowcharts."
---

Caudra renders Markdown replies with headings, emphasis, lists, tables, highlighted code, maths, and diagrams.

## Shell code

Caudra highlights a heredoc up to its delimiter in the language of the program that reads it.

| Shell input | Highlighting |
| --- | --- |
| `python3 - <<'PY'` | Python until `PY` |
| Heredoc for Python, JavaScript, Ruby, Perl, PHP, Lua, a SQL client, or a shell | The program's language, including versioned names like `python3.12` and paths like `/usr/bin/node` |
| Other programs such as `cat`, or any here-string (`<<<`) | Shell |

Only the colours change. The same rules apply in permission prompts, `/permissions`, the workbench editor, and tool cards. Cards highlight the open script, header command, each shell row in a batch, and the `Command` row of a background job.

## Maths

The terminal shows LaTeX equations on one line in Unicode.

| Delimiter | Kind |
| --- | --- |
| `$x^2$` | inline |
| `\(x^2\)` | inline |
| `$$ ... $$` | display |
| `\[ ... \]` | display |

| LaTeX | Renders as |
| --- | --- |
| `\frac{a}{b}` | `a/b` |
| `\sqrt{x+1}` | `√(x+1)` |
| `\sum_{i=1}^{n} i^2` | `∑ᵢ₌₁ⁿ i²` |
| `\int_0^\infty e^{-x^2} dx` | `∫₀^∞ e^(-x²) dx` |
| `\hat{x}`, `\vec{v}`, `\overline{AB}` | `x̂`, `v⃗`, `A̅B̅` |
| `\binom{n}{k}` | `C(n, k)` |
| `\begin{pmatrix} a & b \\ c & d \end{pmatrix}` | `( a b ; c d )` |
| `a \equiv b \pmod{n}` | `a ≡ b (mod n)` |
| `\frac{a+b}{c}` | `(a+b)/c` |
| `\int_0^1 x^2 dx + 5` | `∫₀¹ x² dx + 5` |
| `\lim_{x \to \infty}` | `lim_(x → ∞)` |
| `x^\infty`, `x^{AB}` | `x^∞`, `x^(AB)` |

The terminal has these limits:

- Greek, blackboard bold and script letters, operators, arrows, accents, superscripts, and subscripts use Unicode where available. Otherwise Caudra uses ASCII.
- Parentheses keep a fraction or a group of symbols together. A single symbol needs none, and `dx` already marks the end of an integrand.
- Font commands such as `\mathbf` and `\boldsymbol` leave the text unstyled. Unknown commands show their bare names, so `\sin`, `\log`, and `\det` read as function names.

If your font lacks maths symbols, set `ui.math` to `"raw"` to see the LaTeX source.

```toml
[ui]
math = "raw"
```

### When a dollar sign is money

Caudra leaves prices like `It costs $5 and $10 total` as plain text.

- `$...$` marks maths unless the content starts with a digit and lacks a LaTeX signal such as `\`, `^`, `_`, or `{`. For example, `$2^n$` is maths and `$5 and $` is text.
- A delimiter with no closing partner stays plain text, so a streaming equation shows as source until its closing delimiter arrives.
- A code block treats maths as code, and display maths treats a code fence as maths. Whichever opens first wins.

## Diagrams

The terminal draws Mermaid flowcharts and state diagrams with box characters as soon as the fence closes, without a browser or downloads.

````
```mermaid
flowchart LR
  A[Parse] --> B{Ok?}
  B -->|yes| C[Draw]
  B -->|no| D[Code block]
```
````

```
                     yes ┌──────┐
                    ┌───▶│ Draw │
┌───────┐  ╭───────╮│ no └──────┘
│ Parse ├─▶‹  Ok?  ›┴┐
└───────┘  ╰───────╯ │
                     │   ┌────────────┐
                     └──▶│ Code block │
                         └────────────┘
```

Flowcharts start with `flowchart` or `graph`. Both keywords accept `TD`,
`TB`, `BT`, `LR`, and `RL`.

| Syntax | Support |
| --- | --- |
| `A --> B`, `A --- B`, `A -.-> B`, `A ==> B` | arrows, open links, dotted, thick |
| `A -->\|text\| B`, `A -- text --> B` | edge labels |
| `A --> B --> C`, `A & B --> C & D` | chains and fan-out |
| `A --> A` | self-loops, drawn as a hook beside the node |
| `[]`, `()`, `([])`, `[[]]`, `[()]`, `(())`, `{}`, `{{}}`, `>]` | node shapes |
| `[//]`, `[\\\\]`, `[/\\]`, `[\\/]` | parallelograms and trapezoids |
| `subgraph Name ... end` | one level, drawn as a dashed frame |
| `<br/>` in a label | line break |
| `%%`, `style`, `classDef`, `class`, `click`, `linkStyle`, front matter | accepted and skipped |

Upright shapes have square or round corners. Subroutines have double edges, and decisions have round corners with `‹ ›` on the middle row.

A slant adds one column of width and offset per text row. Edges stop short of the slant.

````markdown
```mermaid
flowchart LR
  A[/"Read rows<br/>and headers"/] --> B[/Widen\]
```
````

```
   ┌─────────────┐
  /  Read rows  /     ┌───────┐
 / and headers /╶───▶/  Widen  \
└─────────────┘     └───────────┘
```

Start a state diagram with `stateDiagram` or `stateDiagram-v2`. The default direction is top to bottom.

````markdown
```mermaid
stateDiagram-v2
  [*] --> Editing
  Editing --> Saving : you press Save
  Saving --> Saving : it times out
  Saving --> Saved
  Saved --> [*]
```
````

```
          ╭─────╮
          │  ●  │
          ╰──┬──╯
             │
             ▼
        ╭─────────╮
        │ Editing │
        ╰────┬────╯
     ┌───────┘you press Save
     ▼
╭────────╮
│ Saving ├─┐ it times out
│        │◀┘
╰────┬───╯
     └───────┐
             ▼
         ╭───────╮
         │ Saved │
         ╰───┬───╯
             │
             ▼
          ╭─────╮
          │  ◉  │
          ╰─────╯
```

| Syntax | Support |
| --- | --- |
| `[*] --> A`, `A --> [*]` | start `●` and end `◉` markers, one pair per region |
| `A --> B`, `A --> B : text` | transitions and their labels, with `<br/>` drawn as a space |
| `state "Long name" as id`, `id : text` | state labels, where `<br/>` breaks the line |
| `state id { ... }` | composite states, drawn as a dashed frame |
| `--` inside a composite | concurrent regions, one frame each |
| `state id <<choice>>` | choices, drawn as a decision |
| `direction LR` | the chart's direction at the top level, skipped inside a composite |
| `%%`, `classDef`, `class`, `:::name`, `style`, `note`, front matter | accepted and skipped |

The terminal has these limits:

- Frames appear side by side even for nested composites. A transition to or from a composite meets a box with its name inside the frame.
- A legend based on `classDef` colours shows only the labels.
- Unsupported syntax leaves the whole block as highlighted source. Examples include sequence and class diagrams, pie charts, nested subgraphs, and state forks and joins.

Wide diagrams show `‹` or `›` at each cut edge. Panning keeps the height and surrounding transcript fixed.

| Control | Diagram that pans |
| --- | --- |
| Hover and scroll sideways | The diagram under the pointer |
| `Shift+Left`, `Shift+Right` | The diagram with the most visible rows. Ties go to the later message |

Set `ui.mermaid` to `"off"` to keep all Mermaid blocks as code.

```toml
[ui]
mermaid = "off"
```

## Task lists

The [web UI](/docs/serve/web-ui/) shows task checkboxes in replies, Markdown file previews, pull requests, and issues.

| Marker | State | Checkbox |
| --- | --- | --- |
| `[ ]` | Open | Empty |
| `[x]` | Done | Checked |
| `[o]` or `[/]` | In progress | Dash, read-only |
| `[-]` | Cancelled | Empty, item struck through, read-only |

```markdown
- [x] Write the parser
- [o] Write the tests
- [-] Port the old fixtures
```

Where editing is available, such as a pull request description, you can toggle open and done. The terminal shows all markers as text.

## Links

The terminal underlines Markdown links, HTTP and HTTPS autolinks, and bare HTTP and HTTPS URLs.

- Hover to see the target. Click to open it with an available local desktop or WSL opener. Compatible terminals receive OSC 8 links.
- Only HTTP and HTTPS targets with a host and no control characters are interactive. Other schemes remain visible as text.

## Images

The terminal shows thumbnails up to 16 rows tall and chooses the graphics mode for your terminal when `ui.inline_images` is `"auto"`.

```mermaid
flowchart TD
  A{Inside Herdr?} -->|yes| B[Blocks]
  A -->|no| C{Inside tmux?}
  C -->|yes| D{Passthrough and compatible client?}
  D -->|yes| K[Kitty graphics]
  D -->|no| B
  C -->|no| E{Caudra Serve web terminal?}
  E -->|yes| F[iTerm2 inline images]
  E -->|no| G{Terminal answers Kitty query?}
  G -->|yes| K
  G -->|no| B
```

Thumbnails appear in these places:

- `view_image` and `image_generate` cards start open even in batches, except in compact view. Click the `view_image` row to fold or reopen the picture. Add `view_image` to `[ui] always_collapsed` to start folded.
- Markdown images such as `![plot](out/plot.png)` load only from local files, including `file:` URLs, and never over the network. Relative paths start at the session's working directory. If the image cannot display, its alt text stays visible.
- Attachments appear below the sent prompt. In a draft, each attachment has a chip like `[Image #1]` below the composer.

Click a picture or chip to open the viewer. The same controls work for pasted images and local image files in the workbench.

| Control | Action |
| --- | --- |
| `+`, `-`, mouse wheel | Zoom in or out. The wheel zooms around the pointer |
| `0`, `1` | Fit the picture or inspect it at actual size |
| Arrow keys or drag | Pan. A drag that ends outside the picture does not close the viewer |
| `s` | Switch between smooth and nearest-neighbour scaling for pixel detail |
| `o`, `w`, `y` | For a file, open in the system viewer, open in the workbench, or copy the path, respectively |
| `Esc` or click outside the picture | Close, including a click in a blank margin. Hint buttons still run their actions |

At actual size, pixel graphics show one source pixel per terminal pixel. Character graphics show one source pixel per sample along the coarser axis and preserve proportions. Caudra estimates pixel size if the terminal omits it. Blocks still show two colours per cell at any zoom.

| `ui.inline_images` | Display |
| --- | --- |
| `"auto"` (default) | Use iTerm2 inline images in the Caudra Serve web terminal. Elsewhere use Kitty if available, or blocks. Herdr always gets blocks in this mode |
| `"kitty"` | Fit pixels to the display area. The terminal and multiplexer must support Kitty graphics and Unicode placeholders. tmux needs `allow-passthrough` and a compatible client. Forcing Kitty in Herdr can leave images blank |
| `"blocks"` | Coloured blocks, 2 by 2 samples per cell |
| `"sextants"` | Sharper blocks, 2 by 3 pixels per cell. To avoid boxes, use a font with Unicode 13 sextants or a terminal that draws them, such as Ghostty, kitty, WezTerm, or foot |
| `"off"` or `false` | Labels only |

```toml
[ui]
inline_images = "sextants" # "auto" (default), "kitty", "blocks", "sextants", or "off"
```

## Copying

Release a mouse drag to copy the selected Markdown source, or press `Ctrl+X y` to copy the latest assistant reply.

The [web UI](/docs/serve/chat/) copies chat selections the same way. Pasting restores the model's Markdown without the role prefix.

| Selection | Clipboard |
| --- | --- |
| Emphasis, heading, inline code | Selected characters with Markdown formatting, including `#` for headings |
| Part of an equation, table row, or list marker | Whole equation with LaTeX and `$` delimiters, whole row with pipes, or whole marker |
| Any cell of a drawn diagram | Entire source block including fences |
| Picture | Markdown reference such as `![plot](out/plot.png)` |

In WSL, every copy also uses OSC 52 to reach the Windows clipboard when WSLg fails. Orca requires `Allow TUI Clipboard Writes (OSC 52)`, on by default in current releases and off in older ones.
