# byteburrow-worker

The stateless processing worker of ByteBurrow ([ADR 0010](../docs/adr/0010-stateless-processing-worker.md)).
It has no database, no storage access and no state: it connects to core,
receives tasks, reads their content over HTTP and posts typed results back.
Core decides what to process and stores every result.

It runs five ops: `metadata` (EXIF: GPS, capture date, camera info),
`thumbnails` (#119: WebP renditions of JPEG, PNG, WebP, GIF, TIFF and BMP
images, of the embedded cover art of audio files — #99 — and of STL
meshes — #124, see [STL](#stl); SVG is not rendered, see [SVG](#svg)),
`faces` (#120:
YuNet detection + SFace embeddings on
[tract](https://github.com/sonos/tract), pure Rust on the CPU — see
[Faces](#faces)), `analyze` (#121: dominant colours and, with an LLM
configured, keywords — see [Colours and keywords](#colours-and-keywords))
and `audio_meta` (#99: audio tags and a video container probe — see
[Audio and video](#audio-and-video)).
Core never renders thumbnails itself: without a worker they stay queued and
the clients show type icons. The worker tells core which content types its
`thumbnails` op renders (the hello's `content_types`); core queues and
assigns thumbnails only for those, and backfills the content of the
announced types — when a type is newly announced, 10 minutes later and at
every core start.

## Running it

1. Create a worker token as an admin — in the SPA (*Workers*), with
   `POST /api/admin/workers`, or on the core host:
   ```bash
   byteburrow worker add gpu-box     # prints the bbwrk_… token once
   ```
2. Start the worker anywhere that reaches core:
   ```bash
   BYTEBURROW_WORKER__CORE_URL=https://cloud.example.org \
   BYTEBURROW_WORKER__TOKEN=bbwrk_… \
   byteburrow-worker
   ```
   From the repository: `make worker-run` (debug) or `make worker-build`.
   A static x86_64 binary is `make build-worker-musl`; tagged releases ship
   it as `byteburrow-worker-<version>-x86_64-unknown-linux-musl.tar.gz`.

Revoke a worker with `byteburrow worker revoke <name|id>` (or the SPA): its
connection is closed and its tasks go back to the queue.

**One token per host.** Core keeps one connection per worker: a new
connection with the same token replaces the live one (logged as a warning
with the new peer's address), so two hosts sharing a token would keep
kicking each other off. Create a token for each host.

## Configuration

Environment variables (a `.env` file in the working directory is read too):

| Variable | Required | Default | Description |
|---|---|---|---|
| `BYTEBURROW_WORKER__CORE_URL` | Yes | — | Core's base URL: `https://…` / `wss://…` (TLS) or `http://…` / `ws://…`. The control channel is `<url>/api/worker/ws`, data requests go to `<url>/api/worker/tasks/…` |
| `BYTEBURROW_WORKER__TOKEN` | Yes | — | The worker token (`bbwrk_…`). Never logged |
| `BYTEBURROW_WORKER__CAPACITY` | No | `2` | Tasks run at once (1–64); core never assigns more |
| `BYTEBURROW_WORKER__RECONNECT_MIN_SECS` | No | `1` | First reconnect delay; doubles after each failed attempt |
| `BYTEBURROW_WORKER__RECONNECT_MAX_SECS` | No | `60` | Longest reconnect delay |
| `BYTEBURROW_WORKER__THUMBNAIL_MAX_PIXELS` | No | `100000000` | Largest image (width × height) the `thumbnails` op decodes; a larger one fails permanently before its pixels are allocated. Decoding takes up to 8 bytes per pixel of memory per running task |
| `BYTEBURROW_WORKER__THUMBNAIL_QUALITY` | No | `80` | Lossy WebP quality of the thumbnails, 1–100 |
| `BYTEBURROW_WORKER__MODEL_DIR` | No | `$XDG_CACHE_HOME/byteburrow-worker/models`, else `~/.cache/byteburrow-worker/models` | Cache of the downloaded face models (YuNet, SFace) |
| `BYTEBURROW_WORKER__FACE_DETECT_MODEL` | No | — | A local YuNet `.onnx` used as is instead of the pinned download (offline hosts; no digest check) |
| `BYTEBURROW_WORKER__FACE_EMBED_MODEL` | No | — | A local SFace `.onnx` used as is instead of the pinned download |
| `BYTEBURROW_WORKER__FACEONNX_MODEL` | No | — | The optional FaceONNX `recognition_resnet27.onnx`; set = the worker also serves model `faceonnx-recognition-resnet27/1` (512-dim). Never downloaded; a file that fails to load is logged and skipped, SFace is still served |
| `BYTEBURROW_WORKER__LLM_URL` | No | — | Base URL of an OpenAI-compatible API with vision, e.g. llama.cpp's `http://127.0.0.1:8080/v1` (`POST <url>/chat/completions`). Unset = `analyze` returns colours only |
| `BYTEBURROW_WORKER__LLM_MODEL` | No | — | The request's `model` field; omitted when unset (`llama-server` serves the model it loaded) |
| `BYTEBURROW_WORKER__LLM_API_KEY` | No | — | Sent as `Authorization: Bearer …`. Never logged; no `_FILE` variant |
| `BYTEBURROW_WORKER__LLM_TIMEOUT_SECS` | No | `60` | Timeout of one LLM request (≥ 1); on expiry the task completes with colours only |

Memory: a running `thumbnails` task holds the whole original (up to the
256 MiB read limit), its decoded pixels (3–8 bytes per pixel, so up to
`THUMBNAIL_MAX_PIXELS` × 8) and the copies the resize and encode make on
top of that — the peak multiplies with `CAPACITY`. Tune `CAPACITY` and
`THUMBNAIL_MAX_PIXELS` together for the host's RAM (e.g. the defaults
allow roughly 2 × ~1.2 GB for two 100 MP images at once).

An unknown `BYTEBURROW_WORKER__*` variable is an error (a typo must not go
unnoticed). TLS (`https://`/`wss://`) trusts the public webpki roots only:
core must present a publicly trusted certificate — there is no custom-CA
option yet. On a trusted LAN or a WireGuard tunnel use `http://`/`ws://`. Logging uses `RUST_LOG` (default `byteburrow_worker=info`).

## Protocol

The contract lives in [`src/api.rs`](src/api.rs) and is compiled by both
core and the worker. Its version is `v` in every message, currently **3**
(#124: the hello announces the content types the `thumbnails` op renders).
Core refuses any other version, so **upgrade core and the workers
together** — a worker of an older release cannot connect to a newer core.

- **Control — WebSocket** `GET /api/worker/ws` with `Authorization: Bearer
  <token>`. JSON text frames, each `{"v": 3, "type": …}`:
  - worker → core: `hello {ops, capacity, worker_version, models?,
    waits?, content_types?}` (first message; `waits` — how many tasks may
    wait on the LLM outside `capacity`, 0 when omitted; `content_types` —
    per op, the content types it renders, an exact `type/subtype` or a
    whole `type/*`, lower case, at most 64: `{"thumbnails": ["image/jpeg",
    "image/png", "image/webp", "image/gif", "image/tiff", "image/bmp",
    "audio/*"]}`; core stores it per worker, queues `thumbnails` for the
    union of the types of the workers seen within the last 7 days (a
    newly announced type is backfilled) and assigns a task
    only to a worker announcing the content's type; offering `thumbnails`
    without types, the worker is not given the kind), `heartbeat {task_id}` (extends the
    lease; sent every `heartbeat_secs` for each running task), `waiting
    {task_id}` (the task's CPU work is done, it waits on the LLM), `fail
    {task_id, error, retryable}`;
  - core → worker: `welcome {heartbeat_secs}`, `assign {task_id, kind,
    params, content_type, size, name?}` — only the inputs the op needs,
    never a path, a storage or the content hash — and `cancel {task_id}`
    (the lease is gone; the result would be refused).
  Core pushes at most `capacity` tasks at a time — not counting up to
  `waits` tasks reported `waiting`, and then at most `waits` `analyze`
  tasks at once — and refills as tasks finish. WebSocket pings keep the connection alive; core drops a
  connection silent for 90 s.
- **Data — plain HTTP(S)**, same Bearer token, valid only for a task leased
  to this worker (404 otherwise — the worker drops the task without a
  `fail`; 409 = content being re-hashed or changed while read, retried):
  - `GET /api/worker/tasks/{id}/content` — the file, `Range` supported (the
    `metadata` op fetches the first 256 KiB and reads the whole file only
    when the EXIF block is not in it — up to 256 MiB; a larger image with
    no EXIF in its head fails permanently, where core's own fallback would
    read it whole);
  - `POST /api/worker/tasks/{id}/result` — for `metadata`
    `application/json` `{"v": 3, "kind": "metadata", "latitude",
    "longitude", "date_unix", "custom": {"exif": {…}}}`; for `thumbnails`
    one `multipart/form-data` body with an `image/webp` part per size, named
    `mini`, `small` and `large` (`api::thumbnail_multipart`). Core requires
    all three, each at most 2 MiB and starting with the WebP signature, and
    writes nothing otherwise (400/413).
  For `faces`: `application/json` `{"v": 3, "kind": "faces", "faces":
  [{"bbox": {"x","y","w","h"}, "landmarks": [[x,y]×5], "score",
  "embedding": [f32; dim]}], "detector": {"id","version"}, "model":
  {"id","version","dim"}}` — box and landmarks normalised (0..1) to the
  EXIF-oriented image; core checks the model is the task's, the dimension,
  finite values, unit norm, coordinates in range and at most 100 faces
  (400 otherwise; 409 when the image already has a different number of
  faces — the retry is assigned the stored ones). No faces is an empty
  list.
- **Liveness and leases**: the connection is the worker's liveness. When it
  ends, core returns the worker's leased tasks to the queue at once; after a
  reconnect the worker simply gets new assignments. The claim's attempt
  stays counted, so a task whose worker keeps dying (e.g. an image that
  crashes it) is `failed` after the attempts cap; once fixed, re-run it with
  `POST /api/storage/{id}/hash?path=…&mode=force`, which re-arms its
  `metadata` task. The worker reconnects
  as well after 90 s without any frame from core (core pings every 30 s).
  `CAPACITY` bounds the ops running in the process: an op that outlives its
  task keeps its slot until it returns, and new assignments wait for one.
  A second `assign` of a task already running is ignored. The reconnect
  backoff (`RECONNECT_MIN_SECS` doubling to `RECONNECT_MAX_SECS`) starts
  over after every session core welcomed.
  While a worker serving `metadata` (or `audio_meta`) was connected within
  `BYTEBURROW__WORKER_GRACE_SECS` (core, default 120 s), core's own runner
  leaves that kind to the workers.

## Code layout

Flat, one crate (ADR 0010 decision 5):

```
src/
  lib.rs      features: `api` (contract + EXIF + media probe, shared with core),
              `client` (default) and `test-fixtures` (tiny media files for tests)
  api.rs      protocol messages and results
  exif.rs     EXIF extraction (also core's fallback path)
  media.rs    audio tags (lofty) and the MP4/Matroska probe (also core's
              fallback path); media/reader.rs: `Read + Seek` over ranged
              fetches; media/fixtures.rs: MP3/FLAC/MP4/WebM built in code
  api/audio_meta.rs  the audio_meta contract: result, text cleaning, validation
  ops/audio_meta.rs  the `audio_meta` op over ranged content requests
  config.rs   BYTEBURROW_WORKER__* configuration
  client.rs   WebSocket control loop, reconnect with backoff
  http.rs     data requests (content, result)
  ops.rs      `Op` trait, `Output` (JSON or thumbnails), `all()` and the `metadata` op
  ops/thumbnails.rs  the `thumbnails` op: decode (pixel limit), EXIF orientation,
              resize (long edge 128/384/1280, never upscaled), lossy WebP;
              the types it announces (`RENDERED_TYPES`)
  ops/analyze.rs     the `analyze` op: colours on the CPU, the LLM call as its
              wait step; ops/analyze/colors.rs: palette naming (CIELAB ΔE)
  llm.rs      the chat-completions client and the keyword-list parser
  api/analyze.rs     the analyze contract: palette, result validation, keyword
              normalisation
  ops/faces.rs       the `faces` op; ops/faces/: models.rs (pinned downloads,
              SHA-256), detect.rs (YuNet), align.rs (5-point similarity
              transform), embed.rs (SFace, FaceONNX)
  api/faces.rs       the faces contract: known models, params, result validation
  main.rs     the binary
```

A new op is a type implementing `ops::Op` added to `ops::all()`; core
assigns its kind once it is in core's `queue::WORKER_KINDS`.

Core depends on this crate with `default-features = false, features =
["api"]`, so the client dependencies (tokio-tungstenite, ureq, rustls, and
the `image` and `webp` crates) never reach the core binary built for the
router. libwebp is compiled from the sources bundled with `libwebp-sys` and
linked statically — no system library, also in the musl release build. TLS (`wss://`, `https://`)
uses rustls with the aws-lc-rs provider only.

## STL

ASCII and binary STL meshes (`model/stl`, #124) are drawn by the op's own
small software rasteriser (`src/ops/thumbnails/stl.rs`, pure Rust, no
dependency): a fixed isometric view from the front-right-top corner (Z up),
the model fitted and centred on a transparent canvas at the largest size
(1280 px on the long edge), flat Lambert shading (one directional light +
ambient, two-sided) and a depth buffer; the smaller sizes are scaled from
it. Every cost is bounded up front or inside the loop, linear in the input:

| Limit | Value | Checked |
|---|---|---|
| File size | 64 MiB | before the content is fetched |
| Triangles | 1 000 000 | binary: from the header, after checking it against the file size; ASCII: while parsing |
| Pixel tests | 2²⁸ (~160 full canvases; a bound on work, several times slower on armv7 than on x86) | before each row of a triangle (one per row plus the row's pixels between its edges, clipped to the canvas) |

Memory is the triangles (36 bytes each) plus one canvas and one depth buffer
at 1280 px. Over a limit the task fails permanently (`task.last_error`). A
file that is no drawable mesh — neither layout, a truncated or malformed
facet, an ASCII solid without its closing `endsolid` (a file cut between
facets), a NaN or infinite coordinate, no triangles, a degenerate shape —
is "no thumbnails". An ASCII solid may be written on one line or with `\r`
line ends; its name is skipped.

## SVG

SVG is **not rendered** (#155): core detects `image/svg+xml` by its markup
and shows the type icon, and the worker does not announce the type. An
in-process rasteriser (resvg) was tried in #124 and dropped — review kept
finding CPU and memory denials of service in untrusted markup, and a render
thread cannot be killed; when revisited it would run in a child process
with rlimits and a kill on timeout.

Content over any renderer limit (an image over the pixel limit, an image
over the read limit, an STL over one of its limits) fails permanently **by design** — `task.last_error`
says which limit, clients show the type icon as for no thumbnails;
content that does not decode is "no thumbnails".

## Audio and video

The `audio_meta` op (#99, [ADR 0010](../docs/adr/0010-stateless-processing-worker.md);
it feeds the UPnP/DLNA libraries of
[ADR 0022](../docs/adr/0022-upnp-dlna-access-method.md)) runs for audio and
video content:

- **Audio** (`lofty`, pure Rust: MP3, FLAC, Ogg/Opus, WAV, AIFF, M4A, AAC,
  APE, WavPack, …): title, artist, album, album artist, track and disc
  number, genre, year, duration and whether there is embedded cover art.
  Text is stripped of control characters, trimmed and cut to 256
  characters.
- **Video**: a light probe of MP4/QuickTime (`mvhd`, the video track's
  `tkhd`) and Matroska/WebM (`Info`, `Tracks` up to the first cluster):
  duration, resolution and the container's creation time. Other formats
  (AVI, MPEG-TS, …) give no data and the task is done.
- The file is read through ranged content requests (256 KiB blocks, at most
  128 MiB per task), so a large video costs a few requests.
- Result: `{"v": 3, "kind": "audio_meta", "audio": {…}}` or `"video":
  {"container", "duration_ms", "width", "height", "recorded_at"}`, or
  neither. Core validates it and stores it in its `audio`/`video` tables.
- Cover art: a `thumbnails` task of audio content renders the embedded
  picture (the front cover, else the first one) like an image; no picture
  means no thumbnails.

Core runs the same extraction itself while no worker serving `audio_meta`
is connected, and backfills the audio and video stored before the op
existed (`audio_meta_backfill`).

## Colours and keywords

The `analyze` op (#121, [ADR 0010](../docs/adr/0010-stateless-processing-worker.md))
decodes the image (EXIF-oriented, the `THUMBNAIL_MAX_PIXELS`
limit) and names its three dominant colours from a fixed 29-colour palette
(`black`, `white`, `gray`, …, `sky blue`, `navy`, `lavender`) with their
pixel shares — core stores them in `meta.custom.colors`. With
`LLM_URL` set it also sends the image, downscaled to 512 px as a JPEG, to a
vision LLM and stores the keywords it answers in `meta.keywords` (up to 20
are kept, lowercased, trimmed of quotes and punctuation, deduplicated, at
most 40 characters each). Precision over recall: no keyword is better than
a wrong one, so the prompt asks only for keywords the model is confident
are clearly visible, suggests about 5 (a recommendation, not a target;
0–20 are fine), and tells it to answer `[]` when unsure and never to guess
places, names, dates or events it cannot see. An empty array is stored as
no keywords.

The LLM is optional and never fails a task: without one, on a timeout, an
HTTP error or an answer without a JSON keyword list, the colours are stored
and the task is done without keywords; force the file's processing again
(`POST /api/storage/{id}/hash?path=…&mode=force`) once the LLM works. LLM
requests run one at a time and without holding a `CAPACITY` slot: once
the colours are done the task is reported `waiting` and, like in core, no
longer counts against `CAPACITY` (it is still heartbeated), so a slow LLM
never holds up thumbnails, metadata or faces. A worker with an LLM takes
one `analyze` task at a time (`waits: 1` in its hello). A task cancelled
by core, or orphaned by a dropped connection, skips its LLM call if it has
not started; a call already in flight runs out (at most `LLM_TIMEOUT_SECS`)
and its result is not posted; a late event of a cancelled run never
touches the same task assigned again. Images stored
before the op existed get their `analyze` task from core's one-off
`analyze_backfill`.

A llama.cpp server with a vision model, e.g. Qwen2.5-VL:

```bash
llama-server -m Qwen2.5-VL-7B-Instruct-Q4_K_M.gguf \
  --mmproj mmproj-Qwen2.5-VL-7B-Instruct-f16.gguf \
  --host 127.0.0.1 --port 8080 --jinja
BYTEBURROW_WORKER__LLM_URL=http://127.0.0.1:8080/v1 byteburrow-worker
```

Each request carries `chat_template_kwargs: {"enable_thinking": false}`
(reasoning models answer at once), a low temperature and a bounded
`max_tokens`.

## Faces

The `faces` op (#120, [ADR 0020](../docs/adr/0020-face-recognition-cycle.md))
decodes the image (EXIF-oriented, the `THUMBNAIL_MAX_PIXELS` limit), runs
**YuNet** on a 640×640 canvas (the image scaled down to fit, never up;
score ≥ 0.9, NMS IoU 0.3), aligns every face by its five landmarks onto the
standard ArcFace/SFace reference points (least-squares similarity
transform, bilinear warp to 112×112) and embeds it with the task's model,
L2-normalised. When core already stored faces for the image (another
model detected them), the assignment carries them and detection is
skipped. The worker announces the models it serves in its hello (`models:
{"faces": ["sface/2021dec", …]}`); core assigns a `faces` task only to a
worker serving its model.

| Model | Identity | Dim | Input | Source | License |
|---|---|---|---|---|---|
| YuNet (detection) | `yunet/2023mar` | — | 640×640 BGR 0–255 | [`opencv/face_detection_yunet`](https://huggingface.co/opencv/face_detection_yunet) at commit `3cc26e7f1014a5ee5d74a42acee58bafc9d0a310`, `face_detection_yunet_2023mar.onnx`, SHA-256 `8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4` | MIT (© 2020 Shiqi Yu) |
| SFace (embedding, active) | `sface/2021dec` | 128 | 112×112 RGB 0–255 | [`opencv/face_recognition_sface`](https://huggingface.co/opencv/face_recognition_sface) at commit `3d7082438a6e4551e840c9b2bb60b71e8da4b524`, `face_recognition_sface_2021dec.onnx`, SHA-256 `0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79` | Apache-2.0 |
| FaceONNX ResNet-27 (optional) | `faceonnx-recognition-resnet27/1` | 512 | 128×128 BGR `(p − 127.5) / 128` | local file only (`FACEONNX_MODEL`) | see below |

**Downloads.** On start the worker connects and serves its other ops at
once while a background thread resolves YuNet and SFace; when they are
loaded it reconnects to announce `faces` (and its models) in a new hello.
A download that stalls fails after 10 minutes. A file in
`MODEL_DIR` is used when its SHA-256 matches the pinned digest; a missing
one is downloaded from the pinned URL (the revision is a fixed commit, never
`main`), checked and written atomically (temp file + rename). A digest
mismatch — downloaded or cached — refuses the `faces` op: the worker logs
why, does not announce `faces` and keeps running its other ops (delete a
corrupt cached file to download it again). `FACE_DETECT_MODEL` /
`FACE_EMBED_MODEL` point at local files used as is (offline hosts). The
model files are never committed (`*.onnx` is gitignored). Tests never
download them: the end-to-end test is `#[ignore]`d and runs with local files:

```bash
BYTEBURROW_WORKER_TEST_MODEL_DIR=/path/to/models \
BYTEBURROW_WORKER_TEST_FACE_IMAGE=/path/to/photo-with-a-face.jpg \
  cargo test -p byteburrow-worker real_models -- --ignored
```

**FaceONNX provenance — read this first.** The optional
`recognition_resnet27.onnx` (FaceONNX, <https://github.com/FaceONNX/FaceONNX>,
`1×3×128×128` input, 512-dim output; formerly served by
`services/face-embed`) has **no verified download source**: no hash, author
or original file name of the blob is recorded, so its provenance and license
terms are unknown and it is never downloaded. It exists to compare a second
model on your own photos (ADR 0020 decision 3): point `FACEONNX_MODEL` at a
copy you obtained yourself, and add it to core's `BYTEBURROW__FACE_MODELS`
so its tasks are queued for every image. Do not substitute a differently
trained checkpoint under the same identity — its embeddings would not be
comparable with the stored ones. Its crops are aligned to the same reference
points scaled to 128×128.

**Runtime.** tract (pure Rust, CPU, no GPU, no system ML libraries): it adds
no C dependency, so the x86_64 musl release job is unchanged. Memory: an image decoded like for
thumbnails plus one 640×640 canvas and a 112² crop per face.
