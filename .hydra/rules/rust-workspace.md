---
paths:
  - "Cargo.toml"
  - "crates/**"
commands:
  - "cargo test"
  - "cargo add"
triggers:
  - deciding which crate new code belongs in
  - writing or running tests
---

# Rust workspace boundaries and tests

- Crates: `yard-proto` (wire types), `yard-core` (pure logic), `yard-daemon` (side
  effects, `yardd`), `yard-helper` (root), `yard-client` (the connection to yardd the CLI and
  Yard.app share; yard-proto and tokio only), `yard-cli` (`yard`), `yard-shim` (the PHP
  shims; depends on core and proto only, and reads the TOMLs without a daemon).
- `yard-tailnet` (sharing spec §9) is the one crate with Go in it: `crates/yard-tailnet/go/` is
  Yard's binding over Tailscale's `tsnet` (`go.mod`/`go.sum` committed, `tailscale.com` pinned),
  built by `build.rs` into a C archive with `-trimpath -mod=readonly -tags
  ts_omit_peerapiserver,ts_omit_logtail` and `GOTOOLCHAIN=local`, so `cargo build`/`test --workspace`
  need Go 1.27.4+ (`brew install go`). The Go side only wraps tsnet and is polled, never calls into
  Rust; the logic (control socket, PROXY header, forwarding, redirect) is Rust and tested against a
  fake node. No yardd test runs the real binary: they run the fake `yard-tailnet`. A
  `tailscale.com` bump is reviewed like a `Cargo.lock` change; `go mod verify` and `go test ./...`
  run in CI and the supply-chain workflow.
- Yard.app is a second workspace in `app/` on Rust 1.98.1 (`app/rust-toolchain.toml`) with its own
  `Cargo.lock` and `deny.toml`; it uses yard-proto, yard-core and yard-client by path, so those three
  must build on 1.98.1 too. `yard-app-model` holds the app's decisions with no GPUI, tokio, files or
  clock; only `yard-app` imports `gpui`, `tray-icon`, `muda` or `objc2*`. GPUI is pinned by git `rev`
  to a Zed release commit and bumped on purpose; never take a crate from Zed outside GPUI's tree
  (`ui`, `theme`, `editor` are GPL).
- Runtimes (runtimes spec) live in `yard-core::runtimes` (the contract, the recipe format, the
  carried `crates/yard-core/runtimes/*.toml`, the pin walk, Composer's rules, the shim's command) and
  `yard-daemon::runtimes` (installs, `fill_runtimes`, `in_use`, the `RuntimeLoader` that keeps each
  user recipe's last good version). The user's recipes are read by `runtimes::user::read` in core,
  given `list`/`read` closures, so yardd and the shims read them one way; `Runtimes::with_user`
  joins them to the carried ones, and yardd publishes the set in each snapshot (never a set fixed at
  start). Shim tests for user recipes (`crates/yard-shim/tests/recipes.rs`) name path versions in
  temp dirs, with `HOME` set to the temp dir. Install tests use `file://`
  fixtures shaped like getcomposer.org with `LoadOptions { allow_file_urls: true }` and a recipe
  loaded as `Origin::Carried` (only a carried recipe may have an index); daemon tests that need an
  installed Composer write `installs/composer/<v>/` and its `.yard-install.toml` by hand, so no test
  reaches the network.
- `yard-core` is pure: parse, render, decide. No spawning, binding, sockets or clock
  reads. Inject `exists` / `is_free` / `read_link` closures and `Instant`s instead.
  Side effects live in `yard-daemon`. The helper and CLI depend on core, never the reverse.
- The CLI links `yard-daemon` only for the offline commands (`doctor`, `ports check`).
  Keep business logic out of `yard-cli`; it formats and dispatches.
- Every child the daemon spawns gets the `cloexec_inherited` `pre_exec` hook
  (`yard-daemon` `fds.rs`). macOS has no `SOCK_CLOEXEC`, so without it a unit spawned
  while another thread opens a socket keeps that socket: a port probe's socket held
  this way made ports look taken. A unit that inherits sockets (`UnitSpec.inherit`,
  nginx in the privileged profile) clears `FD_CLOEXEC` on exactly those, after the hook.
- No `.unwrap()` / `.expect()` on daemon or helper runtime paths. Errors become a
  `YardError` with a hint. Tests may unwrap.
- Tests use a temp `YARD_ROOT`, free ports from `support::free_port()` (20000-29999, below macOS's
  ephemeral range, so no process's outbound connection takes one before its unit binds it; a port is free
  only when both a loopback and a wildcard bind succeed, since another program's wildcard listener,
  such as Steam's on 27036, answers on loopback) and `yard-fake-unit` (via
  `argv[0]` it stands in for nginx, dnsmasq and php-fpm, and for the service engines
  (`mysqld`, `postgres`, `initdb`, `redis-server`, `minio`), and reads the configs Yard
  rendered). Its nginx `-t` fails on `yard-test-broken` in any `.conf` under its prefix or in a single file
  an `include` there names (as real nginx follows includes). Its nginx runs in the foreground; with `NGINX` set it serves on every
  inherited socket and logs real nginx's `using inherited sockets from` line, which
  `support::inherited_starts` counts. A bare connect cannot prove inheritance, since
  yardd's own copy of the listener accepts it into the backlog. Like real nginx it
  serves every inherited socket and reads a request before answering. Like nginx, the fake exits 0 on SIGQUIT: dying of the signal makes
  macOS write a crash report, and ReportCrash holds the process (and its sockets) while
  it does, which stalls stops and flakes tests. Its `signals <port>` mode logs which of
  SIGQUIT and SIGTERM stopped it, and `stubborn <port>` ignores both, so only SIGKILL (a stop
  timeout) or SIGINT ends it.
- The fake `brew` (`<prefix>/bin/brew`) logs each call to `fake-brew.log` and the `HOMEBREW_*`
  keys it saw to `fake-brew-env.log`. `Fixture::new` seeds `fake-trust.json` with the
  `shivammathur/php` and `shivammathur/extensions` taps (what `brew trust --json=v1`
  prints; `brew trust|untrust` edit it); `fake-brew-version` sets `--version` (default
  7.0.10). Service formulae come from `fake-formulae.json` (`brew info --json=v2` objects)
  for `search`, `info --json=v2` (one or several names: it fails when any is unknown, as brew does) and `install`.
  An install of the formula named in `fake-brew-link-fail` pours its keg and then exits 1 as brew's
  link step does. `Fixture::add_php(build)` takes any build name (`8.4`, `8.4-zts`) and makes
  `opt/php@<build>` and `etc/php/<build>/conf.d`. A path PHP build in a test is a prefix the test
  makes (`sbin/php-fpm` the fake, `bin/php-config` a script printing a version and an ini dir), a
  file in `paths.php_build_files_dir()`, and either a reconcile (which checks it) or a record
  written with `yard_core::php_builds::write_state`.
- The fake `cloudflared` (`Fixture::add_cloudflared`, at brew's keg path) keeps its state beside
  itself: `calls` (one line per call), `tunnels.json` (`create`, `list` by `--name` or `--id`, `delete`), `dns-records`
  and `foreign-zones` (`route dns`), and the switches `not-ready` (`/ready` answers 503),
  `start-fails`, `login-fails` and `delete-fails`. A run serves `/ready` and `/quicktunnel`
  (`quick-<origin port>.trycloudflare.com`) on the yml's `metrics` address from the start, unlike
  the real one, which opens it only once it has a hostname.
- The fake `yard-tailnet` (`Fixture::add_tailnet`, set as `DaemonOptions.tailnet`; sharing plan)
  answers the control protocol (`yard_core::share::control`) with no network. Its node starts
  only on `init`, logged to `tailnet.log` beside it as `init <pid> <state or ->`; one started with
  no state reports node state `node:<device>:1`, and each status while `persist-now` sits beside
  it the next one. `login-needed` (its text is the link), `approve-needed` and `node-fails` set
  its state, otherwise it runs as `<device>.tailnet.example`; `start-fails` exits at start,
  `logout-fails` refuses a logout and `init-delay-<device>` (ms) holds that device's `init`. The fake `security` keeps generic passwords in
  `keychain.json` beside it and takes `add-generic-password` only through `-i` on stdin, so a
  share's node state in an argument fails a test, and exits 1 on any other word there (`quit`
  included), as the real one does; `fake-keychain-locked` makes such a write do nothing and still
  exit 0, as a locked keychain does. yardd uses that fake only because its `security` is not
  `/usr/bin/security`: with the system's it calls the Keychain API, which no test reaches.
- Recipe engines in tests (recipes plan): `Fixture::add_recipe(key, text)` writes
  `engines/<key>.toml`, and `Fixture::add_fake_formula(formula)` makes a keg whose
  `bin/fake-service` is the fake as any recipe program: it listens on every `127.0.0.1:<port>`,
  `0.0.0.0:<port>` and `--port <n>` argument and logs its arguments and PATH to
  `fake-service.log` beside itself. `npm` in a fake Node install (`add_node`, fnm's install) is the
  fake too: `install --prefix P … <pkg>@<v>` leaves `P/node_modules/.bin/fake-service`. Test
  daemons set `allow_file_urls`, so a download recipe can name a `file://` archive, and map every
  carried engine's usual port to a free one (Valkey's to Redis's).
- The fake engines (`redis-server` exits 1 with `Can't chdir to` when its conf's `dir` is missing, as
  real redis does): `mysqld --defaults-file=F` listens on the `port` in `F` and exits 1 with
  `unknown variable` when the overrides file `F` includes contains `bad`; `postgres -c port=N`,
  `redis-server F` (and `valkey-server F`, the same fake) and `minio server … --address A --console-address C` listen where they are
  told. `mysqld --no-defaults --initialize-insecure --datadir=D` and `initdb -D D` create `D/ibdata1` and
  `D/PG_VERSION`, wait `<prefix>/fake-init-delay` ms and fail while `<prefix>/fake-init-fail`
  exists; a running `mysqld` waits `<prefix>/fake-listen-delay` ms before it listens, as one in
  crash recovery does. `Fixture::add_formula(name)` makes the keg `opt/<name>/bin/<binaries>` as the fake
  brew's `install` does, and `Fixture::add_service(instance, formula, stopped)` appends an entry
  to `services.toml`. The fake brew reads `tap`, `versions.stable`, `deprecated`, `disabled` and
  `disable_date` from a `fake-formulae.json` entry, and `fake-brew-delay` (ms) holds every install, which
  keeps an add job busy while a second one is queued behind it.
- Keep unix socket paths under 104 bytes: put test sockets under a short
  `/tmp/yard-test-*` dir.
- A test that reconciles, probes or runs doctor writes a `ports.toml` first
  (`support::ports_toml(free_port(), …)`): with no file the registry seeds 8080, 8443
  and 53535, which tests never bind.
- The fake engines hold each client connection open, greet it with `fake\n` and read it to
  EOF (`support::served` reads one byte), so a test can hold a connection the way a client
  does. The fake `postgres` hands each connection to a `postgres-backend` child (the socket as
  its stdin and stdout), as the real postmaster forks a backend. `listen-tcp-after <port> <ms>`
  listens only after a delay, and with `<prefix>/fake-stop-delay` (ms) an engine logs
  `fake stopping` on SIGTERM or SIGINT and exits after the delay, so a test can act during a stop.
- Sleep tests (M4e) run on `SleepConfig { sample_interval: 50 ms, second: 1 ms, drain: 200 ms }`,
  so a `sleep_after` of `"60s"` lasts 60 ms; a test that must not fall asleep uses a long one.
  A test client that connects for a moment reads the fake's greeting before it closes:
  closing with it unread resets the connection, which leaves no `TIME_WAIT` for the idle
  count to see (M4e spec §7). Real redis, postgres and minio send nothing first; with
  `<prefix>/fake-no-greeting` the fakes do the same, so a health check's connect-and-close
  leaves a `TIME_WAIT` that only `conns::own_connection` keeps from counting. With `<prefix>/fake-fpm-delay` (ms)
  the fake `php-fpm` binds its socket only after the delay, a pool that takes a moment to start. With `<prefix>/fake-listen-delay` (ms) the fake `mysqld` and
  `redis-server` open their port only after the delay, a slow start for a wake to wait on.
  `yard-fake-unit listen-unix <socket> [<count-file>]` appends a line to the count file per
  connection it accepts, so a test can tell how often something connected.
- Timing tests use scaled-down `SupervisorConfig` / `PolicyConfig` (`support::fast()`),
  never real 5 s intervals. A test that passes on one run and fails on the next is a bug to fix, not
  to retry. Run timing suites several times before calling them done.
- yardd binds its socket before its first reconcile and answers only once its FSEvents
  watch has started. `support::daemon::Daemon::start` therefore waits for an answered
  `hello` (60 s), so a slow start never eats a call's 10 s budget.
- Starting an FSEvents stream makes fseventsd list the directory of the executable, one
  stream at a time across the machine. On macOS `target/debug/deps` keeps every build's
  object files (`split-debuginfo = "unpacked"`), and at about 300,000 files each test
  daemon took 6 s to start, so the last daemons in a test file timed out (2026-10-20).
  `Daemon::start` names that in its timeout. The fix is `cargo clean --profile dev`, never a
  longer timeout: `target/release/yardd` is what the LaunchAgent runs, so leave it alone.
  `split-debuginfo = "packed"` stops the growth but doubles a test relink, so it is not set.
- Rendering is pinned with `insta` snapshots. Review each new snapshot against the spec
  before accepting it.
- New crates follow the global rust-dependencies rule: vet them, then run `cargo deny check`.
