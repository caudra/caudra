---
title: "Documents"
description: "Typeset PDFs locally with Typst, compare or rebuild PDFs, and read Office files with tracked changes and comments."
---

Caudra includes [Typst](https://typst.app), a typesetting language that compiles plain-text `.typ` files with markup, code, and math to PDF on your machine. The agent edits the source with its file tools, so you can review and revert changes as you would for code.

Use Typst for reports with title pages and tables of contents, letters, invoices that total line items, CVs, slides, or papers with math and bibliographies. Typst cannot read or write Word or PowerPoint files. The agent can [read them](#read-word-powerpoint-and-excel-files). Edit existing `.docx` and `.pptx` files in their original programs.

## Ask for a document

Say what you want and where it goes:

```text
Write a one-page invoice in docs/invoices/ for 12 hours of consulting at 140 EUR, to Bluefin Ltd.
```

```text
Turn notes.md into a report PDF with a title page, a table of contents and the two tables as figures.
```

The built-in [typst skill](/docs/skills/#typst) gives the agent syntax, common fixes, and template details. Your file [permission rules](/docs/permissions/) apply to reads and writes through [`typst` in `code`](/docs/code/#typst).

## How the agent builds a document

The agent can start from a template, write a `.typ` file from scratch, or edit existing source.

```mermaid
flowchart TD
  A[Template] --> B[Edit source]
  C[New or existing file] --> B
  B --> D[Check]
  D -->|Errors or warnings| B
  D -->|Image support| E[Preview pages]
  E -->|Layout issues| B
  E --> F[Compile output]
  D -->|No image support| F
```

| Call | Result |
| --- | --- |
| `typst.new` | Copies the template to the chosen project path after asking about each write. Existing files stay intact. The agent fills in names, dates, and line items at the top and edits the body |
| `typst.check` | Compiles without writing. Reports each error and warning by file, line, and column for the agent to fix |
| `typst.preview` | Shows page images to a model that reads images to check for overflowing text, wide tables, and blank pages |
| `typst.compile` | Writes the PDF beside the main file, such as `docs/report.pdf` for `docs/report.typ`, or one PNG or SVG per page |

## Templates

The seven built-in templates are `report`, `letter`, `invoice`, `cv`, `slides`, `paper`, and `math`. Each is a complete document with a `data` block at the top of the main file. Ask the agent to use a template or choose `Typst document…` in the [web UI](#in-the-web-ui).

### Your own templates

A template is a folder in Typst's template package format. Its folder name determines which template it overrides.

Caudra looks up a name in project, user, then built-in templates. For example, `.caudra/typst-templates/letter/` overrides `letter` for this project.

| Folder | Templates for |
|--------|---------------|
| `typst-templates/` in the [config directory](/docs/configuration/#directory-layout), such as `~/.config/caudra/typst-templates/` | every project |
| `.caudra/typst-templates/` in the project | this project |

For a project template named `memo`, use this layout:

```text
.caudra/typst-templates/
  memo/
    typst.toml
    template/
      main.typ
      logo.svg
```

`typst.toml` describes the template:

```toml
[package]
name = "memo"
version = "0.1.0"
entrypoint = "template/main.typ"
description = "An internal memo with To, From and Subject lines and the company logo."

[template]
path = "template"
entrypoint = "main.typ"
```

| Setting | Meaning |
| --- | --- |
| `package.description` | Text in the agent and web UI template lists |
| `template.path` | Folder to copy, including assets such as `logo.svg` beside the document |
| `template.entrypoint` | File that becomes the document. For `src/main.typ`, Caudra keeps the document under `src/` so imports work |

Template limits and conflicts:

- Caudra reads at most 256 user and project templates. Each `typst.toml` can be up to 64 KiB.
- Creation allows 64 files, 8 MiB each and 32 MiB total. Identical existing files stay in place. Any other collision stops the copy.
- Links must stay inside the template. The project template directory must resolve inside the project and the user directory inside the config directory.
- Copying asks to read template files. A [permission rule](/docs/permissions/) denying `typst.toml` hides the template.
- Caudra leaves an unreadable template out of the list, and `typst.templates` says why. Until you fix it, its name names no template, even when a built-in template has the same name.

## Packages

A document can import [Typst Universe](https://typst.app/universe) packages, such as `#import "@preview/cetz:0.5.3"` for diagrams. Caudra bundles no packages.

| Package source | Behaviour |
| --- | --- |
| Caudra cache | No permission needed. Delete `typst/packages/` in the [cache directory](/docs/configuration/#directory-layout) to clear it. On Linux this is `~/.cache/caudra/typst/packages/` |
| Local installation | Packages such as `@local` work from Typst's package data directory, `~/.local/share/typst/packages/` on Linux, without downloads |
| Missing direct import | Caudra asks separately for each package before downloading from `packages.typst.org` |
| Dependencies of an approved download | The same call downloads them without another prompt unless a [permission rule](/docs/permissions/) asks or denies |

Plan mode and [read-only agents](/docs/permissions/#read-only-agents) cannot download packages. If a missing package causes an error, compile once in a normal session to populate the cache.

## Fonts

Typst uses bundled, installed, and project fonts.

| Source | Fonts |
| --- | --- |
| Built in | New Computer Modern, New Computer Modern Math, Libertinus Serif, DejaVu Sans Mono |
| Installed | System and user fonts |
| Project | `.ttf`, `.otf`, `.ttc`, and `.otc` files under `fonts/`, including subfolders |

A missing font triggers a warning and a substitute font. Caudra tells the agent to fix warnings like errors.

## Read and compare PDFs

The agent uses [`pdf` in `code`](/docs/code/#pdf) for your PDFs and those Typst creates.

```text
Compare contract-v1.pdf with contract-v2.pdf and list what changed on each page.
```

| Call | Result |
| --- | --- |
| `pdf.info` | Page count, metadata, bookmarks, page sizes, and fonts. Flags likely scans with words only in images |
| `pdf.text` | Text per page in drawing order. Optional positions locate runs on one baseline. A line can contain several runs. Lines can form paragraphs and headings with font and size |
| `pdf.render` | Page images for tables, figures, math, and scans. Requires a model that reads images |
| `pdf.images` | PNG or JPEG files extracted from a page into a project folder. Asks before each write and never replaces files |
| `pdf.diff` | Shows a page inserted near the start as one added page. For each changed page pair, lists removed and added words and boxes the areas that look different |

Each call checks read permission per PDF. [Reader limits](#limits) also apply to PDFs from `webfetch`.

## Rebuild a PDF as Typst

Ask the agent to rebuild only PDFs you have the right to edit.

```text
Rebuild quarterly-report.pdf as a Typst document I can edit.
```

The `typst/from-pdf` page of the [typst skill](/docs/skills/#typst) guides the rebuild.

1. Measure page size, margins, and fonts with `pdf.info` and `pdf.text`. Use extracted text for wording and page images for layout.
2. Rebuild 2 to 4 pages at a time. Compile and compare with `pdf.diff` until the difference stops shrinking. Long documents take many rounds, so the agent asks before continuing past the first few pages.
3. Report approximations, including built-in font substitutions, embedded or redrawn figures, math read from images, and scans.

The editable `.typ` file can differ from the original in fonts, line breaks, and spacing.

## Read Word, PowerPoint and Excel files

The agent reads Office files as Markdown and keeps only descriptions of pictures.

```text
Summarize the tracked changes and open comments in contract.docx.
```

| Format | Conversion |
| --- | --- |
| Word (`.docx`, `.doc`) | Text with [tracked changes and comments](#tracked-changes-and-comments) for `.docx` |
| PowerPoint (`.pptx`, `.ppt`) | One section per slide with speaker notes below |
| Excel (`.xlsx`, `.xls`) | One table per sheet, with values instead of formulas |

| Tool or [module call](/docs/code/#docs) | Result |
| --- | --- |
| `file_read` | Numbered Markdown with a read-only notice. PDFs get one section per page |
| `docs.read` | Markdown or plain text |
| `docs.info` | Format, page, slide, or sheet count, title, author, and `.docx` comment and tracked change counts |
| `docs.convert` | A new Markdown file or [PDF](#converting-to-pdf) in the project. Asks before writing and never overwrites |

Editing limits:

- `file_edit`, `file_write`, and `file_apply_patch` refuse actual Office files and PDFs because text edits would corrupt them. A converted read cannot satisfy a pre-edit read check.
- Content determines the format. A PDF renamed to `.txt` stays read-only. `file_edit` can edit plain text named `notes.docx`.
- `file_write` and `file_apply_patch` refuse to create or replace paths with Office or PDF extensions. To create or edit `.xlsx` workbooks, use [`sheet`](/docs/code/#modules).

### Tracked changes and comments

In a `.docx` file, tracked changes and comments show where they are, in [CriticMarkup](https://github.com/CriticMarkup/CriticMarkup-toolkit):

| Markup | Meaning |
|--------|---------|
| `{++text++}{>>inserted by Ana Lima, 2026-11-03<<}` | Text Ana inserted on that day |
| `{--text--}{>>deleted by Ana Lima<<}` | Text Ana deleted. The date shows when the file has it |
| `{--text--}{>>moved away by Ana Lima<<}` and `{++text++}{>>moved here by Ana Lima<<}` | Text Ana moved, at its old place and its new one |
| `{==text==}{>>Ana Lima: Check this figure<<}` | A comment on the marked text |
| `{>>Ben Ode (reply): Fixed<<}` | A reply, after the comment it answers |

- Adjacent changes merge when kind, author, and day match. `docs.info` counts formatting changes without displaying them.
- Headers, footers, and footnotes show accepted changes. Each comment there follows the document in a separate paragraph.
- If damage prevents reading changes and comments, Caudra omits them with a notice. `docs.info` gives the reason.

### Converting to PDF

`docs.convert` with `to: "pdf"` uses Typst to typeset the converted Markdown on A4 pages.

| Content | PDF result |
| --- | --- |
| Headings, paragraphs, lists, tables, links, bold, italics | Preserved |
| Insertions, deletions, comments | Green underline, red strikethrough, grey brackets |
| Original layout, fonts, colours, pictures, headers, footers | Omitted. For the original appearance, export from Word, PowerPoint, or Excel |

## In the web UI

The [`caudra serve` web UI](/docs/serve/) previews Typst documents and [compares PDFs page by page](/docs/serve/files/).

To start a new document:

1. Choose `New tab`, then `Typst document…` under `New file`. On [Home](/docs/serve/web-ui/#home), choose `Document`.
2. Choose a worktree and one of its built-in, user, or project templates. Name the file.
3. Choose `Create` to copy template files within the worktree without replacing files. The new document opens with its preview.

Opening any `.typ` file shows the PDF beside the editor or below it on narrow screens. Use `Preview` in the tab bar to toggle it.

- The preview compiles from disk on save and when dependencies such as chapters or images change. It sends the PDF only to your browser without writing a file.
- Errors and warnings appear above the PDF with hints and calling lines. Click one to open its worktree file at the line and column. The editor marks problems only without unsaved edits.
- When the document has errors, the preview keeps the last PDF that compiled and says so. It never downloads packages. For a cache miss, it suggests asking the agent to compile.

## Limits

A damaged PDF or Office file cannot stop the session. Readers refuse files requiring a password but accept encrypted PDFs that open without one.

| Limit | Value |
|-------|-------|
| One compile or PDF or Office read | 60 seconds and 2 GiB of memory |
| Files a document reads | Only inside the project, or inside the main file's folder when that file is outside the project |
| One input file | 64 MiB |
| Pages shown by one `typst.preview` call | 8 |
| PNG or SVG pages written by one `typst.compile` call | 64 |
| Packages downloaded by one call | 16 |
| One package | 64 MiB to download, 256 MiB unpacked |
| One PDF in the web preview | 64 MiB |
| One PDF that `pdf` calls read | 256 MiB |
| Pages shown by one `pdf.render` call | 8 |
| Images written by one `pdf.images` call | 200 |
| Pages of each PDF in one `pdf.diff` call | 200 |
| Each PDF in a web UI diff | 64 MiB and 200 pages |
| One Office file that `docs` calls or `file_read` read | 256 MiB |
| Text one `docs.read` call returns | 2 MiB |

## Typst version

Caudra and the built-in skill use Typst 0.15.1. Only a Caudra release can change the bundled version.

- Packages requiring newer Typst versions fail to compile.
- Errors in older examples identify names that changed in 0.15 so the agent can update them.
