# 0022. UPnP/DLNA access method

Status: Proposed
Validated by: —
Date: 2026-12-30

## Context

ADR 0015 lists UPnP/DLNA as the access method for media playback on TVs and
players. Smart TVs, AV receivers and players such as VLC or Kodi find media
servers on the LAN with SSDP, browse them with the UPnP ContentDirectory
service and stream the files over plain HTTP. They have no login: DLNA has
no authentication.

ByteBurrow runs on a Turris Omnia (ARMv7, 1–2 GB RAM, static musl), so the
server must be small and must not decode or transcode media. Storages are
local directories or S3 buckets (ADR 0021), so every byte has to go
through the backend-independent read API (`Storage::stat` + `read_range`).

The libraries a TV shows need more than the folder tree: photos by date
(the photo library already has EXIF dates), and music and movies, for
which ByteBurrow has had no metadata so far.

## Decision

1. **Our own minimal implementation**, no DLNA or UPnP server crate:
   - SSDP on multicast UDP `239.255.255.250:1900`: `NOTIFY` `ssdp:alive`
     and `ssdp:byebye`, and unicast answers to `M-SEARCH`.
   - The device description (`urn:schemas-upnp-org:device:MediaServer:1`).
   - ContentDirectory:1 with `Browse` (`BrowseMetadata` and
     `BrowseDirectChildren`, with paging), `GetSearchCapabilities` and
     `GetSortCapabilities` (both may be empty) and `GetSystemUpdateID`.
   - ConnectionManager:1 with `GetProtocolInfo`,
     `GetCurrentConnectionIDs` and `GetCurrentConnectionInfo`.
   - SOAP over HTTP and DIDL-Lite, written and parsed with `quick-xml`,
     which is already in the tree.
   - Media is streamed over HTTP through the read API and the shared
     response builder (`web::content`, with `Range`), so it works for
     local and S3 storages alike. Responses carry the DLNA headers
     `contentFeatures.dlna.org` and `transferMode.dlna.org` and the MIME
     type stored in `entry.content_type`. There is no transcoding.
2. **Exposure.** The server is off unless `BYTEBURROW__DLNA_ADDR` (the
   HTTP listen address) is set. It is for the LAN only, and the docs say
   never to forward it. With no authentication, only storages an admin has
   flagged `dlna` (a new per-storage boolean, default `false`) are exposed,
   and only read-only:
   - Unknown object ids and objects of storages that are not flagged are a
     SOAP fault or a `404`.
   - Media URLs carry opaque entry ids, never a path, so nothing outside a
     flagged storage can be reached and there is no path to traverse.
   - The server runs inside `serve` like the FTP server: one more arm of
     its `select!`, bound at startup, and a bind failure is a startup
     error. It must keep the router's RSS small.
3. **Structure.** The root container holds the folder tree of each
   exported storage and three libraries across all exported storages:
   - **Photos** by year, then month, from the photo library's EXIF dates,
     plus an *Undated* bucket.
   - **Music** by Artist → Album → tracks, by Album, by Genre, and all
     tracks, from the audio tags.
   - **Movies**: all video files by name, and by date.
   - Thumbnails and album art come from the existing public thumbnail
     route (`upnp:albumArtURI`) when a thumbnail exists.
4. **Audio and video metadata: a worker op `audio_meta`** (ADR 0010). For audio it returns title, artist, album, album
   artist, track and disc number, genre, year, duration and whether there
   is embedded cover art. For video it runs a light container probe for
   duration and resolution. Core stores the results in **dedicated tables**
   `audio` and `video`, keyed by content hash, not in `meta.custom`, with
   the indexes the Music and Movies queries need, and garbage-collects
   them with the content. Like EXIF `metadata`, core runs the op itself
   while no worker serving it was seen within `WORKER_GRACE_SECS`. A
   one-off core task (`audio_meta_backfill`) queues it for content that has
   no result yet.

## Consequences

- One more listening TCP port and the SSDP multicast socket (UDP 1900) on
  the router. Every file of a flagged storage can be read by anyone on the
  LAN, which is why flagging is per storage, admin-only and off by
  default.
- A TV only plays what it can decode: no transcoding means some formats
  (for example MKV with DTS audio on some TVs) will not play. The thumbnails
  are WebP, which older TVs may not show as album art.
- Two new tables and a new task kind. Audio and video gain metadata that
  later features (a music player in the SPA) can reuse.
- The DLNA server shares the web runtime's DB pool (2 connections with
  the default `DB_MAX_CONNECTIONS=4`). A library `Browse` can run a few
  grouped counts over a whole media family, so `Browse` actions are
  served one at a time (a semaphore in `DlnaServer`): a TV paging through
  the libraries holds at most one connection and never starves the SPA.
  The fixed grouping containers (Photos, Music and Movies in the root;
  Artists, Albums, Genres and All tracks; All movies and By date) are
  listed without `childCount` (optional in DIDL-Lite), so listing the root,
  *Music* or *Movies* runs no aggregation; their own `BrowseMetadata` and
  `BrowseDirectChildren` still count exactly. Folders and keyed
  containers keep it (their count comes with the listing query). The
  grouped containers (Artists, Albums, Genres, photo years and months,
  Movies by date) still recompute their groups on every page; the manual
  test times them on the Omnia, and if they are slow the next step is
  `LIMIT`/`OFFSET` with `count(*) OVER ()` in SQL or a short-lived cache
  of the group lists.
- Our own SSDP and SOAP code must be kept compatible with real clients.
  The manual test with a TV and VLC (`docs/dlna.md`) is the gate for
  accepting this ADR.

## Implementation (#99)

Status stays **Proposed** until the manual test of
[`docs/dlna.md`](../dlna.md) passes (a TV and VLC, RSS on the Omnia
included).

How the code realizes each decision:

1. **Own implementation** (`src/dlna/`).
   - `ssdp.rs` builds and parses the SSDP messages: `NOTIFY` alive and
     byebye for the five notification types (`upnp:rootdevice`, the device
     UUID, `MediaServer:1`, `ContentDirectory:1` and
     `ConnectionManager:1`), and the `M-SEARCH` answers for `ssdp:all`
     and each of those types. `ssdp_loop.rs` runs it on one UDP socket
     bound to `0.0.0.0:1900` with `SO_REUSEADDR` (so it coexists with
     another SSDP daemon on the router), joined to the group on the
     announce interface. At start it sends byebye and then alive (which
     clears stale caches of an earlier run), repeats alive every 5 minutes
     (`max-age` 1800; each alive burst is sent twice, 200 ms apart, against
     UDP loss), and answers each `M-SEARCH` after a delay of up to
     `min(MX, 3)` seconds — only from LAN sources (private, link-local or
     loopback; for IPv6 unique local, link-local or loopback), so a search
     from the WAN side or a spoofed source gets nothing and the server
     never amplifies traffic. At most 32 answers are pending at once and
     each holds its slot for at least a second, so even `MX: 0` searches
     get at most 32 answers a second. On Linux the socket sets
     `IP_MULTICAST_ALL=0`, so only searches multicast on the joined
     (announce) interface reach it, not those on a WAN with private
     upstream addressing. Byebye is sent again
     when the SSDP loop stops (a drop guard), which `serve` does on
     SIGTERM/SIGINT — its clean-stop arm —, so TVs drop the server at once
     instead of after `max-age`.
   - `description.rs` holds the device description and the two service
     descriptions (SCPD). The device UUID is derived from the friendly name
     and the HTTP port, so it is stable across restarts.
   - `soap.rs` parses the SOAP envelope (the action is the first element
     of the body, its arguments are that element's children) and writes
     responses and UPnP faults (`401` invalid action, `402` invalid
     arguments, `701` no such object, `501` action failed). `control.rs`
     dispatches the actions of both services, and `http.rs` is the router
     (`/description.xml`, `/scpd/*.xml`, `/ctl/*`, `/evt/*`, `/media/{id}`,
     `/thumbnail/{hash}/{size}`). `SUBSCRIBE` on `/evt/*` is accepted with a
     SID so that control points that insist on subscribing keep working,
     but no event is ever sent: `SystemUpdateID` is the server's start
     time. It does not change while files are added or tagged, so a
     control point that caches by it shows a stale tree until the server
     restarts. Kept deliberately: there is no cheap, complete change
     marker — `remove`, `mkdir`, renames and worker results do not pass a
     common hook, and a marker derived from the tables (`max(entry.id)`,
     row counts) misses renames and re-tags while costing scans on the
     Omnia.
   - `didl.rs` writes DIDL-Lite: containers with `childCount` (none on
     the fixed grouping containers, see Consequences), items with
     `upnp:class` by media kind, the music tags, `res` with `size`,
     `duration`, `resolution` and `protocolInfo`, and `upnp:albumArtURI`.
   - `media.rs` serves `GET`/`HEAD /media/{entry_id}` through
     `web::content::file_response`, so `Range`, `ETag` and
     `Content-Type` come from the shared builder. It adds
     `contentFeatures.dlna.org` and `transferMode.dlna.org` (`Streaming`
     for audio and video, `Interactive` for images; a requested mode is
     echoed when it fits).
   - URLs in the DIDL-Lite answers are built from the `Host` of the
     request, so a client gets addresses it can reach; a `Host` without a
     port gets the listener's port (some clients leave it out).
   - The HTTP side serves only LAN peers, by the same rule as SSDP
     (`ConnectInfo`, else `403`), so "LAN only" does not rest on the
     firewall alone — a forwarded port or a global IPv6 address on a `[::]`
     bind is refused.
   - An item has one canonical parent, its folder: listed in a library
     container (`music/tracks`, a year of Photos) its `parentID` is that
     container, but `BrowseMetadata` of the same `i:<entry id>` reports the
     folder (`d:`/`s:`). One id per file keeps the grammar small and
     bookmarks stable; most control points never re-browse an item's
     parent, and a strict one lands in the folder view.
2. **Exposure.**
   - Config: `BYTEBURROW__DLNA_ADDR` (unset or empty = off),
     `BYTEBURROW__DLNA_NAME` (friendly name, default `ByteBurrow`) and
     `BYTEBURROW__DLNA_ANNOUNCE_IP` (the IPv4 address put into `LOCATION`
     and used as the multicast interface; default: the address of the
     interface that routes to the SSDP group). The announce address must
     be a LAN address (private, link-local or loopback), else `serve`
     refuses to start: on a router the route to the group is often the WAN
     default route.
   - Flag: `storage.dlna` (migration `m20261230_000011_dlna_media`),
     settable over `POST`/`PUT /api/storage` and with
     `byteburrow storage add --dlna` and `byteburrow storage dlna <storage>
     on|off`, and shown in `storage list`.
   - Every object lookup (`objects.rs`, `library/`) joins the storage and
     requires `storage.dlna`. Object ids are a small grammar
     (`s:<storage id>`, `d:<entry id>`, `i:<entry id>`, `photos/…`,
     `music/…`, `movies/…`, with tag values percent-encoded and `-` for an
     unknown one; only the canonical form parses). Anything else is fault
     `701`, and so is the id of an entry of a storage that is not flagged,
     of a file that is not media, and a keyed container (an artist, a
     year) that holds nothing.
   - Read-only: only the actions listed above exist. Any other action
     (`CreateObject`, `DestroyObject`, `ImportResource` and so on) is
     fault `401`. The HTTP side has no method that writes.
   - `serve` binds the HTTP listener and the SSDP socket before anything
     else starts. The server is one arm of `serve`'s `select!`.
3. **Structure** (`library/`):
   - The folder tree lists directories and media files (image, audio and
     video content types) of a flagged storage, directories first, by
     name.
   - Photos: years and months from `photo.date` (UTC, like the photo API).
     *Undated* holds the images without a dated `photo` row.
   - Music: from `entry LEFT JOIN audio`, so files not processed yet are
     listed under *Unknown artist*, *Unknown album* and *Unknown genre*
     and in all tracks. Artists and albums go by the album artist (the
     album artist tag, else the track artist): a compilation stays one
     album under its album artist, and the Albums view keys an album by
     album artist and name (`music/albums/<artist>/<album>`), so two
     artists' albums of one name stay two; the unknown album is one
     (`music/albums/-/-`). Albums are ordered by name, tracks by disc,
     track number and title.
   - Movies: video files by name, and by year of `video.recorded_at` (the
     container's creation time), falling back to the file's modification
     time.
   - Indexes (migration `m20261230_000011_dlna_media`): every
     library query lists one media family with the constant condition
     `entry_type = 'file' AND content_type LIKE '<family>/%'` (audio and
     video without their playlist types, `api::PLAYLIST_TYPES` — `.m3u`,
     `.pls`, … are no tracks; the folder tree skips them too) — never a
     bound value, which a partial index cannot match —, and each family
     has a partial `entry` index with exactly that predicate over the base
     name (`lower(regexp_replace(path, '^.*/', ''))`, `id`), the by-name
     order; videos also over `modified_at`. The "listed once, by its
     oldest entry" check is restricted to the same family. So a `Browse`
     reads only the family's entries, never the whole `entry` table
     (checked with `EXPLAIN` on 200 000 seeded entries: Artists, All
     tracks, All movies, By date, an artist and the photo years scan no
     `entry` sequentially). The "oldest entry" is now the oldest of the
     family: an entry whose bytes were never read (no content type) is not
     listed, so it no longer counts either. `audio` is indexed
     by `(COALESCE(album_artist, artist), album)`, `album` and `genre`,
     `video` by `recorded_at`, `photo` by `date` (the Photos year and
     month ranges).
   - Content held by several entries is listed once per library (the
     oldest entry).
   - Paging: `StartingIndex` and `RequestedCount` (`0` = all, at most 500
     per answer; `TotalMatches` tells the client there is more).
     `SortCriteria` and `Filter` are ignored (empty sort capabilities, all
     properties).
   - Album art and thumbnails: the public thumbnail handler is also
     mounted on the DLNA listener (`/thumbnail/{hash}/{size}`), so the
     `albumArtURI` uses the address the client already reaches.
4. **`audio_meta`**: ADR 0010 (section "Implementation: audio tags and video probe") records the op, the tables, the fallback, the
   backfill and the cover art.

Validated in code by: the `audio_meta` tests listed in ADR 0010 (section "Implementation: audio tags and video probe"), and

- `src/dlna/ssdp.rs` unit tests: every `NOTIFY` and `M-SEARCH` answer, and
  the parser (methods, headers, `MX`, targets that are not ours);
- `src/dlna/soap.rs`, `didl.rs` and `objects.rs` unit tests: envelope
  parsing, faults, escaping, object id round trips and refusals;
- `src/dlna/ssdp_loop.rs` unit tests: only LAN sources are answered (IPv4
  and IPv6);
- `src/dlna/http.rs` unit tests: a `Host` without a port gets the
  listener's;
- `tests/integration/dlna_integration.rs`: the in-process server on an
  ephemeral port with a scratch database — the description and SCPDs,
  `Browse` of every root container and every library level, paging,
  `BrowseMetadata`, unknown ids, a storage that is not flagged invisible
  everywhere, a media URL of a storage that is not flagged `404`, `Range`
  streaming with the DLNA headers, refused write actions, the
  ConnectionManager actions, and peers outside the LAN refused with `403`;
- `tests/integration/dlna_library_integration.rs`: Music by album artist
  (a compilation, two albums of one name, the one unknown album), and an
  S3 storage browsed and streamed with `Range` and the DLNA headers.

Still to validate by hand: a TV and VLC finding the server, browsing every
container and playing music, a movie and photos, and RSS on the Omnia.
