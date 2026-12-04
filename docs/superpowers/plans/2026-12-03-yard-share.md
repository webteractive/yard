# yard share Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `yard share <site>` opens a linked site from the maintainer's other devices over his
tailnet at `https://<adjective>-<animal>-<hash>.<tailnet>.ts.net`, private, with a real
certificate, through one `yard-tailnet` device per site.

**Architecture:** A new crate `yard-tailnet` builds Tailscale's Go `tsnet` into a C archive
and wraps it with Yard's own Rust binding; its binary, one process per share run by yardd as the
unit `share-<site>`, ends TLS and splices each visitor to a loopback nginx listener with a PROXY
v1 header. yardd owns intent (`[sites.<site>.share]`), the node key (login Keychain through
`security`), the ports, the unit and the state it reads over a control socket; the CLI, the app
and doctor read it through new `shares.*` methods. Nothing is shared with tunnels except
patterns.

**Tech Stack:** Rust 1.92 (root workspace), Go 1.27+ with `tailscale.com/tsnet`, cgo
`-buildmode=c-archive`, nginx `proxy_protocol`, `/usr/bin/security`, GPUI (app, Rust 1.98.1).

**Spec:** `docs/superpowers/specs/2026-11-25-yard-tailnet-sharing-design.md` (approved
2026-12-03). Read it first; it is the authority where this plan is silent.

## Global Constraints

- No TCP listener on the Mac's own interfaces; the only non-loopback socket is each device's
  WireGuard UDP port. Funnel is never called.
- The node state blob never appears in a plain file, a process's arguments or a log.
  `security` gets it on stdin (`security -i`), never in argv.
  (Since 2026-12-03 yardd uses the Keychain API instead, and `security -i` only for a fake
  `security`: spec §6.)
- The login URL is never logged, never written to `state/shares.json`, never put in a job line;
  it travels only in `ShareInfo.login_url` over yardd's socket, and only when it is
  `https://login.tailscale.com/…`.
- Device name: `<prefix>-<6 chars>`, prefix `<adjective>-<animal>` by default; chars from
  `abcdefghijkmnpqrstuvwxyz23456789` (no `l`, `o`, `0`, `1`); OS randomness (`getrandom` via
  `std`/`libc::arc4random_buf`). `--name` prefix: `[a-z0-9-]`, 1–56 chars, no leading or
  trailing `-`. A whole device name: DNS label, 1–63 chars.
- Names: unit and WireGuard port entry `share-<site>`; listener entry `nginx-share-<site>`;
  state dir `~/.yard/tailnet/<site>/` 0700; control socket `run/share-<site>.sock` 0600; state
  file `state/shares.json` 0600; Keychain service `dev.more.yard.tailnet`, account the site.
- Go build: `go build -buildmode=c-archive -trimpath -mod=readonly -tags
  ts_omit_peerapiserver,ts_omit_logtail`; `TS_NO_LOGS_NO_SUPPORT=1` in the unit's environment.
- Words: "share" means private only. Every share message says "on your tailnet only"; every
  tunnel message says "public". No tunnel surface says "share".
- Protocol 2.18 (from 2.17). Commit messages: lowercase prose subject, prose body, no trailers.
  Commits need the maintainer's go-ahead (Conventions); docs move with each task.
- `cargo test` never touches a Keychain, the network, Tailscale or the real `~/.yard`.

## Review Focus

1. **A login URL from the unit that is not `https://login.tailscale.com/…`** (garbled, or a
   compromised process) must never be shown, opened or forwarded. Pinned in Task 7
   (`a_login_url_off_tailscale_is_dropped`).
2. **yardd killed while shares run:** the next yardd must stop orphaned `yard-tailnet`s from
   their pid files, and a persist yardd never saved must not lose the device's sign-in when the
   unit is still up. Pinned in Task 7 (`orphaned_share_units_are_stopped`,
   `an_unsaved_persist_is_saved_after_a_restart`).
3. **A site both tunnelled and shared:** untunnel must keep the share's ports, listener and unit,
   and unshare the tunnel's. Pinned in Task 7 (`share_and_tunnel_live_side_by_side`).
4. **The blob in argv:** a `security` run that carries the state must have it only on stdin.
   Pinned in Task 6 (`the_blob_never_reaches_argv`).
5. **A hand-edited `sites.toml`:** a bad or duplicate `device`, or `stopped = "yes"`, is
   `CONFIG_INVALID` at its line, never a share with a name Tailscale rejects. Pinned in Task 1
   (`bad_share_device_is_config_invalid_at_its_line`, `two_sites_cannot_share_one_device`).

## Rulings in this plan (for the maintainer)

- **A hand edit of `device` applies on the next start** (the unit restarts with the new
  hostname; Tailscale renames the device and issues a new certificate). The spec says such a
  change "is refused while the share runs", but yardd cannot refuse a file edit; only `--name` on
  a running share is refused. Doctor reports the rename as info.
- **`shares.add` is a quick method, not a job.** It writes the table, reconciles and returns the
  `ShareInfo`; the CLI then follows `shares.list` for up to 10 minutes. A job would put the login
  URL into job lines, which the app's Activity keeps.
- **`--keep-device` writes `stopped = true`** into `[sites.<site>.share]`; `yard share <site>`
  removes it. The spec says "marked stopped" without naming the key.
- **The Go side polls, it never calls back into Rust** (no cgo callbacks): Rust asks for status
  and the latest persisted blob. tsnet's log lines are redacted in Go (a Go test pins it).

---

### Task 1: names, config and paths in yard-core

**Files:**
- Create: `crates/yard-core/src/share/mod.rs`, `crates/yard-core/src/share/words.rs`
- Modify: `crates/yard-core/src/lib.rs` (pub mod share), `crates/yard-core/src/config/sites.rs`
  (`SiteEntry.share`, checks), `crates/yard-core/src/paths.rs`,
  `crates/yard-core/src/services/engines/key.rs` (reserve `share-`)
- Test: in-file `#[cfg(test)]` modules

**Interfaces:**
- Produces:
  - `share::UNIT_PREFIX: &str = "share-"`, `share::unit(site) -> String` (`share-<site>`, also
    the WireGuard port entry), `share::listener_entry(site) -> String` (`nginx-share-<site>`)
  - `share::generate(prefix: Option<&str>) -> String` (`<prefix or adj-animal>-<6>`)
  - `share::valid_prefix(&str) -> bool`, `share::valid_device(&str) -> bool`
  - `share::KEYCHAIN_SERVICE: &str = "dev.more.yard.tailnet"`
  - `config::ShareEntry { device: Spanned<String>, stopped: bool }` (`device()` accessor),
    `SiteEntry.share: Option<ShareEntry>`
  - `Paths::tailnet_dir(site)`, `Paths::shares_state()`, `Paths::share_socket(site)`

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn generated_names_have_the_shape() {
    let n = generate(None);
    let (prefix, hash) = n.rsplit_once('-').unwrap();
    assert_eq!(hash.len(), 6);
    assert!(hash.bytes().all(|b| HASH_CHARS.contains(&b)));
    assert_eq!(prefix.split('-').count(), 2);
    assert!(valid_device(&n));
    assert!(generate(Some("blog")).starts_with("blog-"));
    assert_ne!(generate(None), generate(None));
}
#[test]
fn hash_chars_leave_out_lookalikes() {
    for c in [b'l', b'o', b'0', b'1'] { assert!(!HASH_CHARS.contains(&c)); }
}
#[test]
fn prefixes() {
    for ok in ["blog", "a", "my-app-2", &"a".repeat(56)] { assert!(valid_prefix(ok), "{ok}"); }
    for bad in ["", "-a", "a-", "Blog", "a_b", "a.b", &"a".repeat(57)] { assert!(!valid_prefix(bad), "{bad}"); }
}
#[test]
fn word_lists_are_plain_labels() {
    assert!(ADJECTIVES.len() >= 200 && ANIMALS.len() >= 200);
    for w in ADJECTIVES.iter().chain(ANIMALS) { assert!(w.bytes().all(|b| b.is_ascii_lowercase()), "{w}"); }
    // the longest pairing still fits a label with its hash
    let longest = ADJECTIVES.iter().map(|a| a.len()).max().unwrap() + ANIMALS.iter().map(|a| a.len()).max().unwrap();
    assert!(longest + 1 + 7 <= 63);
}
#[test]
fn site_share_table_is_parsed() // [sites.blog.share] device = "awesome-squid-k7m2q9" → device(), stopped false; stopped = true read
#[test]
fn bad_share_device_is_config_invalid_at_its_line() // "Blog-x", "", 64 chars, stopped = "yes" → CONFIG_INVALID naming the line
#[test]
fn two_sites_cannot_share_one_device() // same device under a and b → CONFIG_INVALID "… is already a's"
#[test]
fn share_paths() // tailnet_dir("blog") == <root>/tailnet/blog, shares_state == state/shares.json, share_socket == run/share-blog.sock
#[test]
fn share_names_are_reserved_for_recipes() // EngineKey "share-x" is_reserved
```

- [ ] **Step 2: Run them to see them fail**

Run: `source ~/.cargo/env && cargo test -p yard-core share`
Expected: FAIL to compile (`share` module, `ShareEntry` missing).

- [ ] **Step 3: Implement.** `words.rs` holds `pub const ADJECTIVES: &[&str]` and `ANIMALS`,
  at least 200 each, single lowercase words, plain and inoffensive in any pairing (no body,
  violence, politics, religion; reviewer reads both lists). `generate` draws word indexes and
  6 hash chars from `libc::arc4random_uniform`. `ShareEntry` uses `deny_unknown_fields`;
  `check_shares` in `sites.rs` runs beside `check_tunnels`, ordering by span like it.
  `tailnet_dir` lives under the data root (`<root>/tailnet/<site>`), which is `~/.yard` in
  production. Add `"share-"` to `RESERVED_PREFIXES` (7 entries).

- [ ] **Step 4: Run the tests**

Run: `cargo test -p yard-core`
Expected: PASS.

- [ ] **Step 5: Commit** — `git add crates/yard-core && git commit -m "share names, the share table and its paths"`

### Task 2: the wire

**Files:**
- Modify: `crates/yard-proto/src/types.rs`, `methods.rs`, `events.rs`, `error.rs`, `lib.rs`
  (`PROTOCOL_VERSION = "2.18"`), `crates/yard-client/src/api.rs`, `.hydra/rules/rpc-protocol.md`

**Interfaces:**
- Produces:
  - `ShareState { Starting, NeedsLogin, NeedsApproval, Running, Stopped, Failed, #[serde(other)] Other }` (snake_case)
  - `ShareInfo { site, device: String, url: Option<String>, dns_name: Option<String>, state: ShareState, login_url: Option<String>, key_expiry: Option<String> /* RFC 3339 */, unit: String, port: u16, wg_port: u16, last_error: Option<String> }`
  - `ShareRemoved { site, logged_out: bool, left_in_console: bool }`
  - methods `SHARES_LIST = "shares.list"` (`() → Vec<ShareInfo>`), `SHARES_ADD = "shares.add"`
    (`ShareAddParams { site, name: Option<String> } → ShareInfo`), `SHARES_REMOVE =
    "shares.remove"` (`ShareRemoveParams { site, #[serde(default)] keep_device: bool } → JobStarted`)
  - `Event::ShareChanged { share: Box<ShareInfo> }`, `Topic::Shares`
  - `ErrorCode::{SiteShared, ShareNotFound, TailnetMissing}` (`SITE_SHARED`, `SHARE_NOT_FOUND`, `TAILNET_MISSING`)
  - `api::SHARES_LIST`, `SHARES_ADD`, `SHARES_REMOVE`

- [ ] **Step 1: Failing test** `share_wire_names` in `types.rs`, beside `tunnel_wire_names`:
  `NeedsLogin` ↔ `"needs_login"`, an unknown state reads `Other`, the three codes' names, a
  `ShareInfo` round-trips, `Event::ShareChanged.topic() == Some(Topic::Shares)`; and the
  protocol test asserts `"2.18"`.
- [ ] **Step 2:** `cargo test -p yard-proto` — Expected: FAIL to compile.
- [ ] **Step 3:** Add the types, methods to the method list, the client constants, and the
  rpc-protocol rule's line for 2.18.
- [ ] **Step 4:** `cargo test -p yard-proto -p yard-client` — Expected: PASS.
- [ ] **Step 5: Commit** — "shares on the wire, protocol 2.18"

### Task 3: the share listener in nginx

**Files:**
- Modify: `crates/yard-core/src/render/nginx.rs`, `crates/yard-daemon/src/reconcile.rs`
  (caller), `.hydra/rules/port-registry.md`

**Interfaces:**
- Produces: `render::nginx::ShareListener { port: u16 }`; `nginx_site(ctx, site, wake,
  tunnel: Option<&TunnelListener>, share: Option<&ShareListener>) -> String`.

- [ ] **Step 1: Failing tests** in `nginx.rs`:

```rust
#[test]
fn a_share_listener_takes_proxy_protocol() {
    let conf = nginx_site(&ctx, &site, false, None, Some(&ShareListener { port: 29001 }));
    assert!(conf.contains("listen 127.0.0.1:29001 proxy_protocol;"));
    assert!(conf.contains("set_real_ip_from 127.0.0.1;"));
    assert!(conf.contains("real_ip_header proxy_protocol;"));
    assert!(conf.contains("fastcgi_param HTTPS on")); // as the tunnel body says it
    assert!(conf.contains("only yard-tailnet (share-blog) connects here"));
}
#[test]
fn a_tunnel_listener_renders_as_before() // snapshot or exact string of today's tunnel block, with share None
#[test]
fn a_site_can_have_both_listeners() // both blocks present, distinct ports
```

- [ ] **Step 2:** `cargo test -p yard-core render::nginx` — Expected: FAIL to compile.
- [ ] **Step 3:** Add `share_block` as a sibling of `tunnel_block` (same body with
  `tunnelled = true`, so PHP gets `HTTPS=on` and a proxy sends `Forwarded::Tunnel`), including the
  site's override but no tunnel override. Callers pass `None` for now.
- [ ] **Step 4:** `cargo test -p yard-core -p yard-daemon` — Expected: PASS.
- [ ] **Step 5: Commit** — "the share listener in nginx"

### Task 4: the Go binding (`crates/yard-tailnet`)

**Files:**
- Create: `crates/yard-tailnet/Cargo.toml`, `build.rs`, `src/lib.rs`, `src/ffi.rs`,
  `go/go.mod`, `go/go.sum`, `go/binding.go`, `go/redact.go`, `go/binding_test.go`
- Modify: root `Cargo.toml` (member), `deny.toml` only if a new crate needs it

**Interfaces:**
- Produces (C ABI, exported from Go; Rust wraps each in `ffi.rs` as a safe `Node`):
  - `int64_t ytn_start(const char *hostname, const char *dir, uint16_t udp_port, const uint8_t *state, size_t len)` → handle > 0, else 0 and `ytn_last_error()` says why
  - `char *ytn_status(int64_t h)` → JSON `{"backend_state","auth_url","dns_name","key_expiry"}` (freed by `ytn_free`)
  - `int ytn_take_persist(int64_t h, uint64_t after, uint8_t **out, size_t *len, uint64_t *seq)` → 1 when a blob newer than `after` exists
  - `int64_t ytn_listen(int64_t h, uint16_t port, int tls)` → listener id
  - `int ytn_accept(int64_t listener, int *fd, char **remote)` → blocks; `fd` is Rust's end of a socketpair Go splices to the tsnet conn
  - `int ytn_logout(int64_t h)`, `void ytn_close(int64_t h)`, `void ytn_free(void *)`, `char *ytn_last_error(void)`
  - Rust: `pub struct Node` with `start(&StartArgs) -> Result<Node>`, `status() -> Result<RawStatus>`, `take_persist(after: u64) -> Option<(u64, Vec<u8>)>`, `listen(port, tls) -> Result<Listener>`, `Listener::accept() -> Result<(OwnedFd, String)>` (blocking), `logout() -> Result<()>`; `Drop` closes.

- [ ] **Step 1: Failing Go tests** (`go test ./...` in `go/`, offline):
  `TestStoreKeepsEveryWriteAndCountsThem` (the `ipn.StateStore` the binding gives tsnet
  serializes its whole map into one blob, bumps a sequence on each `WriteState`, and starts from
  a blob it was given); `TestRedactDropsLoginURLs` (a line containing
  `https://login.tailscale.com/a/abc123` comes out with `<login link>` in its place, any path);
  `TestNoFunnel` (grep-style test: the package source never names `Funnel` or
  `ListenFunnel`).
- [ ] **Step 2:** `cd crates/yard-tailnet/go && go test ./...` — Expected: FAIL (no package).
- [ ] **Step 3: Implement.** Pin `tailscale.com` to the newest stable release on the build day
  (v1.104.7 was current on 2026-11-25), `go 1.27` in `go.mod`, `go mod tidy`, commit `go.sum`.
  `binding.go`: `tsnet.Server{Hostname, Dir, Port, Store, Logf: redacted stderr, UserLogf:
  redacted stderr}`, handles in a mutex-guarded map, `//export` each function; accept makes
  `syscall.Socketpair(AF_UNIX, SOCK_STREAM)`, copies both ways between the TLS conn and its end,
  and returns the other fd and `conn.RemoteAddr().String()`. `build.rs` runs the Global
  Constraints' `go build` into `OUT_DIR`, links the archive (`-framework CoreFoundation
  -framework Security -lresolv`), reruns on changes under `go/`, and fails with "Go 1.27 or later
  is needed: brew install go" when `go` is missing or older.
- [ ] **Step 4: Rust smoke test** `binding_links_and_reports_an_error` in `src/lib.rs`:
  `Node::start` with an empty hostname returns an error carrying `ytn_last_error`'s text (proves
  the archive links and errors cross the boundary; no network).
- [ ] **Step 5:** `go test ./...` and `cargo test -p yard-tailnet` — Expected: PASS.
- [ ] **Step 6:** `go mod verify` — Expected: `all modules verified`.
- [ ] **Step 7: Commit** — "yard-tailnet: our binding over tsnet"

### Task 5: the yard-tailnet process

**Files:**
- Create: `crates/yard-core/src/share/control.rs` (protocol types; yardd and the fake use them),
  `crates/yard-tailnet/src/main.rs`, `src/proxy.rs`, `src/redirect.rs`, `src/serve.rs`
- Test: in-file tests

**Interfaces:**
- Consumes: Task 4's `Node`; Task 1's names.
- Produces:
  - `share::control::Request` (serde tag `op`): `Init { state: Option<String> /* base64 */ }`,
    `Status`, `Saved { seq: u64 }`, `Logout`
  - `share::control::Reply`: `Ok`, `Status(NodeStatus)`, `Error { message }`
  - `NodeStatus { state: NodeState, login_url: Option<String>, dns_name: Option<String>, key_expiry: Option<String>, persist: Option<Persist> }`, `Persist { seq: u64, state: String /* base64 */ }`, `NodeState { Starting, NeedsLogin, NeedsApproval, Running, Failed { reason } }`
  - One JSON object per line each way, one request per line.
  - CLI: `yard-tailnet --site <s> --device <d> --origin <port> --udp-port <p> --dir <path> --control <sock>`, `--version`.
  - `proxy::header(visitor: &str, local_port: u16) -> String` (`PROXY TCP4|TCP6 <ip> 127.0.0.1 <port> 443\r\n`)

- [ ] **Step 1: Failing tests**

```rust
#[test] fn proxy_header_for_v4_and_v6() // "192.0.2.7:51234" → "PROXY TCP4 192.0.2.7 127.0.0.1 51234 443\r\n"; "[fd7a::1]:443" → TCP6
#[test] fn proxy_header_refuses_an_unparsable_peer() // "garbage" → Err, so the connection is closed, never forwarded unlabelled
#[test] fn redirect_answers_308_to_https() // "GET /a?b HTTP/1.1\r\nHost: x\r\n\r\n" with dns "d.example" → "HTTP/1.1 308 …\r\nLocation: https://d.example/a?b\r\n"
#[test] fn redirect_drops_a_request_line_over_8k()
#[test] fn backend_states_map() // "NeedsLogin"+auth → NeedsLogin, "NeedsMachineAuth" → NeedsApproval, "Running" → Running, "Starting"/"NoState" → Starting, "Stopped" → Failed
#[test] fn control_waits_for_init_then_answers_status() // serve.rs against a FakeNode behind a trait, over a UnixStream pair
#[test] fn saved_clears_only_the_acknowledged_persist() // Saved{seq: 2} after persists 1..3 keeps 3 pending
```

- [ ] **Step 2:** `cargo test -p yard-tailnet` — Expected: FAIL to compile.
- [ ] **Step 3: Implement.** `serve.rs` takes the node behind a small trait (the real `Node` and a
  test fake), binds the control socket 0600 (removing a stale one), waits for `Init`, then
  starts the node; once `Running`, listens on 443 (TLS) and 80; each accepted fd goes on a tokio
  task: connect `127.0.0.1:<origin>`, write `proxy::header`, `copy_bidirectional`. Port 80 conns
  get `redirect`. `Logout` calls `Node::logout` and answers before exiting 0. SIGTERM closes the
  node. Logs go to stderr (the unit log) and never print a status's `login_url` or a blob.
- [ ] **Step 4:** `cargo test -p yard-tailnet -p yard-core` — Expected: PASS.
- [ ] **Step 5: Commit** — "the yard-tailnet process"

### Task 6: the node key in the Keychain

**Files:**
- Create: `crates/yard-daemon/src/share/keychain.rs`
- Modify: `crates/yard-daemon/src/bin/yard-fake-unit.rs` (`security -i` and the generic-password verbs)

**Interfaces:**
- Produces: `trait NodeStore: Send + Sync { fn read(&self, site: &str) -> Result<Option<Vec<u8>>, YardError>; fn write(&self, site: &str, blob: &[u8]) -> Result<(), YardError>; fn delete(&self, site: &str) -> Result<(), YardError>; }` and `Keychain { security: PathBuf }` implementing it.

- [ ] **Step 1: Failing tests** (against the fake `security`, which logs its argv to `security.log` and keeps items in a file beside it):

```rust
#[test] fn write_then_read_round_trips() // write("blog", b"\x00blob") then read == Some(same)
#[test] fn a_missing_item_reads_none()
#[test] fn delete_is_quiet_when_nothing_is_there()
#[test] fn the_blob_never_reaches_argv() // after write, security.log has no base64 of the blob and no -w value
```

- [ ] **Step 2:** `cargo test -p yard-daemon keychain` — Expected: FAIL to compile.
- [ ] **Step 3: Implement.** Write: run `security -i`, send `add-generic-password -U -s
  dev.more.yard.tailnet -a <site> -w <base64>` on stdin, then `quit`. Read: `security
  find-generic-password -s … -a <site> -w`, base64-decode stdout; exit 44 is `None`. Delete:
  `delete-generic-password -s … -a <site>`, 44 is fine. Site names are already validated
  (`valid_name`); quote nothing into a shell.
- [ ] **Step 4:** `cargo test -p yard-daemon keychain` — Expected: PASS.
- [ ] **Step 5: Commit** — "the share node key in the login keychain"

### Task 7: shares in yardd

**Files:**
- Create: `crates/yard-daemon/src/share/mod.rs` (plan, ports, units, info, orphans),
  `share/monitor.rs`, `share/state.rs`
- Modify: `crates/yard-daemon/src/daemon.rs` (`DaemonOptions.tailnet: Option<PathBuf>`,
  `node_store`, `Context.shares`), `reconcile.rs` (settle ports after tunnels, pass
  `ShareListener`, add units, `prepare_dirs` creates `tailnet/<site>` 0700), `state.rs`
  (`Snapshot.shares`), `probe.rs` (`proto_for("share-…") == Udp`), `reconcile.rs`'s
  entry→unit map (`nginx-share-` → nginx), `yard-fake-unit.rs` (a `yard-tailnet` mode),
  `tests/support/*.rs`
- Test: `crates/yard-daemon/tests/shares.rs`

**Interfaces:**
- Consumes: Tasks 1–6.
- Produces:
  - `share::Planned { device: String, stopped: bool, port: u16, wg_port: u16 }`
  - `share::settle_ports(sites_cfg, sites, tailnet: Option<&Path>, registry, is_free_tcp, is_free_udp, warnings) -> BTreeMap<String, Planned>` (a stopped share keeps its ports but runs no unit; entries of shares gone are dropped by their own prefixes only)
  - `share::units(paths, tailnet, shares) -> Vec<UnitSpec>`: env `TS_NO_LOGS_NO_SUPPORT=1`, `Health::Unix(paths.share_socket(site))` (the control socket; yard-tailnet opens no local TCP port), `ports: vec![(wg_port, Proto::Udp)]`, `Reload::Restart`, pid file `run/share-<site>.pid`, `start_timeout` 30 s; args change (a new device) restarts it
  - `share::info(site, planned, unit, live: Option<&NodeStatus>) -> ShareInfo` (`url` = `https://<dns_name without trailing dot>/` once running)
  - `share::stop_orphans(paths, tailnet) -> Vec<(String, u32)>`
  - `share::monitor::spawn(ctx, every)`: per running share, connect `run/share-<site>.sock`, send `Init` (the Keychain blob) once per unit pid, ask `Status`, save any `persist` through `NodeStore::write` then send `Saved`, keep the last status in `Context.shares.live`, emit `ShareChanged` when state, url, login_url or last_error change, and write `state/shares.json` (`{site: {device, dns_name, key_expiry, state}}`, never the login URL).
  - `share::valid_login_url(&str) -> bool`: `https://login.tailscale.com/` prefix, no userinfo, no whitespace, ≤ 512 bytes.

- [ ] **Step 1: Failing tests** in `tests/shares.rs` (test daemon with the fake `yard-tailnet`
  at `DaemonOptions.tailnet`; the fake reads `login-needed`, `approve-needed`, `fail` files
  beside it, answers the control protocol, persists a blob after `Init`, and serves the origin
  through on the listener port it is told):

```rust
#[tokio::test] async fn a_share_starts_its_unit_and_listener() // [sites.x.share] device written by hand → unit share-x running, nginx conf has the proxy_protocol listener, ports nginx-share-x (tcp) and share-x (udp) are auto
#[tokio::test] async fn needs_login_then_running() // fake starts in login-needed: info.state NeedsLogin with login_url; remove the file → Running with url https://<device>.tailnet.example/
#[tokio::test] async fn a_login_url_off_tailscale_is_dropped() // fake reports https://evil.example/a → login_url None, state still NeedsLogin
#[tokio::test] async fn the_persisted_blob_reaches_the_keychain() // fake security's items file holds the site's item after the first status
#[tokio::test] async fn an_unsaved_persist_is_saved_after_a_restart() // stop yardd before Saved, start a new one: the blob arrives, init not repeated to the same pid
#[tokio::test] async fn orphaned_share_units_are_stopped() // kill yardd -9, start again: the old fake pid is gone before the first reconcile
#[tokio::test] async fn share_and_tunnel_live_side_by_side() // quick tunnel + share on one site; removing the tunnel keeps share ports and unit, and the reverse
#[tokio::test] async fn a_stopped_share_runs_no_unit() // stopped = true → no unit, ShareState::Stopped
#[tokio::test] async fn shares_json_has_no_login_url()
#[test] fn login_urls() // valid_login_url accepts https://login.tailscale.com/a/1f2e, refuses http://, https://login.tailscale.com.evil.com/, https://u@login.tailscale.com/, a space
```

- [ ] **Step 2:** `cargo test -p yard-daemon --test shares` — Expected: FAIL to compile.
- [ ] **Step 3: Implement** as the Interfaces say. `DaemonOptions::production` sets `tailnet`
  to `yard-tailnet` beside the current exe, like `shim`. A missing binary is a reconcile warning
  per share (`share-<site>: …`), never a failed reconcile. The monitor runs every
  `tunnel_poll`.
- [ ] **Step 4:** `cargo test -p yard-daemon` — Expected: PASS (whole crate; shares and tunnels
  both).
- [ ] **Step 5: Commit** — "yardd runs shares"

### Task 8: shares.* and unlink

**Files:**
- Create: `crates/yard-daemon/src/rpc/shares.rs`
- Modify: `rpc/mod.rs` (dispatch), `rpc/handlers.rs` (`unlink`), `rpc/info.rs` (site detail
  shows the share), `tests/shares.rs`

**Interfaces:**
- Produces: `shares::list`, `shares::add(ctx, ShareAddParams) -> ShareInfo`, `shares::remove(ctx, ShareRemoveParams) -> JobStarted` (job kind `share-remove`, result `ShareRemoved`).

- [ ] **Step 1: Failing tests** in `tests/shares.rs`:

```rust
#[tokio::test] async fn add_writes_a_generated_device_and_returns_info() // device matches adj-animal-6, sites.toml has it, state Starting or NeedsLogin
#[tokio::test] async fn add_with_name_uses_the_prefix() // name "blog" → device "blog-xxxxxx"
#[tokio::test] async fn add_again_returns_the_same_share() // same device, no rewrite
#[tokio::test] async fn add_with_another_name_is_refused() // INVALID_ARGUMENT, hint "yard unshare <site>"
#[tokio::test] async fn add_a_bad_name_is_refused() // "Bad_Name" → INVALID_ARGUMENT naming the rule
#[tokio::test] async fn add_without_yard_tailnet_is_tailnet_missing()
#[tokio::test] async fn add_restarts_a_kept_device() // stopped = true removed, unit runs, no new device
#[tokio::test] async fn remove_logs_out_and_forgets() // fake saw Logout; table gone; keychain item gone; tailnet/<site> gone; result logged_out true
#[tokio::test] async fn remove_keep_device_keeps_name_and_key() // stopped = true, item and dir stay
#[tokio::test] async fn remove_while_the_unit_is_down_still_cleans_up() // fake in fail → left_in_console true, item and dir gone
#[tokio::test] async fn remove_without_a_share_is_share_not_found()
#[tokio::test] async fn unlink_refuses_a_shared_site() // SITE_SHARED, hint "yard unshare x"
#[tokio::test] async fn site_detail_shows_the_share() // sites.detail carries the share's url and state beside the tunnel's
```

- [ ] **Step 2:** `cargo test -p yard-daemon --test shares` — Expected: FAIL.
- [ ] **Step 3: Implement.** `add`: site exists; `name` passes `valid_prefix`; existing share
  with a different name → refuse; else write `[sites.<site>.share] device` (generated once) and
  drop `stopped`, reconcile, return `info`. `remove` job: send `Logout` over the control socket
  (5 s), then edit `sites.toml` (remove the table, or set `stopped = true` with
  `keep_device`), reconcile (the unit stops), and without `keep_device` delete the Keychain item
  and `tailnet/<site>`. Job lines name the device and say whether it was signed out or is left in
  the admin console; never a URL.
- [ ] **Step 4:** `cargo test -p yard-daemon` — Expected: PASS.
- [ ] **Step 5: Commit** — "shares.add, shares.remove and unlink's refusal"

### Task 9: doctor

**Files:**
- Modify: `crates/yard-daemon/src/doctor.rs` (`DoctorInput.shares: Vec<ShareInfo>`, `share_checks`), `crates/yard-daemon/tests/doctor.rs`

- [ ] **Step 1: Failing tests** `share_checks_say_what_to_do`: NeedsLogin → warn `share:<site>`
  hint `yard share <site>` (which shows the link again); NeedsApproval → warn naming the admin
  console; key expiry in 10 days → warn "sign in again"; in 30 days → ok; dns name
  `blog-k7m2q9-1.…` for device `blog-k7m2q9` → info naming the real name; a configured share and
  no `yard-tailnet` → fail `share-binary`; no shares → no share checks at all.
- [ ] **Step 2:** `cargo test -p yard-daemon --test doctor` — Expected: FAIL.
- [ ] **Step 3: Implement** beside `tunnel_checks`, reading `input.shares` (from yardd) and
  `state/shares.json` when yardd is down.
- [ ] **Step 4:** `cargo test -p yard-daemon` — Expected: PASS.
- [ ] **Step 5: Commit** — "doctor checks shares"

### Task 10: the CLI, and tunnels lose the word share

**Files:**
- Create: `crates/yard-cli/src/commands/shares.rs`
- Modify: `crates/yard-cli/src/cli.rs` (`Share`, `Unshare`, `Shares`; tunnel help text),
  `commands/mod.rs`, `commands/tunnels.rs` (wording), `crates/yard-cli/tests/cli.rs`
  (+ snapshots), `.hydra/rules/cli-output.md`

**Interfaces:**
- Consumes: Task 2's methods.

- [ ] **Step 1: Failing tests** in `tests/cli.rs` against a test daemon with the fake unit:

```rust
#[test] fn share_prints_the_url_and_says_private() // "Shared blog → https://…ts.net/" and "On your tailnet only"
#[test] fn share_prints_the_sign_in_link_and_waits() // fake in login-needed: prints the link once, then the URL after the file goes
#[test] fn share_with_name_warns_once_that_it_is_public() // first time names crt.sh; again (same share) says nothing
#[test] fn share_json_is_the_share_info()
#[test] fn shares_lists_url_state_and_expiry() // and a needs_login row shows its link
#[test] fn unshare_says_signed_out_or_left_in_console()
#[test] fn share_in_a_project_shares_that_site()
#[test] fn no_tunnel_text_says_share() // `yard tunnel --help`, the chooser, `yard tunnels` output: no "Share"/"shared"; each says "public"
```

- [ ] **Step 2:** `cargo test -p yard-cli` — Expected: FAIL.
- [ ] **Step 3: Implement.** `yard share [site] [--name <prefix>] [--json]`; with a tty the link
  is opened with `/usr/bin/open` only after `valid_login_url` (re-checked in the CLI); waits up to
  10 min following `shares.list` every second, printing state changes once each; Ctrl-C leaves
  the share as is and says `yard shares` shows the link again. `yard unshare [site]
  [--keep-device]` waits the job. `yard shares [--json]`. Tunnel wording: "Share {site} at:" →
  "Tunnel {site} at (public):", "Shared … →" → "Tunnelled … → (public)", the `Tunnel` help
  "Put a site on the internet at a public URL…", `Untunnel` "Take a site off the internet…".
  Snapshots updated.
- [ ] **Step 4:** `cargo test -p yard-cli` — Expected: PASS.
- [ ] **Step 5: Commit** — "yard share, unshare and shares; tunnels say public"

### Task 11: Yard.app

**Files:**
- Create: `app/yard-app/src/screens/shares.rs`
- Modify: `app/yard-app/src/state.rs` (`shares: Resource<Vec<ShareInfo>>`, `ResourceKey::Shares`,
  `ShareChanged` upsert, `shares.list` in the epoch batch), `screens/mod.rs`, `window/main.rs`
  (a Shares tab beside Tunnels, `shown_on`), `screens/tunnels.rs` and `screens/forms.rs`
  (wording), `screens/tests.rs`, `app/yard-app-model/src/hint.rs` (the `yard share` /
  `yard unshare` hints), `app/scripts/checklist-installs.sh` (T1/T2 labels, new SH1/SH2)

- [ ] **Step 1: Failing tests** in `screens/tests.rs`: `shares_tab_lists_each_share` (site, URL,
  state, Copy URL, Open); `sign_in_shows_only_for_needs_login` (and opens only a
  `valid_login_url`); `share_sheet_sends_site_and_name` (`shares.add` params);
  `unshare_runs_the_job`; `tunnels_say_tunnel_not_share` (buttons "Tunnel…", "Start quick
  tunnel", "Tunnel on my domain", "Stop tunnel"; sheet "Put a site on the internet").
- [ ] **Step 2:** `cd app && cargo test --workspace --locked` — Expected: FAIL.
- [ ] **Step 3: Implement** per the app rule (A11y ids, `on_press`, errors under `ActionId`s
  shown on the Shares screen). Rename checklist-installs' T1/T2 labels and add SH1 (Share… on a
  site shows needs-login then its URL with the fake) and SH2 (Unshare ends it).
- [ ] **Step 4:** `cd app && cargo test --workspace --locked && cargo clippy --workspace --all-targets --locked -- -D warnings` — Expected: PASS.
- [ ] **Step 5: Commit** — "yard.app shares, and tunnels say tunnel"

### Task 12: packaging, CI, docs and the real-machine script

**Files:**
- Create: `scripts/e2e-share.sh`
- Modify: `app/scripts/bundle.sh` (Helpers gains `yard-tailnet`), `scripts/release.sh`
  (`-p yard-tailnet`, version check), `.github/workflows/ci.yml` (`go version`; `go mod verify`
  in `crates/yard-tailnet/go`), `.github/workflows/supply-chain.yml` (the same verify),
  `README.md` (Sharing on your tailnet: commands, the public name, who can reach it, Vite's
  `allowedHosts` needing `.ts.net`), `DEVELOPMENT.md` (Go prerequisite, `yard-tailnet`,
  `e2e-share.sh`), `AGENTS.md` (Setting up a Mac step 3 adds `go`; Status; Layout gains
  `crates/yard-tailnet`; Build & test gains `e2e-share.sh`), `.hydra/rules/rust-workspace.md`
  (Go in the build, the crate's place), `docs/superpowers/specs/2026-11-25-yard-tailnet-sharing-design.md`
  (a §13 listing what the build decided and the rulings above)

- [ ] **Step 1: `scripts/e2e-share.sh`**, shellcheck-clean, run only with the maintainer's
  approval: refuses unless yardd is built from this checkout, `tailscale status` shows this Mac
  on a tailnet, and no `[sites.*.share]` exists; links a scratch PHP site under `$TMPDIR` whose
  page prints `HTTPS`, `REMOTE_ADDR` and `HTTP_HOST`; `yard share` it (the maintainer signs in);
  curls the URL from this Mac and checks the page (`HTTPS=on`, a `100.` or `fd7a:` address, the
  ts.net host); checks `lsof -nP -iTCP -sTCP:LISTEN` gained no listener outside loopback and
  `dig @1.1.1.1 <name>` has no answer; `yard unshare`; checks the Keychain item
  (`security find-generic-password -s dev.more.yard.tailnet -a <site>`, exit 44) and
  `~/.yard/tailnet/<site>` are gone; backs up and restores `sites.toml` and `ports.toml`, and
  fails if Herd's resolver changed.
- [ ] **Step 2:** `shellcheck scripts/e2e-share.sh` — Expected: clean.
- [ ] **Step 3:** `app/scripts/bundle.sh` against a release build lists
  `Contents/Helpers/yard-tailnet` and `yard-tailnet --version` names the commit.
- [ ] **Step 4:** Grep the docs for `tunnel`'s old share wording, `yard share`, `SITE_SHARED`,
  `share-<site>`, `yard-tailnet`, `2.18`; fix what no longer matches.
- [ ] **Step 5:** Root: `cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked`, `cargo deny check` — Expected: all pass. Then `cargo clean --profile dev`.
- [ ] **Step 6: Commit** — "yard-tailnet ships, and the docs say how to share"

After Task 12: the final whole-branch review, then (with the maintainer's approval)
`checklist-installs.sh` and `scripts/e2e-share.sh` on this Mac, and the check from a phone.
