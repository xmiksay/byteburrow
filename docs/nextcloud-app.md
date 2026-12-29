# Nextcloud Android app — setup and manual test

ByteBurrow speaks enough of Nextcloud for the **Nextcloud Android app** to
log in and auto-upload photos and videos ([ADR 0017](adr/0017-nextcloud-photo-sync-endpoint.md),
#95). ADR 0017 stays *Proposed* until the test below passes on a real phone;
record the result (app version, date, RSS numbers) in the ADR when it does.
iOS is not covered yet.

## Before you start

- ByteBurrow reachable from the phone over HTTPS, e.g. `https://cloud.example.org`.
  `BYTEBURROW__BASE_URL` must be that public URL: Login Flow v2 hands it to the
  app as the server address and builds the browser link from it.
- Behind a reverse proxy, pass `/status.php`, `/ocs/…`, `/index.php/…`,
  `/login/v2/…` and `/remote.php/…` through unchanged (no path rewriting),
  and allow request bodies of at least the app's chunk size (40 MB on Wi-Fi).
- A user with at least one storage they own, share a group with, or received
  a writable share in (an admin sees every storage).

## 1. Log in (Login Flow v2)

1. Install the Nextcloud app from Google Play or F-Droid.
2. *Log in* → enter the server URL (`https://cloud.example.org`).
3. The app opens the browser at `/login/v2/flow/…`. The page shows the
   device name (the app's `User-Agent`), the IP address the login was
   started from and how long ago. Grant only a request you started
   yourself: whoever starts a flow receives the app password.
4. Enter the ByteBurrow username and **account password**, then confirm
   *Grant access*. The page says access was granted; return to the app.
5. The app is logged in. In the web UI → user menu → *App passwords* there is a
   new entry named after the device. The account password never reaches
   the app; the app only knows this app password.

Expected failures: a wrong password re-shows the form with an error (after
several failures 429 "Too many failed attempts"); the link expires after
20 minutes or a server restart — start again from the app. If the app
missed the answer to its poll (network drop right after *Grant access*),
the app password exists but the app never got it: log in again and
revoke the unused entry of the same name under *App passwords*.

## 2. Browse

The app's root lists one folder per storage (named after the storage; a
storage you only reach through shares appears as each shared folder,
named `Storage (folder)`). The root itself is **read-only**: creating,
uploading, renaming or deleting at the top level fails with *"The top
level is read-only …"* (HTTP 403). The one exception: creating a folder
that already exists at the top level answers 405 ("already exists"), as
for any existing folder — the app creates each segment of its upload
path and goes on at a 405; nothing is created.

The folder names stay the same while the storages and shared folders keep
their names. **Renaming a storage or a shared folder renames its
top-level folder** (as does getting the whole storage instead of a share
of it): the auto-upload folder then no longer exists and uploads fail —
pick it again in the app.

## 3. Choose the upload folder

The app's default auto-upload folder `/InstantUpload` is at the top level,
so it **fails** (403). Set it once inside a storage:

1. App → *Settings* → *Auto upload* → the camera folder → ⋮ → *Configure*.
2. *Remote folder* → pick a storage → create/pick a folder inside it,
   e.g. `/Family/Photos/Phone`.
3. Enable the folder.

## 4. Upload a photo and a > 1 GB video

1. Take a photo. Within the auto-upload interval it appears in
   `/Family/Photos/Phone` — in the app, in the web UI and in the storage
   directory on disk; the Photos page shows it once its metadata and
   thumbnail tasks ran.
2. Record (or copy to the camera folder) a video larger than 1 GB. The app
   uploads it in chunks (chunked upload v2): the chunks go to
   `.byteburrow-upload-nc-…` in the root of the target storage, then
   `MOVE …/.file` assembles them into the destination file. The storage
   needs free space for about **twice the video's size** during the
   upload: the chunks stay until the assembled file is complete.
3. Check the result: the file size on disk equals the phone's, and the web
   UI shows the video. No `.byteburrow-upload-nc-…` directory is left in
   the storage root.

### RSS on the router

While the video uploads and while it is assembled, watch the server's
resident memory on the router — it must stay flat (chunks are streamed to
disk and assembled with 64 KiB reads, never buffered):

```bash
scripts/measure-rss.sh            # copy it to the router; or: watch -n1 'grep VmRSS /proc/$(pidof byteburrow)/status'
```

Note the baseline, the peak during chunk upload and the peak during
assembly; the difference should be a few MB at most.

## 5. Revoke

1. Web UI → user menu → *App passwords* → delete the device's entry (or
   `DELETE /api/user/me/app-passwords/{id}`).
2. Pull to refresh in the app: the next request fails with 401 and the
   app asks to log in again. Uploads stop.

## Notes

- Interrupted chunked uploads resume: the app lists the chunks already on
  the server (`PROPFIND` of the upload) and sends the rest. An upload left
  for 24 h is removed (swept at server start, when a new upload starts, and
  by the storage scan); resuming it (the app's `MKCOL`) keeps it fresh.
- `OC-Total-Length` above `BYTEBURROW__MAX_UPLOAD_BYTES` (default 4 GiB) is
  refused with 413.
- At most 8 chunked uploads per user may be pending at once; a further one
  is refused with 507 until one finishes, is cancelled or is swept.
- An upload holds at most 10000 chunks, numbered 1 to 10000 as in
  Nextcloud (a chunk number outside that range is a 400). With the app's
  chunk size that is far above any video.
- The `.byteburrow-upload-nc-…` directories are not files of the storage:
  web UI, REST and WebDAV neither list, read nor delete them (404), not
  even for a user who has the whole storage.
- The file's modification time is the upload time (`X-OC-MTime` is
  ignored); photo dates come from EXIF.
