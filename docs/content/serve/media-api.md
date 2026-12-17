---
title: "Media and file API"
description: "Caudra Serve routes for stored media, worktree previews, workbook conversion, downloads, and uploads."
---

## Media and file endpoints

Caudra Serve provides stored media and worktree files to clients through [authenticated requests](/docs/serve/api/#answers-and-authentication) and ticket URLs. Each `POST …-ticket` route requires a bearer token. The URL it returns under `/f/self/` needs only the ticket.

`POST /api/remote-images` takes `{"url": "…"}` and returns the image a Markdown preview shows.

### Stored media

`GET /api/n/self/media/{sha256}` needs the same bearer token as other API requests. It serves only hashes that current sessions in the server's state directory reference. Unknown or unreferenced hashes get `404`.

- The reply sniffs the content type from the bytes and uses a safe inline file name.
- It carries a sandbox CSP that disables scripts, and `X-Content-Type-Options: nosniff`.
- ETags support `If-None-Match`, and one byte range supports `Range` and `If-Range`.
- The optional `in_session` parameter names the session that shows the item. The server searches that session first, then every other visible session. It never widens access, so it skips a session the caller cannot see.

### HTML preview frames

HTML previews use a separate document so the app keeps its strict CSP. `POST /api/n/self/media/{sha256}/frame-ticket` returns `{url}` for a stored `HtmlRender` page, under `/f/self/media/{sha256}/frame`.

- Set that relative URL as an iframe's `src` with `sandbox="allow-scripts"`, never `allow-same-origin`.
- The ticket works once and expires after 30 seconds. Reloading the frame needs a fresh ticket.
- The frame response enforces the sandbox and allows only same-origin ancestors. The frame cannot reach the parent page's storage or make fetch requests.
- Do not use `srcdoc`, which inherits the app's stricter CSP and blocks preview scripts.

### Audio and video playback

An `<audio>` or `<video>` element cannot send a bearer token, so playback uses a ticket in the URL. `POST /api/n/self/media/{sha256}/play-ticket` returns `{url, expiresAt}`, where `url` is `/f/self/media/{sha256}/play?ticket=…` and `expiresAt` is 10 minutes after minting.

- Until then, the element can send that URL with every `GET` and `HEAD` request for that one item, `Range` requests included, so seeking works.
- Signing out the device that asked for the ticket ends the ticket and any reply still streaming.
- The reply has the sniffed `audio/*` or `video/*` type, `Cache-Control: private, no-store`, `Referrer-Policy: no-referrer`, and the sandbox CSP.
- Media of any other type gets `415 Unsupported Media Type`.
- The server logs a request's path without its query, so tickets stay out of its logs.

### SVG frames

Stored SVG images have their own frame ticket, which applies their styles under a script-free policy. `POST /api/n/self/media/{sha256}/svg-frame-ticket` returns `{url}` for media that sniffs as SVG, and `415` for anything else.

- The ticket works once and expires after 30 seconds, as an HTML frame ticket does.
- The document's CSP is `sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:`. Inline styles, `<style>` elements, and `data:` images and fonts apply. The policy blocks scripts and all network loads.
- Load the URL in an iframe with `sandbox=""`.

### Worktree file tickets

Worktree files use [playback](#audio-and-video-playback) and [SVG frame](#svg-frames) tickets with `{"path": "…"}` as the request body.

| Route | URL path |
|---|---|
| `POST /api/n/self/worktrees/<id>/play-ticket` | `/f/self/worktrees/<id>/play` |
| `POST /api/n/self/worktrees/<id>/svg-frame-ticket` | `/f/self/worktrees/<id>/svg-frame` |

- Each ticket opens only the path it was minted for.
- Playback streams files of any size. An SVG frame reads at most 8 MiB.
- With `"v"` in the body, `play-ticket` answers `412` unless the file is at that [version](#stream-a-worktree-file-at-one-version). The URL it returns carries `v`, and `play` answers `412` once the file has left it.

### Worktree HTML pages

A worktree HTML file opens through a page capability rather than a single-use ticket, because the page also loads the files it names. `POST /api/n/self/worktrees/<id>/pages` takes these fields:

| Field | Value |
|---|---|
| `path` | The HTML file |
| `revision` | Optional. The fields of [`git/blob`](/docs/serve/workbench-api/#diffs-blobs-hunks-and-conflicts) |
| `draft` | Optional. Text the server serves in place of the file |
| `remote` | `default` or `once` |

It answers `{url, capability, remote}`, where `remote` says whether remote content is `allowed` and whether the file's choice is `remembered`. The `url` has the form `/f/self/worktrees/<id>/page/<capability>/<instance>/<path>`, with `_` for the instance on the local node. The capability opens every file of the worktree below that prefix that a page can load.

The URL is a bearer credential: whoever holds it can load those files, from any device. Only the device that asked for the capability can keep it alive, change its draft, or end it.

| Route | What it does |
|---|---|
| `POST …/pages/<capability>/keep` | Renews the capability. An open preview renews it automatically |
| `PUT …/pages/<capability>/draft` | Replaces the draft |
| `DELETE …/pages/<capability>` | Ends the capability |
| `GET`, `PUT`, and `DELETE …/remote-content` | Read, remember, and forget the [remote content](/docs/serve/previews/#remote-content) choice for a `path` |

A capability expires 15 minutes after its last keep, draft, or creation, so loading files through it does not extend it. It also ends when that device signs out, and the server keeps at most 128 at a time.

What the capability serves gets these headers:

| File | Headers |
|---|---|
| An HTML document | `Cache-Control: no-store` and a CSP that starts with `sandbox allow-scripts allow-popups`. It sets `connect-src 'none'`, `form-action 'none'`, and `base-uri 'none'`, and loads scripts, styles, images, fonts, media, and frames only from the capability's prefix, adding `https:` when remote content is allowed for that document |
| Any other file | A type from its extension, `X-Content-Type-Options: nosniff`, and the CSP `sandbox; default-src 'none'` |
| Every reply | `Access-Control-Allow-Origin: *`, so module scripts load |

- Remote content is allowed for the capability's own file when the capability was created with it allowed, and for any document whose choice is remembered.
- The server serves HTML, CSS, JavaScript, images, fonts, audio, video, and WebVTT files, and answers `404` for any other extension.
- A path gets `404` when any segment starts with a dot, before or after the server follows symlinks.

### Stream a worktree file at one version

A PDF, audio, or video file in a worktree also streams from `preview`, at one version of the file and at any size. A version is 32 lowercase hex characters that come from the file's metadata, such as its size and change times.

1. Send `HEAD /api/n/self/worktrees/<id>/preview?path=<path>`. It answers with the sniffed `Content-Type`, the file's `Content-Length`, `Accept-Ranges: bytes`, and an `ETag` that holds the file's version in double quotes. A file of any other type gets `415`.
2. Send `GET` with the same query and the unquoted version as `v`. It answers `200` with that version's bytes, `206` with one byte range of them, or `416`, with `Cache-Control: private, no-store` and the sandbox CSP.

- A `GET` without `v` gets `400`.
- Once the file has left that version, a `GET` gets `412 Precondition Failed`, so every range a viewer reads comes from one version.
- Signing out ends a reply that is still streaming.
- An in-place rewrite that keeps the size and lands within the same timestamp tick goes unnoticed. A reply that is streaming while the file changes can hold bytes of both versions.

### Hash a worktree file

`GET /api/n/self/worktrees/<id>/hash?path=<path>&v=<version>` returns `{"version": "…", "bytes": n, "sha256": "…"}` for any file at the requested version, with `Cache-Control: no-store`. Disconnecting or signing out stops the request.

| Status | When |
|---|---|
| `412` | The file changed |
| `413` | The file is over 4 GiB |
| `503` | The hash runs longer than 2 minutes |

### Workbooks

The workbook viewer loads a workbook in IronCalc's own encoding, which the server converts from `.xlsx`.

| Route | Converts |
|---|---|
| `GET /api/n/self/media/{sha256}/sheet` | A stored version. Takes the same `in_session` parameter and access rules as [stored media](#stored-media) |
| `GET /api/n/self/worktrees/<id>/sheet?path=<path>` | A worktree file |
| `POST /api/n/self/sheet/convert` | `.xlsx` bytes that the page already has, such as one side of a diff, sent as the body. It stores nothing |
| `PUT /api/n/self/worktrees/<id>/sheet?path=<path>&expected_hash=<sha256>` | A workbook in IronCalc's encoding back to `.xlsx`, as [Save a workbook](#save-a-workbook) describes |

The `GET` and `POST` routes return `application/octet-stream` with `Cache-Control: no-store` and these headers:

| Header | Value |
|---|---|
| `X-Caudra-Sheet-Hash` | The sha256 of the `.xlsx` bytes the server converted |
| `X-Caudra-Sheet-Dropped` | What IronCalc left out, such as `charts, pivot tables`, or empty |
| `X-Caudra-Sheet-Save-Refused` | Why a save of the workbook would fail, encoded as a form value, or empty |
| `X-Caudra-Sheet-Read-Only` | Empty, or the formulas that nest too deep for the browser's engine, encoded as a form value. The body is then a copy that holds their values in their place, or only values when leaving those formulas out keeps changing how others read |

| Status | When |
|---|---|
| `408` | A `convert` body takes more than 30 seconds to arrive |
| `413` | The workbook is past the `sheet` module's size, formula, or time limits, has a formula that runs the conversion out of stack, or needs more than 1 GiB of memory to convert. A `convert` body over 8 MiB gets it too, and one that declares more than 8 MiB gets it before the server reads it |
| `422` | IronCalc cannot read the file |
| `500` | The conversion process fails or stops without an answer, as when the system kills it |
| `503` | A request waits 30 seconds for one of the two conversion processes the server runs at a time, or a `convert` waits 5 seconds for its turn among the four bodies the server reads at a time. Try again |

On macOS and Windows, a request after an upgrade replaced or removed the Caudra binary also gets `503`, which a restart of `caudra serve` fixes. On Linux, an upgrade does not affect conversions.

### Save a workbook

`PUT /api/n/self/worktrees/<id>/sheet?path=<path>&expected_hash=<sha256>` writes a workbook back to a worktree file. The body is the workbook in IronCalc's encoding, and `expected_hash` is the `X-Caudra-Sheet-Hash` from the `GET` that loaded the file.

- The server converts the body to `.xlsx` and replaces the file only if the file still has that hash. It answers `{"hash": "…"}` with the sha256 of the new file, and `X-Caudra-Sheet-Hash` holds the same value.
- Without `expected_hash`, the route writes the workbook as a new file, creates any missing folders, and answers `201` with the same reply. It never replaces a file.

| Status | When |
|---|---|
| `404` | The file is missing |
| `409` | The file has parts that IronCalc leaves out, such as charts, which the error names. The save would drop them, so the file stays as it is. A file whose `GET` answered a read-only copy, and a new file where anything is already at `path`, get it too |
| `412` | The file changed since the `GET` |
| `413` | The body is past the `sheet` module's limits, or the file or the `.xlsx` the save would write is over 8 MiB |
| `422` | IronCalc cannot read the body, or `path` does not end in `.xlsx` |
| `500` | A conversion process fails |
| `503` | Caudra is removing the worktree, other requests keep the worktree busy for 5 seconds, the save waits 30 seconds for a conversion process, or, on Linux and macOS, another save or program holds a lock on the file. The file stays as it is. After an upgrade on macOS or Windows, a save gets `503` until `caudra serve` restarts |

### Downloads

`POST /api/n/self/worktrees/<id>/download-ticket` takes `{"path": "…"}`, where an empty `path` names the whole worktree. It returns `{url, expiresAt}` for `/f/self/worktrees/<id>/download`.

- The ticket lasts 10 minutes, opens only its path, and ends when the device that asked for it signs out.
- A file comes back as `application/octet-stream` with `Content-Disposition: attachment`.
- A folder streams as `application/zip`, named after the folder. If reading fails partway through, the reply ends without the end of the archive, so the browser reports a failed download instead of saving a broken `.zip`.

### Uploads

`PUT /api/n/self/worktrees/<id>/upload?path=<path>&replace=false` writes the body as the file at `path` and answers `201` with `{"bytes": n}`. It creates the missing folders above `path`. A request cut short leaves no file.

| Status | When |
|---|---|
| `409` | A file is already at `path` and `replace` is not `true`. `replace` never writes over a folder, a link, or a special file |
| `413` | The file is larger than 1 GiB |

`POST /api/n/self/worktrees/<id>/upload/check` takes `{"paths": [...]}`, at most 10,000 paths, and answers `{"existing": [...], "blocked": [{"path", "reason"}]}`. `existing` lists the paths that hold a file an upload would replace. `blocked` lists the paths an upload can never write, such as a path where a folder is or a path below a file.

### Media in session output

Session output identifies [stored media](#stored-media) by hash. For images and PDF range requests, send the bearer token in the `Authorization` header, never in the URL.

| Output | Where the hash is |
|---|---|
| Structured `Image` outputs | `source.sha256` |
| New generated `SavedImage` outputs | `media.sha256`, so the preview survives changes to the saved file. Older path-only outputs use the worktree read endpoint when `path` is inside that worktree |
| Prompt images | `content._meta.caudra.media.sha256`, with `data` empty for structured clients. Other clients keep inline image data |
| PDF attachments | `_meta.caudra.documents`, with `stored.sha256` when their bytes are available |
