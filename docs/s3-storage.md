# S3 storages (MinIO, Garage)

A storage can keep its files in a bucket on a self-hosted S3 server instead
of a local directory (ADR [0021](adr/0021-s3-storage-backend.md), #97). Every
door — the SPA, raw downloads, the index, public links, WebDAV, the
Nextcloud app, FTP drops and the processing worker — serves it like a local
storage. ByteBurrow must be the **only writer** of the bucket prefix: files
added there by other tools are not picked up (no scan, no inotify).

## What ByteBurrow stores in the bucket

| Storage path | Object key |
|---|---|
| file `photos/a.jpg` | `<prefix>/photos/a.jpg` |
| directory `photos` | nothing — a folder exists in the bucket only through its files' keys |
| a Nextcloud chunked upload in progress | `<prefix>/.byteburrow-upload-nc-{user}-{id}/…` (swept after 24 h) |
| the destination of a running overwriting move | `<prefix>/.byteburrow-upload-ow-{uuid}/…` (restored at startup after a crash) |

Keys are the storage paths exactly (no escaping: a file `100%.txt` is the
object `<prefix>/100%.txt`). Objects written before #131 under a name with
`%`, `#`, `?` or another character `object_store` escaped are not found
under their new keys — re-upload such files.

The database is the source of truth for the tree: an object without an
`entry` row is ignored. A folder is only an entry (#133): an empty folder
made in ByteBurrow works everywhere in ByteBurrow but is invisible to
other S3 tools (`mc ls` shows a folder only once it holds a file).
Directory marker objects (keys ending in `/`) are never written; ones an
older version or another tool left are ignored and never deleted —
remove them with the provider's tools if they bother you. A move or copy is a server-side copy per object
(not atomic); a crash can leave stray objects behind, and a file without
its bytes only in the overwrite case below, which startup repairs. Two
rarer cases (ADR 0021):

- A replacing upload whose final DB commit fails — or whose completion
  succeeds on the server while ByteBurrow sees an error (a timeout, a lost
  response) — leaves the new bytes under the old entry (old hash and size);
  reads of that file fail or mismatch until it is uploaded again or
  deleted — there is no scan to repair it. A new file in the same situation
  leaves only an invisible object without an entry.
- A new file (`put_new`: FTP drops) is completed with `If-None-Match: *` on
  top of ByteBurrow's own path lock. When the bucket still holds an object
  no entry claims at that key (one of the leftovers above), the server
  refuses (412); ByteBurrow then replaces it and logs *An S3 object no
  entry claims was at the key of a new file*. A server that does not
  implement the condition and answers `501 NotImplemented` gets the write
  again without it (logged: *The S3 server refused a conditional write*);
  the path lock is the guarantee either way.
- A WebDAV `MOVE`/`COPY` with `Overwrite: T` sets the destination's objects
  aside under `<prefix>/.byteburrow-upload-ow-{uuid}/` while it runs (reads
  of the destination fail meanwhile) and puts them back when it fails. If
  even that fails, the log names the prefix that still holds them —
  restore by copying them back with the provider's tools. After a crash
  mid-move, `serve` restores them at startup ([below](#recovering-set-aside-objects)).

**File size**: `BYTEBURROW__MAX_UPLOAD_BYTES` is the only limit, as on a
local storage (also for Nextcloud chunked uploads), up to S3's own 5 TiB
per object. An upload goes in at most 10 000 parts of
`max(5 MiB, MAX_UPLOAD_BYTES / 10000)`, and up to three parts are held in
memory at once: the default 4 GiB uses 5 MiB parts, only a limit over about
48 GiB makes them larger (1 TiB: about 105 MiB parts, ~315 MiB of RAM per
upload in flight) — size `MAX_UPLOAD_BYTES` to the host's memory. Moving or copying a file over 5 GiB
(S3's `CopyObject` limit) copies it server-side in 1 GiB parts
(`UploadPartCopy`); moves and copies take the size from the entry, so a
copy is one request per object.

**Timeouts**: 10 s to connect; the answer to a request within 60 s plus
1 s per 16 KiB sent (a slow uplink still gets a large part through) and,
for a server-side copy (`CopyObject`, `UploadPartCopy`), 1 s per 16 MiB
copied — a 5 GiB `CopyObject` waits up to 380 s, a 1 GiB part copy 124 s;
then at most 60 s between two chunks of the answer. A server slower than
16 MiB/s at copying (a NAS on spinning disks) may time out on very large
moves; the copy is retried three times, then the move fails and rolls
back.

**Rotating `SECRET_KEY`** makes the stored secret access keys
undecryptable: the storage stops working, and an edit that keeps the
secret is refused (422, *send s3.secret_access_key again*). Re-enter the
secret in the storage's settings.

Deleting a storage (possible only once it has no entries) leaves whatever
remains under its prefix in the bucket — clean it up with the provider's
tools. Two storages may not share a bucket with overlapping prefixes; the
check ignores the endpoint, so it also catches two names of one server.

### Recovering set-aside objects

At every start `serve` looks for leftover
`<prefix>/.byteburrow-upload-ow-{uuid}/` prefixes in each S3 storage. An
object there whose path (the part after the `ow-…/`) still has a file
entry of the same size and SHA-256 is copied back to `<prefix>/<path>` and
removed from the temp prefix (log: *Restored S3 objects set aside …*);
the size is compared first, so a kept object of another size is never
downloaded again. Folders need nothing: they are entries only. An object
that cannot be restored now (a transient S3 or database error) is logged
(*Restoring a set-aside S3 object failed …*, with its key) and skipped;
the other objects are restored, and the next start tries it again — as
after a crash midway.
Objects no entry claims — the move committed before the crash, or the
file was written again since — stay and are logged (*Set-aside S3
objects no entry claims are kept …*, with the storage id and the
prefix). For those:

1. Check that the files at the logged paths read correctly in ByteBurrow
   (open or download them); the entries are the truth, the kept objects
   are older bytes.
2. If a file is wrong and the kept object is the version you want,
   upload it again through ByteBurrow (download it from the bucket first,
   e.g. `mc cp alias/<bucket>/<prefix>/.byteburrow-upload-ow-…/<path> .`).
3. Delete the prefix: `mc rm --recursive --force
   alias/<bucket>/<prefix>/.byteburrow-upload-ow-…/` (Garage: any S3
   client, e.g. `aws s3 rm --recursive s3://<bucket>/<prefix>/.byteburrow-upload-ow-…/
   --endpoint-url …`).

## Server setup

**Garage** (`garage.toml` with `s3_region = "garage"`, the default region
ByteBurrow uses):

```sh
garage bucket create byteburrow
garage key create byteburrow-key          # prints the key id and secret
garage bucket allow --read --write --owner byteburrow --key byteburrow-key
```

**MinIO**:

```sh
mc alias set nas http://nas.lan:9000 ADMIN PASSWORD
mc mb nas/byteburrow
mc admin user add nas byteburrow 'a-long-secret'
mc admin policy attach nas readwrite --user byteburrow
```

**https and certificates**: an `https://` endpoint's certificate is
verified against the **system CA store** (`rustls-native-certs`) plus the
built-in Mozilla roots (`webpki-roots`), so a public endpoint works even
without a CA bundle. A
self-signed or private-CA certificate must be added to the system store
(on OpenWrt: append it to `/etc/ssl/certs/ca-certificates.crt` and add it
again after an upgrade), otherwise the connection check answers 422
*unreachable*. There is no per-storage CA setting. On a LAN, plain `http://`
to the S3 server is the simplest choice.

Incomplete multipart uploads: ByteBurrow aborts its own on every failure,
but one cut by a crash or power loss stays on the server — as does a
multipart copy (a move or copy of a file over 5 GiB) whose request is
cancelled mid-way (the client disconnects), and an upload created by a
`CreateMultipartUpload` whose answer was lost and which was retried. Make sure the
provider cleans those up (MinIO expires stale uploads on its own by
default; otherwise set an `AbortIncompleteMultipartUpload` lifecycle rule
or abort them periodically with the provider's tools).

## Creating the storage

- **SPA**: *Storages → New*, backend *S3*: endpoint (`http://nas.lan:3900`),
  bucket, prefix (optional), region (empty = `garage`), access key id,
  secret access key.
- **CLI** (the secret is asked for, or read as one line from stdin):

  ```sh
  echo "$SECRET" | byteburrow storage add Photos --user alice --group family \
      --endpoint http://nas.lan:3900 --bucket byteburrow --prefix photos \
      --access-key-id GK1234…
  byteburrow storage list
  ```

Before the storage is saved, ByteBurrow lists one key under the prefix. An
unreachable endpoint, refused credentials, a wrong region or a missing
bucket is refused with 422 and the reason. The secret access key is
encrypted in the database (ADR 0009, bound to the storage row) and never
shown again; editing the storage keeps it unless a new one is entered.
Rotating `BYTEBURROW__SECRET_KEY` makes it unreadable — re-enter it.

Once the storage has files its **bucket and prefix are fixed** (an edit is
refused with 409): the database names the keys, and nothing rescans a
bucket. The check runs with the storage row locked, so an edit waits for
uploads, moves and deletions in flight (a steady stream of writes can
delay it: new writes still start while it waits), and once it holds the
lock a write that starts waits for it and is then refused (409 —
FTP 450 — *the storage's location changed during the write, retry*; a
retry writes to the new location; #133). Every edit takes that lock, also
one that keeps the location (name, description, DLNA, owners, endpoint,
credentials), so it too waits for writes in flight. Change the endpoint or the credentials only to reach the same data
— another address of the same server, a rotated key.

**Large moves and the DB pool**: moving or copying a folder copies each
object server-side while the database transaction (one pooled connection)
stays open. With the default `BYTEBURROW__DB_MAX_CONNECTIONS=4` the web
pool has 2 connections, so a move of thousands of files holds half of it
for its whole duration; raise the budget (e.g. `6`) if such moves are
common.

## Manual test checklist (to move ADR 0021 to Validated)

Run against a real Garage and a real MinIO, the server on the Omnia:

1. Create the storage in the SPA with a wrong secret → 422 "refused the
   access key …"; wrong bucket → 422 "bucket does not exist"; stopped
   server → 422 "unreachable". Then with the right settings → created.
2. Upload a small file and a 1 GiB video in the SPA; download both, seek in
   the video in the browser (Range); check the objects with `mc ls` /
   `garage bucket info`.
3. Create a folder (no object appears — it shows in the SPA, not in
   `mc ls`), rename it, move a file into it, copy the folder, delete the
   copy — the bucket's file keys follow every step and no old keys remain.
4. WebDAV: mount the storage (davfs2 or a file manager), copy files in and
   out, rename a folder.
5. Nextcloud app: auto-upload photos and a video larger than one chunk to
   the S3 storage; during the upload `<prefix>/.byteburrow-upload-nc-…`
   holds the chunks, afterwards it is gone.
6. FTP: scan to an FTP drop on the S3 storage.
7. Public link to a folder: index and file download work logged out.
8. Thumbnails and EXIF appear (worker connected, and once with no worker
   for core's own EXIF fallback).
9. **RSS on the Omnia** (`scripts/measure-rss.sh`): while uploading the
   1 GiB video over WebDAV and while two clients download it, RSS stays
   within a few tens of MiB above idle (parts of 5 MiB, at most two in
   flight); note the numbers in `docs/deployment-omnia.md`.
10. Kill the server mid-upload: no object appears, no row; the bucket's
    lifecycle rule removes the incomplete upload.

Record the results (date, versions, RSS) in ADR 0021's *Validated by* line.
