# UPnP/DLNA media server

ByteBurrow can act as a UPnP/DLNA media server (ADR 0022, #99), so that
smart TVs, AV receivers and players such as VLC or Kodi find it on the LAN,
browse it and play its photos, music and videos.

- **Off by default.** The server starts only when `BYTEBURROW__DLNA_ADDR`
  is set.
- **No login.** DLNA has no authentication, so anyone on the LAN can browse
  and play what is exposed. Only storages an admin has flagged `dlna` are
  exposed, and only read-only: there is no upload, delete or rename. Never
  forward the port from the internet.
- **No transcoding.** Files are streamed as they are (with HTTP `Range`, so
  seeking works). A TV plays only the formats it decodes itself.

## What a client sees

The root container holds three libraries across all exported storages,
then the folder tree of each exported storage:

| Container | Content |
|---|---|
| **Photos** | Images by year, then month, of their EXIF date (newest first), plus *Undated* for images without one. |
| **Music** | *Artists* → albums → tracks, *Albums* → tracks, *Genres* → tracks, and *All tracks*. Artists and albums go by the album artist (the album artist tag, else the track artist), so a compilation is one album and two artists' albums of the same name are two. Tracks are ordered by disc and track number. Untagged files, and files not processed yet, are under *Unknown artist*, *Unknown album* and *Unknown genre*. |
| **Movies** | *All movies* by name, and *By date*: years of the recording date (the container's creation time, else the file's modification time). |
| *storage name* | The storage's folders and media files (images, audio, video), folders first, by name. Other files are not listed. |

Music and Movies use the audio tags and video properties of the
`audio_meta` task (ADR 0010 amendment 2026-12-30): a processing worker
extracts them, or core does when no worker is connected. Content stored
before the feature existed is processed once after the upgrade
(`audio_meta_backfill`, which also queues the cover-art thumbnails of
older audio files). Until then, its files are listed by file name
under *Unknown artist*. The same file stored twice appears once in a
library and twice in the folder tree.

Album art and photo thumbnails are the WebP thumbnails the processing
worker renders (for audio files, from their embedded cover art). Without a
worker there is no art. Some older TVs do not show WebP.

## Server setup

```bash
# The HTTP listen address of the media server: the host's LAN address.
BYTEBURROW__DLNA_ADDR=192.168.1.1:8200
# The name TVs show (default: ByteBurrow).
BYTEBURROW__DLNA_NAME=Home cloud
# Optional: the IPv4 address announced in SSDP and used for multicast.
# Unset = the address of the interface that routes to 239.255.255.250.
# Set it on a router with several interfaces (LAN, guest, WAN).
# BYTEBURROW__DLNA_ANNOUNCE_IP=192.168.1.1
```

The announce address must be a LAN address (private `10/8`,
`172.16/12`, `192.168/16`, link-local or loopback); otherwise startup
fails. On the **Omnia** (and any router) the route to the SSDP group is
often the WAN default route, so set `BYTEBURROW__DLNA_ADDR` to the
router's **LAN address** (e.g. `192.168.1.1:8200`) — the recommended
default on any router, not just an option. With `0.0.0.0:8200` the HTTP
side listens on every interface, the WAN included, and a WAN that uses
private addressing (double NAT, an ISP's LAN) counts as "LAN" below, so
only the firewall would then keep the upstream network out; startup logs
a warning for an unspecified address. `BYTEBURROW__DLNA_ANNOUNCE_IP`
alone fixes only the announcement, not the listener. Searches (`M-SEARCH`) and HTTP requests (browsing, media)
are answered only when they come from a LAN address (IPv4 private,
link-local or loopback; IPv6 unique local `fc00::/7`, link-local or
loopback) — others get nothing or `403`, whatever the firewall lets
through. Answers to searches are capped at 32 a second.

Restart `byteburrow serve`. The log shows `DLNA server listening` and
`DLNA server announced over SSDP`. If the port is taken, or the SSDP socket
cannot join the multicast group, startup fails and names the setting.

Besides the TCP port, the server binds **UDP 1900** (SSDP) on all
interfaces, with `SO_REUSEADDR`/`SO_REUSEPORT`, so it can run next to
another SSDP daemon (minissdpd, miniupnpd). It announces itself every
5 minutes (each announcement sent twice) and answers searches by unicast.

The DLNA server uses the web server's DB pool (2 connections with the
default `BYTEBURROW__DB_MAX_CONNECTIONS=4`). It answers one `Browse` at a
time, so a TV browsing the libraries holds at most one of them and the
web UI keeps the other; a second client's `Browse` waits for the first.
On a clean stop (SIGTERM, e.g. `/etc/init.d/byteburrow stop` or
`systemctl stop`, or Ctrl-C) it says `ssdp:byebye`, so TVs drop it at once.

### Exposing a storage

Flag each storage to expose (admin only):

- In the web UI: *Storages* → create or edit → the *DLNA* checkbox (the
  list shows the flag in its *DLNA* column).
- With the API: `PUT /api/storage/{id}` with `{"dlna": true}` (or
  `"dlna": true` in the create request).
- With the CLI: `byteburrow storage dlna <name|id> on` (or `off`), or
  `byteburrow storage add … --dlna`. `byteburrow storage list` shows the
  flag.

Unflagging takes effect at once: the storage disappears from every
container, and its media URLs answer `404`.

### Firewall (Turris Omnia / OpenWrt)

Allow the HTTP port and SSDP from the LAN zone only, for example in
`/etc/config/firewall`:

```
config rule
        option name 'ByteBurrow DLNA HTTP (LAN)'
        option src 'lan'
        option proto 'tcp'
        option dest_port '8200'
        option target 'ACCEPT'

config rule
        option name 'ByteBurrow DLNA SSDP (LAN)'
        option src 'lan'
        option proto 'udp'
        option dest_port '1900'
        option target 'ACCEPT'
```

Do **not** add a port forward from `wan`. Multicast must reach the TV:
on a Wi-Fi with *client isolation* or *multicast to unicast* turned off for
it, or on a separate VLAN, the TV will not find the server (it can still
be added by hand in VLC, see below).

## Clients

- **VLC**: *View → Playlist → Local Network → Universal Plug'n'Play*. The
  server appears under its name.
- **Kodi**: *Videos/Music → Files → Add source → Browse → UPnP devices*.
- **TVs**: usually *Source*/*Input* → *Media server* or a "DLNA"/"Media"
  app.
- Clients find the server only through SSDP multicast. If it is blocked,
  `curl http://<router>:8200/description.xml` still answers, which tells a
  firewall problem from a server problem.

## Troubleshooting

- The server does not appear: check that UDP 1900 is open from the LAN,
  that `BYTEBURROW__DLNA_ANNOUNCE_IP` is the address on the TV's network,
  and look for `SSDP send failed` in the log. `curl
  http://<router>:8200/description.xml` must answer the device description.
- A folder is empty: only image, audio and video files are listed, and only
  in storages flagged `dlna`.
- Music is under *Unknown artist*: the file has no tags, or `audio_meta`
  has not run yet (check the task queue; core runs it while no worker is
  connected).
- A file does not play: the TV does not decode its format (no
  transcoding). Try VLC.

## Manual test checklist (validates ADR 0022)

ADR 0022 stays *Proposed* until this checklist passes with a real TV and
VLC:

1. Set `BYTEBURROW__DLNA_ADDR` and restart. The log shows
   `DLNA server listening`. With a port that is taken, startup fails and
   names the setting.
2. Flag one storage that holds music (tagged MP3/FLAC with cover art),
   photos and a few videos (MP4 and MKV). Leave another storage unflagged.
3. **VLC** on a laptop finds the server under *Universal Plug'n'Play*
   within a few seconds. Stop ByteBurrow: VLC drops it at once (byebye).
   Start it again: VLC shows it again without a restart of VLC.
4. Browse every root container: *Photos* (years, months, *Undated*),
   *Music* (*Artists* → album → tracks in track order, *Albums*,
   *Genres*, *All tracks*), *Movies* (*All movies*, *By date*), and the
   storage's folders. The unflagged storage appears nowhere.
5. Play a track and seek in it, play a movie and seek, open a photo. Album
   art shows for a track with cover art (with a worker connected).
6. **TV**: the TV finds the server, browses the same containers, plays a
   track, an MP4 and shows photos. Note the TV model and any format it
   cannot play in the PR or issue.
7. Unflag the storage in the web UI. A refresh on the TV or in VLC shows it
   gone, and a playing file stops at the next request.
8. **RSS on the Omnia:** run `scripts/measure-rss.sh` (see
   [deployment-omnia.md](deployment-omnia.md)) idle with DLNA on, then
   while the TV streams a movie of a few GB and VLC browses *All tracks* of
   a large library. The server's RSS stays flat (the stream goes through
   the read API in chunks; a browse answers at most 500 objects). Note the
   numbers in the PR or issue. Also time a `BrowseDirectChildren` of
   *Music* and of *Music → Artists* on a library of tens of thousands of
   tracks (each counts or groups the whole audio family for `childCount`;
   if it takes seconds, cache the group lists per family or drop
   `childCount` there) and note the timings.
   Time the other grouped containers the same way on a realistic library
   (tens of thousands of photos and tracks): the root, *Music → Albums*,
   *Music → Genres*, *Photos* (years) and a year's months, *Movies → By
   date*. Each page recomputes its groups; if a page takes seconds, push
   `LIMIT`/`OFFSET` into the grouped SQL (`count(*) OVER ()` for the
   total) or cache the group lists until the next `SystemUpdateID`.
   While a core fallback runs `audio_meta` on tracks with large embedded
   cover art, RSS rises transiently by the pictures' size (the tag read
   keeps them in memory to set `has_cover`; one task at a time with
   `TASK_CONCURRENCY=1`).
9. From a laptop, check that nothing writes: a SOAP `DestroyObject` or
   `CreateObject` to `/ctl/ContentDirectory` is fault `401`, and `PUT` or
   `DELETE` on a media URL is `405`.
