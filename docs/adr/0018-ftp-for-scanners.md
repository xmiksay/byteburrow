# 0018. FTP access for scan-to-FTP devices

Status: Proposed
Validated by: —
Date: 2026-12-27

## Context

Office printers and scanners can usually deliver scans only by e-mail, SMB or
FTP. FTP is the simplest to serve from the router and the one the target
printer supports — the primary real device is a Brother DCP-L2540DN series
scanner. These devices store a plain credential in their settings, often
speak only plain FTP and sit on the LAN.

A general-purpose FTP server library (libunftp: ~13k lines, 48 commands, its
own logging and dependency tree) is far larger than what a drop uses —
passive mode, upload only — and cannot answer a refused login with anything
but `530`. Like the DLNA server (ADR 0022) and the S3 client (ADR 0021),
ByteBurrow therefore runs its own minimal server.

## Decision

1. **Our own minimal FTP server inside core** (`src/ftp/`), with a
   `Storage`-backed drop backend: every write goes through the single write
   path (ADR 0011), so uploads are hashed while writing and processed like
   any other file.
2. **Upload-only, single-folder credentials.** An *FTP drop* is a named
   credential bound to one (storage, folder) of its owner: it can `STOR`,
   `MKD` (below the folder), `CWD`/`LIST`/`NLST` inside it — no `RETR`, no
   `DELE`/`RNFR` outside files the same session stored and nobody replaced
   since, no path outside the folder. It is stored like an app password
   (keyed hash, ADR 0009/0014) but is a separate kind, never valid for
   Basic/DAV/API, revocable from the UI. Account and app passwords are not
   accepted over FTP.
3. **Name collisions.** `STOR` onto an existing name is refused with `550`.
   There is no overwrite and no automatic rename. `RNTO` onto an existing
   name is refused too.
4. **Passive mode only** (`PASV` + `EPSV`); `PORT`/`EPRT` → `502` (active
   mode would let a client point the server at any address).
5. **Commands:** `USER`, `PASS`, `SYST`, `FEAT`, `OPTS` (`UTF8 ON`), `TYPE`,
   `PWD`, `CWD`, `CDUP`, `MKD`, `STOR`, `DELE`, `RNFR`, `RNTO`, `LIST` (Unix
   `ls -l` format), `NLST`, `PASV`, `EPSV`, `NOOP`, `QUIT`. `MODE S` and
   `STRU F` (`200`) and `ALLO` (`202`) are accepted as no-ops (the RFC 1123
   minimum; embedded clients send them before `STOR`); other modes and
   structures (`MODE B`/`C`, `STRU R`/`P`) are `504`. Everything else —
   `MLSD`, `MLST`, `SIZE`, `MDTM`, `RETR`, `APPE`, `REST`, `RMD`, `PORT`,
   `EPRT`, `STOU`, `SITE`, `ABOR`, … — is `502`; `RETR` never reads data.
6. **Connection limits.** At most one logged-in session per drop — a second
   login of a drop with a live session gets `421` and its control connection
   closes — plus a global cap of **8 concurrent control connections** against
   floods of unauthenticated connections (one more → `421` and close). No
   requests-per-minute or bytes-per-minute limits.
7. **`DELE`/`RNTO` re-check the session's (row id, hash) and act under one
   path/row lock**, so a file replaced between the check and the action is
   never deleted or renamed.
8. **Off by default.** Config: listen address, passive port range (small,
   e.g. 10 ports, for the router firewall). Plain FTP is intended for the LAN
   only; the docs say not to forward the port. FTPS (explicit TLS on rustls)
   is out of scope for now (#128); the control and data streams stay
   abstract enough for it.
9. **Rate limiting.** Failed logins count toward the ADR 0013 limiter (per IP
   and per drop name).
10. **No FTP username or password in any log.**
11. **Management** in the SPA, over REST and in the CLI
    (`byteburrow ftp add|list|revoke`).

## To validate in code before accepting

- The target printer delivers a multi-page scan; the file appears in the
  folder and gets processed.
- A drop credential cannot read, list or write outside its folder, cannot
  download, and is rejected by every other access method.
- Upload of a large file keeps router RSS flat; idle and one-session RSS on
  the Turris Omnia stay small.

## Consequences

- One more listening service and a passive port range to open on the router.
- Plain-FTP credentials are exposed on the LAN; the blast radius is limited to
  dropping files into one folder.
- No FTP library dependency; the server is ours to maintain, limited to the
  command set above.
- Known residual: an unauthenticated connection holds its place in the cap
  for the whole idle timeout and the cap is not per source address, so one
  LAN host keeping 8 idle connections open (renewed every 5 minutes) keeps
  the scanner out. Accepted for a LAN-only server (a global cap, no other
  limits); a later remedy is a shorter pre-login timeout or a per-address
  share of the cap. Also accepted: a refused client that sent bytes before
  reading (pipelining `USER`) gets an RST on close and may not see the `421`.

## Implementation (#96, #129, #142)

Status stays **Proposed**: the code and the tests below are in, but
validation waits for the manual test with the target printer
([`docs/ftp-scan.md`](../ftp-scan.md), "Manual test checklist", RSS
included). Before/after numbers of the armv7 binary and of idle and
one-session RSS on the Omnia are pending that test
([`docs/deployment-omnia.md`](../deployment-omnia.md),
`scripts/measure-rss.sh`).

1. **Server.** `serve` binds `BYTEBURROW__FTP_ADDR` before anything else
   starts, so a taken port is a startup error. The server then runs as one
   more arm of `serve`'s `select!`.
2. **Wire format** (`src/ftp/proto.rs`, pure): `parse` turns one command
   line into a `Command` (verb case-insensitive, the argument everything
   after the first space, kept as sent; `X…` aliases of `PWD`/`CWD`/`CDUP`/
   `MKD`; a required argument missing → `501`; a line that is not UTF-8 or
   empty → `500`; any other verb → `Unsupported`, `502`). The `USER` and
   `PASS` arguments are `SecretString`s, so no `Debug` of a command shows
   them, and a line not shaped like a verb (a password sent on its own line)
   is kept as `?` — so is a verb-shaped one that is not on the fixed list of
   known FTP verbs (`KNOWN_VERBS`: a short all-letter password). Only the
   verb is logged (`debug`). `Reply` formats single- and multi-line replies
   (`FEAT`: `211-…`, indented middle lines, `211 End`), any CR/LF in a text
   replaced so a path can never forge a reply line; `257` quotes paths with
   `"` doubled; `pasv_reply`/`epsv_reply` build `227 (h1,h2,h3,h4,p1,p2)`
   and `229 (|||port|)`; `list_line` writes `ls -l` lines (`-rw-r--r-- 1 ftp
   ftp <size> <Mon dd HH:MM|Mon dd  YYYY> <name>`, the year once older than
   six months).
3. **Control connection** (`src/ftp/control.rs`): greeting `220`, then one
   command line at a time, read through `take(MAX_LINE)` (2048 bytes): a
   longer line is answered `500` and the connection closes — nothing is
   buffered without bound. Each read waits at most the idle timeout (5 min,
   `FtpSettings::idle_timeout_secs`) and then answers `421` and closes,
   logged in or not. Before login only `USER`, `PASS`, `SYST`, `FEAT`,
   `OPTS`, `NOOP`, `QUIT` (and the `502`/`501` refusals) work; the rest is
   `530`. `PASS` goes to `DropAuth::login` (`src/ftp/session.rs`), which runs
   `credential::login` (limiter, an empty `PASS` a failed login) and claims
   the drop's session slot: `230`, or `421` + close when the slot is taken
   (not a failed login), or `530`. `TYPE` accepts `A`, `A N`, `I` and `L 8`;
   data are stored as sent in every type (no ASCII line-end conversion).
   `MODE S`/`STRU F` and `ALLO` (any arguments) are logged-in no-ops that
   keep a pending `PASV`. `RNTO` must directly follow its `RNFR` (`503`
   otherwise). The connection is generic over its stream (`AsyncRead +
   AsyncWrite`), so FTPS can hand in a TLS stream. Replies (the `150` of a
   transfer too) are written within the idle timeout: a client that sends
   commands but never reads the replies loses the connection instead of
   holding its place in the cap.
4. **Passive mode** (`src/ftp/passive.rs`, `src/ftp/transfer.rs`): the port
   range is `BYTEBURROW__FTP_PASSIVE_PORTS` (default `50000-50009`).
   `PASV`/`EPSV` bind a listener on the first free port of the range (handed
   out round-robin) on the address the client reached the control
   connection on, replacing an earlier one; `PASV` announces
   `BYTEBURROW__FTP_PASSIVE_HOST` (an IPv4 address, or a DNS name resolved at
   each `PASV` within 3 s) or that address (`425` on an IPv6 control
   connection — use `EPSV` — or a name not resolved in time); `EPSV ALL` is
   `200` and refuses `PASV` (`503`) for the rest of the connection (RFC
   2428); `EPSV <n>` opens a port only for the control connection's network
   protocol (`1` IPv4, IPv4-mapped included, `2` IPv6), any other number is
   `522 Network protocol not supported, use (1)` (or `(2)`), no number `501`
   — both drop a pending listener. `STOR`, `LIST` and `NLST` take the
   listener (one transfer per `PASV`, also when the command is refused, and
   so does every refused command — a `502`, a `501`, an unparsable line —,
   so a stale data connection never serves a later transfer), check the
   target first, then accept within 30 s (`FtpSettings::accept_timeout_secs`
   = `PASSIVE_ACCEPT_TIMEOUT_SECS`, `425` after, the listener closed) a
   connection **from the control connection's peer address only** — any
   other is closed at once and the wait goes on (logged once) —, then answer
   `150`, transfer and answer `226` (or the write path's refusal). `LIST`
   and `NLST` write their lines within the idle timeout (`426` otherwise);
   the data stream reaches the write path as a plain `AsyncRead`, ready for a
   TLS wrapper.
5. **Drops** (`src/ftp/credential.rs`, table `ftp_drop`, migration
   `m20261229_000009_ftp_drop`):
   - Each drop has its own table, so the credential is never looked up by
     Basic, DAV, the API, Nextcloud or workers, and the FTP authenticator
     looks up nothing else.
   - The drop's unique lowercase **name is the FTP username**:
     `[a-z0-9][a-z0-9._-]{0,31}`, which fits short printer fields.
   - The password is 24 random alphanumerics (~143 bits). It has no prefix,
     because printers often cap the field length. Only its keyed hash
     (`Auth::hash_token`) is stored, so a login is one indexed lookup.
   - The owner must be able to write the folder. This is checked at create,
     at every login and before every FTP command (`credential::authorize`),
     so a revoked drop, a disabled owner or a share turned read-only stops
     even an open session.
6. **Drop operations** (`src/ftp/backend.rs`): every command re-loads the
   drop and re-authorizes the owner, resolves the path below the folder
   (`path::resolve(cwd, arg)`: `..` pops within the folder; escapes, control
   characters, backslashes and temp names refused) and refuses any symlink
   component.
   - `STOR` → `Storage::put_new` over `Stalled`, streamed in 64 KiB chunks
     (`ReaderStream`) and hashed while written: `550` on an existing name,
     `552` over `MAX_UPLOAD_BYTES`, `426` for a reset or stalled data
     connection, `450` for a moved storage. `put_new` is `put` that never
     replaces: an entry on disk or as a row is `AlreadyExists`, checked
     before the body is read and again under the path lock before the move
     into place. That move is `renameat2(RENAME_NOREPLACE)`
     (`temp::rename_noreplace`), so a file created at the name outside
     ByteBurrow (another process, Samba) since the check is refused, never
     replaced; a file system without the flag (EINVAL, e.g. vfat) falls back
     to check + rename.
   - `MKD` → `mkdir`.
   - `DELE` and `RNFR`/`RNTO` work only on paths in the session's upload set
     (`DropSession`, per connection), and only while the path still holds
     that upload. `RNFR` answers at once with an unlocked check (it answers
     before `RNTO` arrives). `DELE` and `RNTO` go through
     `Storage::remove_expected` and `rename_expected` (no overwrite,
     `src/storage/expected.rs`), which take the session's `Expected` row
     (id + hash) and check it inside the write transaction, after
     `lock_path_row` on the path (`rename` locks source and destination in
     path order): the row must still be that file row and, on a local disk,
     a plain file of the row's size must be there — anything written over it
     since (WebDAV, REST, outside ByteBurrow, even a directory) is refused.
     Every writer of the path (put, rename, copy, remove, reconcile) takes
     the same lock, so a replace either committed before the check — and is
     seen — or waits until the remove or rename committed. A mismatch is
     `PermissionDenied`, `550` over FTP, and the session forgets the path. A
     source gone by then (removed through the write path or outside
     ByteBurrow) is the same refusal, not `NotFound`, so the session forgets
     it too. The rename's final move is `renameat2(RENAME_NOREPLACE)` like
     `put_new`'s, so a name created outside ByteBurrow meanwhile is never
     replaced. Both storage backends implement it.
   - Listings skip symlinks, temp names and names with a control character
     (`path::has_control`: names are written unescaped, a CR/LF would forge
     listing lines; `path::resolve` refuses such names anyway). `LIST`/`NLST`
     of a file list that one file.
7. **Limits.**
   - Per drop (`src/ftp/session.rs`): `DropAuth` keeps the drops with a
     logged-in session (`ActiveDrops`). A login claims the drop's slot and
     moves it into the `DropSession`, which lives in the connection's state;
     the `Slot` gives it back when dropped, so the slot is back whenever the
     connection ends — `QUIT`, a disconnect, a reset, the idle timeout. A
     refused second login is not a failed login (the credential was valid):
     the limiter counts only failed credentials. Slots are per server;
     `serve` runs one.
   - Stalled uploads (`src/ftp/stall.rs`): no command is read while a `STOR`
     runs, so the idle timeout does not apply then, and a client gone
     mid-upload without a FIN or RST (a scanner losing power or Wi-Fi) would
     hold its session and slot until a restart. The upload reads the data
     connection through `Stalled`, which fails it once its reader waited the
     idle timeout for a byte — only time spent waiting counts, not time the
     write path is busy with the last chunk (an S3 part upload, a DB wait)
     and does not read; the write path drops its temp file, the transfer
     ends and the idle timeout closes the session — the slot is back at most
     two idle timeouts (10 min) after the client went silent.
   - Global (`src/ftp/listen.rs`): the accept loop hands each connection to
     the control loop while it holds one of `MAX_CONNECTIONS` (8) semaphore
     permits, released when the connection ends. A connection over the cap
     is answered `421 Too many connections, try again later` and closed at
     once: one non-blocking write into the fresh socket's empty send buffer,
     no task and no wait, so a flood of refused connections holds nothing
     open. Refusals are logged at most once a minute (`warn`, with the
     number of refused connections since the last line; a count held back is
     logged when a connection is accepted again), so a flood does not flood
     the log or the Omnia's flash. Each accepted connection is logged with
     its peer address (`info`). An accept error of one connection or a
     passing shortage (file descriptors, buffers) is logged and retried
     after 100 ms; one of the listening socket itself (`EBADF`, `EINVAL`,
     `ENOTSOCK`, `EFAULT`) ends the loop, and with it `serve`.
8. **Rate limiting.** Failed logins (unknown name, wrong or empty password)
   are recorded in the ADR 0013 limiter (`auth_failure_limiter`), in the
   buckets `ip:<addr>` and `ftp:<name>`. The name bucket is per drop, not
   the accounts' `user:<name>`: drop names and usernames are separate
   namespaces, so failures against a drop named like an account never lock
   that account's web, Basic or DAV login, and the reverse. While either
   bucket is full, every login from that IP or for that name is refused with
   `530`, a correct one included.
9. **Logs.** The default filter (`cli::serve::DEFAULT_LOG_FILTER`) is
   `byteburrow=debug,tower_http=debug,sea_orm=info,sqlx=warn`: every FTP
   record is ours. Logins log the drop name only when such a drop exists
   (`credential::loggable_name`), connections the peer address, commands the
   verb only. A connection's task logs through the server's subscriber
   (`with_current_subscriber`), which lets a test capture a real session's
   log.
10. **Management:**
    - SPA: *FTP Drops* in the user menu (`/ftp-drops`, `FtpDrops.vue` +
      `useFtpDrops`): create (name, storage, folder; the password shown once
      with copy), list (storage, folder, created, last used) and revoke after
      a confirm.
    - REST: `GET`/`POST /api/user/me/ftp-drops` and
      `DELETE /api/user/me/ftp-drops/{id}`. These need a session, are
      owner-scoped (admins included) and return the password only in the
      create response.
    - CLI: `byteburrow ftp add <name> --user --storage --folder`, `ftp list`,
      and `ftp revoke <name|id>`, which asks for confirmation or `--yes`.

Validated in code by:

- `tests/integration/ftp_drop_integration.rs`. A real FTP client
  (`suppaftp`) runs against the in-process server on an ephemeral port. It
  covers:
  - STOR with hash and queued tasks, MKD and multi-file uploads, and the
    folder-only listing (sizes read from `LIST`);
  - `550` on collision and on RNTO onto an existing name, and two sessions
    racing for one new name (exactly one wins, one row, no temp file);
  - `552` over the upload limit and a data connection reset mid-transfer,
    both leaving no file, row or temp file;
  - `RETR`, `RMD`, `SIZE` and `APPE` (to an existing and to a new name)
    answered `502`, `APPE` storing nothing;
  - DELE and rename of the session's own upload, and refused DELE and
    rename of pre-existing files and of another session's uploads;
  - refused traversal, absolute and symlink escapes (incl. MKD and RNTO),
    checked with `LIST`/`NLST`;
  - a 32 MiB streamed upload with its hash.
- `tests/integration/ftp_drop_access_integration.rs`. It covers:
  - login with a drop works, while the account password and an app
    password are refused;
  - the drop is refused on Basic, Bearer, DAV, the Nextcloud surface and
    worker routes;
  - the per-IP and per-drop buckets (and that an account's bucket stays
    untouched);
  - a revoked drop, and a share turned read-only, stop open sessions and
    new logins;
  - the REST API (create, `409`/`400`/`403`, owner-scoped list and revoke,
    app password `403`).
- `tests/integration/ftp_limits_integration.rs`: a second session of a drop
  gets `421` and the server closes its connection (more often than the
  limiter allows failures, neither the `ftp:<name>` nor the `ip:` bucket is
  full afterwards, a correct login then still works, the first session is
  unaffected), another drop is unaffected, and the slot comes back after
  `QUIT`, a disconnect without `QUIT`, a reset (RST) and the idle timeout,
  and after an upload stalled with both sockets held open (the upload fails,
  nothing stays behind, the session times out); the ninth control
  connection gets `421` and is closed, and a freed place is taken again.
- `tests/integration/ftp_toctou_integration.rs`: with the upload's row held
  `FOR UPDATE`, `DELE` and `RNTO` run into the lock (proven with
  `pg_blocking_pids`, no sleeps); the holder replaces the file on disk and in
  the row and commits; both commands answer `550` and the new content stays
  in place. Without the locked re-check both commands succeed (the test was
  checked against that). A real replace (`Storage::put_bytes`) queued on the
  same row lock — before `DELE`, and behind `RNTO` — takes its turn in queue
  order: `DELE` behind the replace answers `550` (the replace kept the row,
  its content stays); `RNTO` ahead of it moves the upload and the replace
  writes a new row at the old path. On S3 `remove_expected`/`rename_expected`
  refuse a stale row and act on the current one. `rename_expected` of a
  source already removed (write path, local and S3; outside ByteBurrow,
  local) is refused like a replaced one.
- `tests/integration/ftp_protocol_integration.rs` (raw control
  connections): the `FEAT`/`SYST`/`OPTS`/`NOOP` replies, `530` before login,
  `503` for `PASS` without `USER` and `RNTO` without `RNFR`, `502` for
  `PORT`, `EPRT`, `RETR`, `APPE`, `REST`, `RMD`, `SIZE`, `MDTM`, `MLSD`,
  `MLST`, `SITE`, `STOU`, `ABOR`, `425` for `STOR` without `PASV`, the
  `227`/`229` replies, `PWD`/`MKD`/`CWD`/`CDUP` with a space in the name and
  `550` above the folder; an over-long line answered `500` and closed; a
  data connection from 127.0.0.2 racing the client to the passive port
  dropped while the client's upload is stored; `MODE S`, `STRU F` `200` and
  `ALLO` `202` keeping a pending `PASV` for the next `STOR`, `MODE B`/`C`
  and `STRU R`/`P` `504`, all three `530` before login; `EPSV 2` on IPv4
  `522 … use (1)`, `EPSV x` `501`, `EPSV 1` opening a port, a refused `EPSV`
  dropping the pending one; names with CR/LF or a tab left out of `LIST` and
  `NLST`; `LIST` lines parsed by suppaftp's `ls -l` parser (name, size,
  type) and `LIST` of one file; the pre-login idle timeout (`421`, closed); a
  refused second session's `421` freeing its place in a full cap; `PASV`
  refused after `EPSV ALL`; a data connection opened before a refused
  `RETR`, `MLSD`, `STOR` or `RNTO` never serving the next `STOR` (`425`); a
  data connection that never comes answered `425` after a 1 s accept
  timeout, the session going on and the one-port range free for the next
  `EPSV`.
- `tests/integration/ftp_logs_integration.rs`: a server logging at `trace`
  into a capturing subscriber, driven through a failed login, the password
  typed as the username, lines that are the password (also a short
  all-letter one, logged as `?`), and a refused second session (`421`):
  neither the drop name nor a password appears in the captured log.
- Unit tests:
  - `src/ftp/proto_tests.rs`: command parsing (case, arguments kept as sent,
    aliases, missing arguments, unsupported verbs, non-UTF-8, a password on
    its own line, an unknown verb-shaped word such as `abcd` kept as `?`,
    `MODE`/`STRU`/`ALLO`), the `EPSV` argument (`ALL`, the matching and the
    other protocol number on IPv4, IPv6 and IPv4-mapped addresses,
    `522`/`501`), no credential in a command's `Debug` or verb, the
    pre-login command set, `LIST` option skipping, single- and multi-line
    replies and reply-line injection, `257` quoting, the `227`/`229` replies
    and the `ls -l` line format (recent and old dates).
  - `src/ftp/passive.rs`: the round-robin port order (incl. a one-port range
    and the top of the port space), the announced address (setting, DNS
    name, local IPv4, IPv4-mapped, none for IPv6), a data connection from
    another address (127.0.0.2) closed while the peer's is accepted, and the
    accept timeout (`TimedOut`, the listener closed).
  - `src/ftp/path.rs` (path mapping, resolve from the current directory),
    `src/ftp/credential_tests.rs` (name, folder and password rules),
    `src/ftp/backend_tests.rs` (reply codes of write and read errors), `src/ftp/mod.rs`
    (the passive port range).
  - `src/ftp/session.rs` (a session tracks only its own uploads; one slot
    per drop, freed with the session; a session's `Debug` names no other
    drop), `src/ftp/listen.rs` (which accept errors end the loop; refusals
    logged once per interval with a count), `src/ftp/stall.rs` (a stalled
    read fails, a slow but moving one does not, time the reader is not
    polled does not count).
  - `src/storage/expected_tests.rs` (row and disk matching; a gone source is
    a change only for a conditional write).
  - `src/config/tests.rs` and `src/cli/tests.rs` (the default log filter).
