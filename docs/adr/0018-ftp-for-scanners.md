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

## Implementation (#96)

Status stays **Proposed**: the code and the tests below are in, but
validation waits for the manual test with the target printer
([`docs/ftp-scan.md`](../ftp-scan.md), "Manual test checklist", RSS
included).

Decisions taken in the #96 grilling (2026-12-29) refine the decision above:

- **FTPS is out of scope** for now (follow-up #128). Plain FTP is for the
  LAN only, and the guide says not to forward the port.
- **Name collisions.** `STOR` onto an existing name is refused with `550`.
  There is no overwrite and no automatic rename. `RNTO` onto an existing
  name is refused too.
- **Management in the SPA and the CLI** (`byteburrow ftp add|list|revoke`).

How the code realizes each decision:

1. **Inside core on `libunftp`** (`src/ftp/`, `libunftp` 0.27 with
   `default-features = false, features = ["ring"]`). That leaves out
   Prometheus and proxy-protocol. `ring` is the rustls provider already in
   the dependency tree, and the remaining dependencies are pure Rust, so
   the static musl builds need no new C toolchain. Checked with `cross`
   debug builds of `byteburrow` for `armv7-unknown-linux-musleabihf` and
   `x86_64-unknown-linux-musl`, both statically linked. The release build
   (fat LTO, `make build-armv7`) was not run.
   - `serve` binds `BYTEBURROW__FTP_ADDR` before anything else starts, so a
     taken port is a startup error. The server then runs as one more arm of
     `serve`'s `select!`.
   - The storage-backend adapter (`src/ftp/backend.rs`) writes through
     `Storage::put_new`, `mkdir`, `rename` (`overwrite = false`) and
     `remove`, which is the single write path (ADR 0011). `put_new` is
     `put` that never replaces: an entry on disk or as a row is
     `AlreadyExists`, checked before the body is read and again under the
     path lock before the move into place. That move is
     `renameat2(RENAME_NOREPLACE)` (`temp::rename_noreplace`), so a file
     created at the name outside ByteBurrow (another process, Samba) since
     the check is refused, never replaced; a file system without the flag
     (EINVAL, e.g. vfat) falls back to check + rename.
   - Uploads are streamed in 64 KiB chunks (`ReaderStream`) and hashed
     while they are written.
   - Passive mode only (libunftp's default; active mode would let a client
     point the server at any address). The port range is
     `BYTEBURROW__FTP_PASSIVE_PORTS` (default `50000-50009`), and
     `BYTEBURROW__FTP_PASSIVE_HOST` optionally sets the announced address.
2. **Drops** (`src/ftp/credential.rs`, table `ftp_drop`, migration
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
   - Permissions:
     - `STOR`/`STOU`/`MKD` work below the folder.
     - `CWD`, `LIST`, `NLST`, `MLSD`, `SIZE` and `MDTM` work inside it.
     - `DELE` and `RNFR`/`RNTO` work only on paths in the session's upload
       set, and only while the path still holds that upload: the same
       `entry` row (id and hash) and a plain file of its size on disk —
       anything written over it since (WebDAV, REST, outside ByteBurrow,
       even a directory) is refused. libunftp builds a new user object per
       login, so the set (`DropSession`) is per session. `RNFR` is refused
       at once through `symlink_metadata`. `RNTO` is `Storage::rename`
       without overwrite, whose final move is `renameat2(RENAME_NOREPLACE)`
       like `put_new`'s, so a name created outside ByteBurrow meanwhile is
       never replaced.
     - `RETR`, `SITE MD5`, `RMD` and resumes are refused. `APPE` never
       extends a file: libunftp starts it at the file's size, which the
       backend refuses; to a new name it starts at 0 and is a plain `STOR`.
     - A login without `PASS` counts as a failed one.
   - Paths are rooted at the folder. A `..` above it, a control character,
     a backslash or any symlink component is refused, and symlinks are not
     listed.
   - Management:
     - SPA: *FTP Drops* in the user menu (`/ftp-drops`, `FtpDrops.vue` +
       `useFtpDrops`): create (name, storage, folder; the password shown
       once with copy), list (storage, folder, created, last used) and
       revoke after a confirm.
     - REST: `GET`/`POST /api/user/me/ftp-drops` and
       `DELETE /api/user/me/ftp-drops/{id}`. These need a session, are
       owner-scoped (admins included) and return the password only in the
       create response.
     - CLI: `byteburrow ftp add <name> --user --storage --folder`,
       `ftp list`, and `ftp revoke <name|id>`, which asks for confirmation
       or `--yes`.
3. **Off by default.** FTP stays off until `BYTEBURROW__FTP_ADDR` is set.
   There is no FTPS (see above).
4. **Rate limiting.** Failed logins (unknown name or wrong password) are
   recorded in the ADR 0013 limiter (`auth_failure_limiter`), in the
   buckets `ip:<addr>` and `ftp:<name>`. The name bucket is per drop, not
   the accounts' `user:<name>`: drop names and usernames are separate
   namespaces, so failures against a drop named like an account never lock
   that account's web, Basic or DAV login, and the reverse. While either
   bucket is full, every login from that IP or for that name is refused
   with `530`, a correct one included.

Validated in code by:

- `tests/integration/ftp_drop_integration.rs`. A real FTP client
  (`suppaftp`) runs against the in-process server on an ephemeral port. It
  covers:
  - STOR with hash and queued tasks, MKD and multi-file uploads, and the
    folder-only listing;
  - `550` on collision and on RNTO onto an existing name, and two sessions
    racing for one new name (exactly one wins, one row, no temp file);
  - `552` over the upload limit and a data connection reset mid-transfer,
    both leaving no file, row or temp file;
  - refused RETR and RMD;
  - DELE and rename of the session's own upload, and refused DELE and
    rename of pre-existing files and of another session's uploads;
  - refused traversal, absolute and symlink escapes (incl. MKD and RNTO);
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
- Unit tests in `src/ftp/` (path mapping, name, folder and password rules,
  session upload set, error mapping, port range), `src/config/tests.rs` and
  `src/cli/tests.rs`.

Still to validate by hand: the printer delivering a multi-page scan, and
flat router RSS during a large upload.

## Amendment 2026-12-31: connection limits, log hygiene, DELE/RNFR race (#129)

Follow-ups from the #96 review. Owner decisions (#129):

1. **At most one logged-in session per drop**, plus a small global cap of
   **8 concurrent control connections** against floods of unauthenticated
   connections. No requests-per-minute or bytes-per-minute limits for now.
   A second login of a drop was to get `421`; revised: **no vendored or
   patched libunftp** — until libunftp is replaced it gets libunftp's
   **`530`** (still one session per drop, the refusal not counted as a
   failed login); `421` comes with our own minimal FTP server (#142).
2. **The raw username never appears in libunftp's logs.**
3. **`DELE`/`RNFR` re-check the session's (row id, hash) and act under one
   path/row lock**, so a replace between the check and the action is never
   deleted or renamed.
4. **The failed-login limiter is unchanged** (`ip:` + `ftp:<name>`,
   decision 4 above).

How the code realizes them:

1. **Limits.**
   - Per drop (`src/ftp/session.rs`): `DropAuth` keeps the drops with a
     logged-in session (`ActiveDrops`). The user-detail provider, which
     libunftp calls after the credential check, claims the drop's slot and
     moves it into the `DropSession`; the `Slot` gives it back when dropped.
     libunftp drops the session's user whenever the connection ends —
     `QUIT`, a disconnect, a reset, the idle timeout — and after a refused
     login. libunftp skips its idle timeout while a transfer runs and puts
     no timeout on a running `STOR`, so a client gone mid-upload without
     a FIN or RST (a scanner losing power or Wi-Fi) would hold its session,
     and the slot, until a restart: `DropBackend::put` reads the data
     connection through `Stalled` (`src/ftp/stall.rs`), which fails the
     upload once its reader waited the idle timeout for a byte — only time
     spent waiting counts, not time the write path is busy with the last
     chunk (an S3 part upload, a DB wait) and does not read; the write path
     drops its temp file, the transfer ends and the idle timeout closes
     the session — the slot is back at most two idle timeouts (10 min)
     after the client went silent. A second login is refused with `530`
     (the provider's `UserDetailError`); the connection stays, not logged
     in, until the client quits or the idle timeout. It is not a failed
     login (the credential was valid): our limiter counts only in the
     authenticator, and libunftp's own failed-login policy is off. Slots
     are per server; `serve` runs one.
   - **Why `530`, not `421`.** libunftp 0.27 turns every error of the
     authenticator, the user-detail provider and the storage backend's
     `enter` into one `AuthFailed` message, answered
     `530 Authentication failed`; no hook sends anything else to a `PASS`.
     libunftp stays an unmodified crates.io dependency (owner, #129), so
     `421` waits for our own FTP server (#142).
   - Global (`src/ftp/listen.rs`): ByteBurrow runs its own accept loop and
     hands each connection to libunftp's `Server::service` while it holds
     one of `MAX_CONNECTIONS` (8) semaphore permits, released when the
     connection ends. A connection over the cap is answered
     `421 Too many connections, try again later` and closed at once: one
     non-blocking write into the fresh socket's empty send buffer, no task
     and no wait, so a flood of refused connections holds nothing open.
     Refusals are logged at most once a minute (`warn`, with the number of
     refused connections since the last line; a count held back is logged
     when a connection is accepted again), so a flood does not flood the
     log or the Omnia's flash.
     Each accepted connection is logged with its peer address (`info`). An
     accept error of one connection or a passing shortage (file
     descriptors, buffers) is logged and retried after 100 ms; one of the
     listening socket itself (`EBADF`, `EINVAL`, `ENOTSOCK`, `EFAULT`) ends
     the loop, and with it `serve`.
     The idle timeout (5 min, `FtpSettings::idle_timeout_secs`) is
     unchanged; it is also the stall timeout of an upload.
     Known residual: an unauthenticated connection holds its permit for
     the whole idle timeout and the cap is not per source address, so one
     LAN host keeping 8 idle connections open (renewed every 5 minutes)
     keeps the scanner out. Accepted for a LAN-only server (owner decision
     1: a global cap, no other limits); a later remedy is a shorter
     pre-login timeout or a per-address share of the cap. Also accepted:
     a refused client that sent bytes before reading (pipelining `USER`)
     gets an RST on close and may not see the `421`.
2. **Logs** (`src/ftp/log.rs`, `cli::serve::DEFAULT_LOG_FILTER`). libunftp
   logs through slog; it names the raw `USER` argument in its `PASS`
   handler's records (a failed login, a locked-out user), in a `username`
   key it adds to every later record of the connection, in its debug
   record of the `USER` command, and in the fields of its
   `tracing-attributes` spans (the session's `Debug`). The builder gets a
   slog drain (`TracingDrain`) that turns libunftp's records into root
   `tracing` events of target `byteburrow::ftp::libunftp` and drops the
   first three; the default filter is
   `…,libunftp=off,byteburrow::ftp::libunftp=info`, so the spans stay off
   while the rest of libunftp's logging stays at `info`. Our authenticator
   keeps logging logins with `credential::loggable_name` only.
3. **`DELE`/`RNTO`** (`src/storage/expected.rs`). `Storage::remove_expected`
   and `rename_expected` (no overwrite) take the session's `Expected` row
   (id + hash) and check it inside the write transaction, after
   `lock_path_row` on the path (`rename` locks source and destination in
   path order): the row must still be that file row and, on a local disk,
   a plain file of the row's size must be there. Every writer of the path
   (put, rename, copy, remove, reconcile) takes the same lock, so a replace
   either committed before the check — and is seen — or waits until the
   remove or rename committed. A mismatch is `PermissionDenied`, `550`
   over FTP, and the session forgets the path. A source gone by then
   (removed through the write path or outside ByteBurrow) is the same
   refusal, not `NotFound`, so the session forgets it too. `RNFR` keeps its immediate
   unlocked check (it answers before `RNTO` arrives); `RNTO` re-checks
   under the lock. Both storage backends implement it.

Validated in code by:

- `tests/integration/ftp_limits_integration.rs`: a second session of a
  drop is refused with `530` and its connection stays not logged in (more
  often than the limiter allows failures, neither the `ftp:<name>` nor the
  `ip:` bucket is full afterwards, and a correct login then still works),
  another drop is unaffected, and the
  slot comes back after `QUIT`, a disconnect without `QUIT`, a reset (RST)
  and the idle timeout, and after an upload stalled with both sockets
  held open (the upload fails, nothing stays behind, the session times
  out); the ninth control connection gets `421` and is
  closed, and a freed place is taken again.
- `tests/integration/ftp_toctou_integration.rs`: with the upload's row
  held `FOR UPDATE`, `DELE` and `RNTO` run into the lock (proven with
  `pg_blocking_pids`, no sleeps); the holder replaces the file on disk and
  in the row and commits; both commands answer `550` and the new content
  stays in place. Without the locked re-check both commands succeed (the
  test was checked against that). A real replace (`Storage::put_bytes`)
  queued on the same row lock — before `DELE`, and behind `RNTO` — takes
  its turn in queue order: `DELE` behind the replace answers `550` (the
  replace kept the row, its content stays); `RNTO` ahead of it moves the
  upload and the replace writes a new row at the old path. On S3 `remove_expected`/`rename_expected`
  refuse a stale row and act on the current one. `rename_expected` of a
  source already removed (write path, local and S3; outside ByteBurrow,
  local) is refused like a replaced one.
- Unit tests: `src/storage/expected_tests.rs` (row and disk matching; a
  gone source is a change only for a conditional write),
  `src/ftp/session.rs` (one slot per drop, freed with the session; a
  session's `Debug` names no other drop), `src/ftp/listen.rs` (which accept
  errors end the loop; refusals logged once per interval with a count),
  `src/ftp/stall.rs` (a stalled read fails, a slow but moving one does
  not, time the reader is not polled does not count),
  `src/ftp/log_tests.rs` (dropped records and key) and
  `src/cli/tests.rs` (the default filter keeps libunftp's records and
  never prints the username, its spans included).

## Amendment 2026-12-31: our own FTP server instead of libunftp (#142)

An implementation change: the FTP-drop decisions above and the #129
amendment stand. libunftp (~13k lines, 48 commands, slog and its own
dependency tree) was far larger than what a drop uses — passive mode,
upload only — and could not answer a refused login with `421` (#129
decision 1). Like the own DLNA server (ADR 0022) and the own S3 client
(ADR 0021 amendment, #131), ByteBurrow now runs its own minimal FTP server
in `src/ftp/`; `libunftp`, `unftp-core`, `slog` and the slog drain
(`src/ftp/log.rs`) are gone.

Owner decisions (#142):

1. **Passive mode only** (`PASV` + `EPSV`); `PORT`/`EPRT` → `502`. The
   primary real device is a Brother DCP-L2540DN series scanner.
2. **Commands:** `USER`, `PASS`, `SYST`, `FEAT`, `OPTS` (`UTF8 ON`),
   `TYPE`, `PWD`, `CWD`, `CDUP`, `MKD`, `STOR`, `DELE`, `RNFR`, `RNTO`,
   `LIST` (Unix `ls -l` format), `NLST`, `PASV`, `EPSV`, `NOOP`, `QUIT`.
   Everything else — `MLSD`, `MLST`, `SIZE`, `MDTM`, `RETR`, `APPE`,
   `REST`, `RMD`, `PORT`, `EPRT`, `STOU`, `SITE`, `ABOR`, … — is `502`;
   `RETR` never reads data. Addition: `MODE S` and `STRU F` (`200`) and
   `ALLO` (`202`) are accepted as no-ops (the RFC 1123 minimum; embedded
   clients send them before `STOR`), other modes and structures
   (`MODE B`/`C`, `STRU R`/`P`) are `504`.
3. **A second login of a drop with a live session → `421` and the control
   connection closes**, freeing its place in the cap of 8; a connection
   over the cap → `421` and close (unchanged).
4. **Every ADR 0018 / #129 invariant and behaviour is kept**; the existing
   FTP integration tests (suppaftp client) keep passing with the expected
   codes updated. Protocol unit tests, a bounded control line, the passive
   data connection taken only from the control connection's peer address
   and a timeout on the passive accept are added. No username or password
   in logs; small RSS on the Turris Omnia. FTPS (#128) comes later on
   rustls: the control and data streams stay abstract enough for it, TLS
   is not implemented.
5. Documented as this amendment, not a new ADR.

How the code realizes them:

- **Wire format** (`src/ftp/proto.rs`, pure): `parse` turns one command
  line into a `Command` (verb case-insensitive, the argument everything
  after the first space, kept as sent; `X…` aliases of `PWD`/`CWD`/`CDUP`/
  `MKD`; a required argument missing → `501`; a line that is not UTF-8 or
  empty → `500`; any other verb → `Unsupported`, `502`). The `USER` and
  `PASS` arguments are `SecretString`s, so no `Debug` of a command shows
  them, and a line not shaped like a verb (a password sent on its own
  line) is kept as `?` — so is a verb-shaped one that is not on the fixed
  list of known FTP verbs (`KNOWN_VERBS`: a short all-letter password). Only the verb is logged (`debug`). `Reply` formats
  single- and multi-line replies (`FEAT`: `211-…`, indented middle lines,
  `211 End`), any CR/LF in a text replaced so a path can never forge a
  reply line; `257` quotes paths with `"` doubled; `pasv_reply`/
  `epsv_reply` build `227 (h1,h2,h3,h4,p1,p2)` and `229 (|||port|)`;
  `list_line` writes `ls -l` lines (`-rw-r--r-- 1 ftp ftp <size> <Mon dd
  HH:MM|Mon dd  YYYY> <name>`, the year once older than six months).
- **Control connection** (`src/ftp/control.rs`): greeting `220`, then one
  command line at a time, read through `take(MAX_LINE)` (2048 bytes): a
  longer line is answered `500` and the connection closes — nothing is
  buffered without bound. Each read waits at most the idle timeout (5 min)
  and then answers `421` and closes, logged in or not. Before login only
  `USER`, `PASS`, `SYST`, `FEAT`, `OPTS`, `NOOP`, `QUIT` (and the `502`/
  `501` refusals) work; the rest is `530`. `PASS` goes to
  `DropAuth::login` (`src/ftp/session.rs`), which runs
  `credential::login` (limiter `ip:` + `ftp:<name>`, unchanged, an empty
  `PASS` a failed login) and claims the drop's session slot: `230`, or
  `421` + close when the slot is taken (not a failed login), or `530`. The
  `DropSession` — upload set and slot — lives in the connection's state,
  so the slot is given back whenever the connection ends. `TYPE` accepts
  `A`, `A N`, `I` and `L 8`; data are stored as sent in every type (no
  ASCII line-end conversion). `MODE S`/`STRU F` (`200`) and `ALLO`
  (`202`, any arguments) are logged-in no-ops that keep a pending `PASV`;
  other modes and structures are `504`. `RNTO` must directly follow its `RNFR`
  (`503` otherwise). The connection is generic over its stream
  (`AsyncRead + AsyncWrite`), so FTPS can hand in a TLS stream. Replies
  (the `150` of a transfer too) are written within the idle timeout: a
  client that sends commands but never reads the replies loses the
  connection instead of holding its place in the cap.
- **Passive mode** (`src/ftp/passive.rs`, `src/ftp/transfer.rs`): `PASV`/
  `EPSV` bind a listener on the first free port of the range (handed out
  round-robin) on the address the client reached the control connection
  on, replacing an earlier one; `PASV` announces
  `BYTEBURROW__FTP_PASSIVE_HOST` (an IPv4 address, or a DNS name resolved
  at each `PASV` within 3 s) or that address (`425` on an IPv6 control
  connection — use `EPSV` — or a name not resolved in time); `EPSV ALL`
  is `200` and refuses `PASV` (`503`) for the rest of the connection
  (RFC 2428); `EPSV <n>` opens a port only for the control connection's
  network protocol (`1` IPv4, IPv4-mapped included, `2` IPv6), any other
  number is `522 Network protocol not supported, use (1)` (or `(2)`), no
  number `501` — both drop a pending listener. `STOR`, `LIST` and `NLST` take the listener (one transfer
  per `PASV`, also when the command is refused, and so does every refused
  command — a `502`, a `501`, an unparsable line —, so a stale data
  connection never serves a later transfer), check the target first, then
  accept within 30 s (`FtpSettings::accept_timeout_secs` =
  `PASSIVE_ACCEPT_TIMEOUT_SECS`, `425` after, the listener closed) a
  connection **from the control connection's peer address only**
  — any other is closed at once and the wait goes on (logged once) —, then
  answer `150`, transfer and answer `226` (or the write path's refusal).
  `LIST` and `NLST` write their lines within the idle timeout (`426`
  otherwise); the data stream reaches the write path as a plain
  `AsyncRead`, ready for a TLS wrapper.
- **Drop operations** (`src/ftp/backend.rs`): the same checks as before,
  without libunftp's traits — every command re-loads the drop and
  re-authorizes the owner, resolves the path below the folder
  (`path::resolve(cwd, arg)`: `..` pops within the folder, escapes,
  control characters, backslashes and temp names refused) and refuses any
  symlink component; `STOR` → `Storage::put_new` over `Stalled` (`550` on
  an existing name, `552` over `MAX_UPLOAD_BYTES`, `426` for a reset or
  stalled data connection, `450` for a moved storage), `MKD` → `mkdir`,
  `DELE`/`RNFR`/`RNTO` only on the session's unchanged upload under the
  path lock (`remove_expected`/`rename_expected`), listings skip symlinks,
  temp names and names with a control character (`path::has_control`:
  names are written unescaped, a CR/LF would forge listing lines;
  `path::resolve` refuses such names anyway). `LIST`/`NLST` of a file list that one file.
- **Limits** (`src/ftp/listen.rs`, unchanged): at most `MAX_CONNECTIONS`
  (8) control connections, one more answered `421` and closed, refusals
  logged once a minute; the stalled-upload timeout (`src/ftp/stall.rs`) is
  still needed — no command is read while a `STOR` runs, so the idle
  timeout does not apply then.
- **Logs.** The default filter is
  `byteburrow=debug,tower_http=debug,sea_orm=info,sqlx=warn`: every FTP
  record is ours. Logins log the drop name only when such a drop exists
  (`credential::loggable_name`), connections the peer address, commands
  the verb only. A connection's task logs through the server's subscriber
  (`with_current_subscriber`), which lets a test capture a real session's
  log.
- **Size.** Before/after numbers of the armv7 binary and of idle and
  one-session RSS on the Omnia are pending the manual Omnia test
  ([`docs/deployment-omnia.md`](../deployment-omnia.md),
  `scripts/measure-rss.sh`); none were measured for this change.

Validated in code by:

- `src/ftp/proto_tests.rs`: command parsing (case, arguments kept as sent,
  aliases, missing arguments, unsupported verbs, non-UTF-8, a password on
  its own line, an unknown verb-shaped word such as `abcd` kept as `?`,
  `MODE`/`STRU`/`ALLO`), the `EPSV` argument (`ALL`, the matching and
  the other protocol number on IPv4, IPv6 and IPv4-mapped addresses,
  `522`/`501`), no credential in a command's `Debug` or verb, the
  pre-login command set, `LIST` option skipping, single- and multi-line
  replies and reply-line injection, `257` quoting, the `227`/`229`
  replies and the `ls -l` line format (recent and old dates).
- `src/ftp/passive.rs`: the round-robin port order (incl. a one-port range
  and the top of the port space), the announced address (setting, DNS
  name, local IPv4, IPv4-mapped, none for IPv6), a data connection
  from another address (127.0.0.2) closed while the peer's is accepted,
  and the accept timeout (`TimedOut`, the listener closed).
- `src/ftp/path.rs`, `src/ftp/backend_tests.rs`, `src/ftp/session.rs`,
  `src/ftp/listen.rs`, `src/ftp/stall.rs` as before (resolve from the
  current directory, reply codes of write and read errors).
- `tests/integration/ftp_protocol_integration.rs` (raw control
  connections): the `FEAT`/`SYST`/`OPTS`/`NOOP` replies, `530` before
  login, `503` for `PASS` without `USER` and `RNTO` without `RNFR`, `502`
  for `PORT`, `EPRT`, `RETR`, `APPE`, `REST`, `RMD`, `SIZE`, `MDTM`,
  `MLSD`, `MLST`, `SITE`, `STOU`, `ABOR`, `425` for `STOR` without
  `PASV`, the `227`/`229` replies, `PWD`/`MKD`/`CWD`/`CDUP` with a
  space in the name and `550` above the folder; an over-long line answered
  `500` and closed; a data connection from 127.0.0.2 racing the client to
  the passive port dropped while the client's upload is stored; `MODE S`,
  `STRU F` `200` and `ALLO` `202` keeping a pending `PASV` for the next
  `STOR`, `MODE B`/`C` and `STRU R`/`P` `504`, all three `530` before
  login; `EPSV 2` on IPv4 `522 … use (1)`, `EPSV x` `501`, `EPSV 1`
  opening a port, a refused `EPSV` dropping the pending one; names with
  CR/LF or a tab left out of `LIST` and `NLST`; `LIST`
  lines parsed by suppaftp's `ls -l` parser (name, size, type) and `LIST`
  of one file; the pre-login idle timeout (`421`, closed); a refused
  second session's `421` freeing its place in a full cap; `PASV` refused
  after `EPSV ALL`; a data connection opened before a refused `RETR`,
  `MLSD`, `STOR` or `RNTO` never serving the next `STOR` (`425`); a data
  connection that never comes answered `425` after a 1 s accept timeout,
  the session going on and the one-port range free for the next `EPSV`.
- `tests/integration/ftp_logs_integration.rs`: a server logging at
  `trace` into a capturing subscriber, driven through a failed login, the
  password typed as the username, lines that are the password (also a
  short all-letter one, logged as `?`), and a
  refused second session (`421`): neither the drop name nor a password
  appears in the captured log.
- `tests/integration/ftp_limits_integration.rs`: a second session of a
  drop now gets `421` and the server closes its connection (still not a
  failed login, the first session unaffected).
- `tests/integration/ftp_drop_integration.rs`: `RETR`, `RMD`, `SIZE` and
  `APPE` (to an existing and to a new name) now `502`, `APPE` storing
  nothing; the size is read from `LIST`; the chroot checks use `LIST`/
  `NLST` instead of `SIZE`. The other FTP suites run unchanged.
