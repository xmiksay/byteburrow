# FTP for scanners (scan-to-FTP)

ByteBurrow can receive scans from an office printer or scanner over FTP
(ADR 0018, #96). Each device gets an **FTP drop**: an upload-only
credential bound to one folder of one storage. A scan stored through a drop
goes through the same write path as every other upload: it is streamed to
disk, hashed while it is written, and then processed like any other file
(EXIF, thumbnails and so on).

> **Plain FTP is for the LAN only.** The username, the password and the
> files cross the network unencrypted. Never forward the FTP port or the
> passive ports to the internet. FTPS (explicit TLS) is a follow-up (#128).

## What a drop can and cannot do

The drop's folder is the FTP root (`/`). The drop cannot see or reach
anything above it.

| Command | Allowed |
|---|---|
| `STOR` (upload) | yes, but **never over an existing name**: an existing file, folder or link gives `550`. Nothing is overwritten or renamed automatically. |
| `MKD` | yes, below the folder (`550` if the name exists) |
| `CWD`, `CDUP`, `PWD`, `LIST` (Unix `ls -l` lines), `NLST` | yes, inside the folder |
| `USER`, `PASS`, `SYST`, `FEAT`, `OPTS UTF8 ON`, `TYPE` (`A`, `I`; data are stored as sent), `MODE S`, `STRU F`, `ALLO` (accepted, nothing to do), `NOOP`, `QUIT` | yes (all but `USER`, `PASS`, `SYST`, `FEAT`, `OPTS`, `NOOP`, `QUIT` need a login, `530` before). Other modes and structures (`MODE B`/`C`, `STRU R`/`P`) give `504`. |
| `DELE`, `RNFR`/`RNTO` | only on files **this FTP session** uploaded and nobody replaced since (a printer's retry or rename-after-upload). Anything else gives `550`, and so does `RNTO` onto an existing name — also one created outside ByteBurrow in the meantime (the move is atomic, never replacing). A file replaced while the `DELE`/`RNTO` runs is never removed or moved: the check and the action happen under one lock. |
| `RETR` (download), `APPE`, `REST` (resume), `RMD`, `SIZE`, `MDTM`, `MLSD`, `MLST`, `STOU`, `SITE`, `ABOR` and any other command | no (`502`, nothing is read or touched) |
| `..` above the folder, a path through a symlink | no (`550`). Symlinks are not listed, nor are names with a control character (a line break in a name made outside ByteBurrow). |
| Active mode (`PORT`/`EPRT`) | no (`502`). Passive mode only (`PASV`/`EPSV`; `EPSV 2` on an IPv4 connection or `EPSV 1` on an IPv6 one gives `522`). The data connection is accepted only from the address of the control connection, within 30 seconds (`425` after). |

- **Login.** The FTP username is the drop's name. The password is generated
  and shown once when you create the drop. Account passwords and app
  passwords are **not** accepted over FTP. A drop's credentials work
  nowhere else: not for the web UI, Basic auth, WebDAV, the API, the
  Nextcloud app or workers.
- **Failed logins** count toward the same per-IP bucket as failed
  passwords elsewhere and toward a bucket of the drop's name (ADR 0013: 10
  per minute). The name bucket is the drop's own: failures against a drop
  never lock an account of the same name. While a bucket is full, every
  login from that IP or for that name is refused, a correct one included
  (`530`). A bucket counts failures in a fixed one-minute window that
  begins with its first failure; the block ends when that window runs out
  (more attempts while blocked do not extend it). Log lines name the
  attempted drop only when it exists, never the raw username.
- **One session per drop.** A drop has at most one logged-in FTP session
  at a time. A second login with the same drop while the first session is
  open is refused with `421` and the server closes that connection, so it
  does not keep a place among the 8 connections. The refusal does not
  count as a failed login. The slot is
  free again as soon as the first session ends: `QUIT`, a closed or reset
  connection, or the 5-minute idle timeout. A printer that left a dead
  connection behind can therefore log in again after at most 5 minutes —
  or 10 when it died in the middle of an upload: an upload that receives
  nothing for 5 minutes of waiting fails (nothing of it is kept), and the session
  then times out 5 minutes later.
- **At most 8 connections.** The server serves at most 8 control
  connections at once, logged in or not. One more is answered
  `421 Too many connections` and closed. Refused connections are logged
  at most once a minute, with their number.
- **Access is checked continuously.** The drop's owner must be able to
  write the folder, as owner, admin, default-group member or recipient of a
  writable share. This is checked when the drop is created, at every login
  and before every command. Revoking the drop, disabling the owner or
  losing write access refuses the next command, even in an open session.

## Server setup

FTP is off until a listen address is set (`.env`):

```env
# Control connection (port 21 needs root or CAP_NET_BIND_SERVICE, so use 2121).
BYTEBURROW__FTP_ADDR=0.0.0.0:2121
# Passive data ports (default shown). Keep the range small: one port per
# transfer that runs at the same time.
BYTEBURROW__FTP_PASSIVE_PORTS=50000-50009
# Optional: the address announced in PASV replies. Leave it unset to use the
# address the printer connected to. Set it when that address is not the one
# the printer must use (NAT, a container).
# BYTEBURROW__FTP_PASSIVE_HOST=192.168.1.1
```

`serve` binds the control port at startup. A port that is taken or not
allowed is a startup error that names `BYTEBURROW__FTP_ADDR`. A file is
limited by `BYTEBURROW__MAX_UPLOAD_BYTES` (`552` when it is over the limit).
An idle connection is closed after 5 minutes (`421`), and an upload that
receives no data for 5 minutes fails. A command line longer than 2048
bytes is answered `500` and the connection is closed.

The server is ByteBurrow's own minimal FTP server (#142, ADR 0018
amendment), not a general-purpose one: it knows exactly the commands in
the table above.

### Firewall (Turris Omnia / OpenWrt)

Open the control port **and** the passive range from the LAN zone only, for
example in `/etc/config/firewall`:

```
config rule
        option name 'ByteBurrow FTP (LAN)'
        option src 'lan'
        option proto 'tcp'
        option dest_port '2121 50000-50009'
        option target 'ACCEPT'
```

Do **not** add a port forward from `wan`.

## Create a drop

- **Web UI:** open the user menu (bottom of the sidebar), then *FTP Drops*.
  Enter a name, pick a storage, type the folder, and copy the password. It
  is shown only once. The picker lists every storage you can reach (owned,
  through a group or through a share); write access to the folder is
  checked when you create the drop, so a read-only storage or a folder
  outside a writable share is refused then (`403`). The list shows each drop's storage, folder, creation
  time and last use; the bin icon revokes a drop after you confirm.
- **API:** send `POST /api/user/me/ftp-drops` with
  `{"name": "office-printer", "storage_id": "<uuid>", "folder": "scans/office"}`.
  The response carries `password`. Use `GET` to list your drops (no
  passwords) and `DELETE /api/user/me/ftp-drops/{id}` to revoke one. These
  endpoints need a login session; app passwords get `403`.
- **CLI:** `byteburrow ftp add office-printer --user alice --storage home --folder scans/office`
  prints the password once. `byteburrow ftp list` lists the drops, and
  `byteburrow ftp revoke office-printer` revokes one (it asks you to confirm
  or needs `--yes`).

Rules for names: 1–32 characters of `a-z 0-9 . _ -`, starting with a letter
or a digit. Names are lowercased and must be unique across the server,
because the name is the FTP username. The folder must already exist.

## Printer configuration

In the printer's scan-to-FTP (or "scan to network folder", FTP) settings:

| Field | Value |
|---|---|
| Host / server | the router's LAN address, e.g. `192.168.1.1` |
| Port | the port of `BYTEBURROW__FTP_ADDR`, e.g. `2121` |
| Username | the drop's name, e.g. `office-printer` |
| Password | the generated password |
| Directory / path | `/`, or a subfolder of the drop folder that exists or that the printer creates (`MKD`) |
| Passive mode | **on** |
| Secure (FTPS/SFTP) | off |

Many printers name scans with a timestamp. A printer that reuses a fixed
name gets `550` for the second scan, because nothing is ever overwritten.
Configure a unique file name (a date or counter suffix).

### Brother DCP-L2540DN series

The target device (#142). Its scan-to-FTP settings live in the web
interface (*Web Based Management*, the printer's address in a browser),
under *Scan* → *Scan to FTP/Network* (choose *FTP* for a profile) and then
*Scan to FTP/Network Profile*:

| Profile field | Value |
|---|---|
| Host Address | the router's LAN address, e.g. `192.168.1.1` |
| Port Number | the port of `BYTEBURROW__FTP_ADDR`, e.g. `2121` (the default `21` needs root) |
| Username / Password | the drop's name and the generated password |
| Store Directory | `/` (the drop folder) or an existing subfolder |
| File Name | a name with the device's date/counter suffix, so each scan gets a new name |
| Passive Mode | **On** |

Then scan with *Scan* → *to FTP* on the device and pick the profile. The
server only answers what such a device sends (login, `TYPE`, `CWD`, `PWD`,
`PASV`/`EPSV`, `STOR`, `QUIT`); if a scan fails, the log line of the
connection (peer address) and the verbs that follow show the step that
went wrong. Exact menu names differ slightly between firmware versions;
note what the manual test (below) found.

**Interrupted transfers.** Plain FTP (stream mode) cannot tell a cut
upload from a complete one when the data connection is closed normally: the
part that arrived is stored as a truncated file. A printer that retries
under the same name in a new session then gets `550` and cannot delete the
partial file (only the session that uploaded a file may delete it). So add
a timestamp or counter to the file names, and remove partial files in the
web UI. A data connection that is reset (an error, not a normal close)
leaves nothing behind.

### Troubleshooting

The FTP server logs under `byteburrow::ftp` (`debug` by default:
connections with the peer address, every command's verb, logins,
stored files, refused data connections). To see only the FTP server, use
`RUST_LOG=byteburrow::ftp=debug,byteburrow=info`. `RUST_LOG` replaces the
whole default filter, so keep the other targets you need.

The raw FTP username and the password never appear in the log: a printer
or a person may type a password into the user field. ByteBurrow logs a
login with the drop's name only when such a drop exists, and of a command
only its verb — and only a known FTP verb: any other word is logged as `?`.

A `425` on `STOR` or `LIST` means the data connection did not arrive:
check that the passive range is open in the firewall, that passive mode is
on in the printer, and — behind NAT or in a container — that
`BYTEBURROW__FTP_PASSIVE_HOST` is the address the printer can reach.

## Manual test checklist (validates ADR 0018)

ADR 0018 stays *Proposed* until this checklist passes with the real
printer:

1. Set `BYTEBURROW__FTP_ADDR` and restart. The log shows
   `FTP server listening`. With a port that is taken, startup fails and
   names the setting.
2. Create a drop in the web UI on an existing folder. Copy the password.
   The drop's row shows the storage, the folder and "never used".
3. Configure the printer as above and scan a **multi-page** document. The
   file appears in the folder and in the file list with its size. The
   drop's "last used" time is updated.
4. The upload is processed: it has a hash, and an image or PDF gets its
   metadata and thumbnail tasks (with a worker connected).
5. Scan again. The second scan arrives under a new name, or the printer
   reports an error if it reuses names. Check the printer is set to add a
   timestamp or counter to file names. Cut the printer's network (or power)
   mid-scan once: a partial file may be stored; remove it in the web UI.
6. From a laptop on the LAN (e.g. `lftp -u office-printer -p 2121 192.168.1.1`),
   check these:
   - `ls` lists only the drop folder;
   - `get <file>` fails (`550`);
   - `cd ..` stays in the folder or fails;
   - `rm` of a scan from an earlier session fails;
   - `put` of an existing name fails (`550`);
   - your account password and an app password do not log in.
7. Revoke the drop in the UI. The printer's next scan fails at login.
8. **RSS on the Omnia:** run `scripts/measure-rss.sh` (see
   [deployment-omnia.md](deployment-omnia.md)) while the printer, or
   `lftp`, uploads a file of a few hundred MB. The server's RSS stays flat,
   because the upload is streamed in 64 KiB chunks. Note the numbers in the
   PR or issue.
9. **Session limit:** while the printer (or `lftp`) is logged in, log in
   with the same drop from a laptop: refused (`421`, the connection
   closes). After `quit` on the first, the laptop logs in.
10. **Rate limit:** from a laptop, log in with a wrong password 10 times
   within a minute (using another name, not the printer's drop). The next
   login from the laptop is refused for a minute, even with the right
   password. The printer, on another IP, keeps working.
