# 0018. FTP access for scan-to-FTP devices

Status: Proposed
Validated by: —
Date: 2026-12-27

## Context

Office printers and scanners can usually deliver scans only by e-mail, SMB or
FTP. FTP is the simplest to serve from the router and the one the target
printer supports. These devices store a plain credential in their settings,
often speak only plain FTP and sit on the LAN.

## Decision

1. **FTP server inside core** on top of `libunftp`, with a `Storage`-backed
   storage-backend adapter: every write goes through the single write path
   (ADR 0011), so uploads are hashed while writing and processed like any
   other file.
2. **Upload-only, single-folder credentials.** An *FTP drop* is a named
   credential bound to one (storage, folder) of its owner: it can `STOR`,
   `MKD` (below the folder), `LIST`/`NLST`/`SIZE` inside it — no `RETR`, no
   `DELE`/`RNFR` outside files it just created, no path outside the folder.
   It is stored like an app password (keyed hash, ADR 0009/0014) but is a
   separate kind, never valid for Basic/DAV/API, revocable from the UI.
   Account and app passwords are not accepted over FTP.
3. **Off by default.** Config: listen address, passive port range (small,
   e.g. 10 ports, for the router firewall); optional FTPS (explicit TLS) when
   a certificate is configured. Plain FTP is intended for the LAN only; the
   docs say not to forward the port.
4. Failed logins count toward the ADR 0013 rate-limit buckets (per IP and
   per user).

## To validate in code before accepting

- The target printer delivers a multi-page scan; the file appears in the
  folder and gets processed.
- A drop credential cannot read, list or write outside its folder, cannot
  download, and is rejected by every other access method.
- Upload of a large file keeps router RSS flat.

## Consequences

- One more listening service and a passive port range to open on the router.
- Plain-FTP credentials are exposed on the LAN; the blast radius is limited to
  dropping files into one folder.
- `libunftp` (tokio-based) adds a dependency; it is pure Rust and builds for
  static musl.
