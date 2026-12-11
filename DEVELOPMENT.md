# Developing Yard

How to build Yard from source, run it, and check it on a real Mac. [`AGENTS.md`](AGENTS.md)
has the full build, test and lint commands and the project's conventions, and the design is in
[`docs/superpowers/specs/2026-10-19-yard-design.md`](docs/superpowers/specs/2026-10-19-yard-design.md).

## How it fits together

A Rust daemon (`yardd`, a user LaunchAgent) runs nginx, dnsmasq and a php-fpm pool per PHP
version, all from Homebrew and all as the user. A small root helper (`yard-helper`, a
LaunchDaemon) does the few things that need root through a fixed set of verbs: it writes
`/etc/resolver/<tld>`, and in the privileged profile it opens ports 80 and 443 on loopback and
hands the sockets to yardd. Root never runs nginx. The `yard` CLI and Yard.app talk to the
daemon over a unix socket.

The root workspace holds the daemon, helper, CLI, shims and their shared crates; `crates/` lists
them. `crates/yard-tailnet` is `yard share`'s device: Yard's own binding over Tailscale's Go `tsnet`,
which its `build.rs` builds with Go into a C archive (`crates/yard-tailnet/go/`), and the
`yard-tailnet` binary yardd runs once per shared site. Yard.app is a second workspace in `app/`
(Rust and GPUI) on its own toolchain.

## Prerequisites

- An Apple Silicon Mac with Homebrew at `/opt/homebrew`.
- Rust 1.92 from rustup (`rust-toolchain.toml` pins it). Homebrew's `rust` formula ignores
  the pin, so use rustup instead of it. Yard.app needs Rust 1.98.1 (`app/rust-toolchain.toml`)
  and Xcode 26 for the macOS 26 SDK.
- Go 1.27.4 or later (`brew install go`), which `cargo build` and `cargo test` of the root workspace
  need for `yard-tailnet`; its `build.rs` says so when Go is missing or older, and never downloads
  a toolchain. The pinned `tailscale.com` is in `crates/yard-tailnet/go/go.mod`; a bump is reviewed
  like a `Cargo.lock` change, and `go mod verify` and `go test ./...` run there in CI.
- nginx, dnsmasq and PHP from Homebrew; Yard runs them itself. `yard start` installs nginx
  and dnsmasq when they are missing, after asking (`--yes` does not ask), and `yard link`
  installs the PHP a project needs. `yard tunnel` also needs `brew install cloudflared`, and
  the e2e scripts need `jq` and `shellcheck`.

Yard only uses the installed binaries; do not start them with `brew services`. A `dnsmasq` keg
with no files in it needs `brew reinstall dnsmasq`. `yard doctor` says which of these is missing.

## Build and run

```sh
cargo build --release
ln -sf "$PWD/target/release/yard" ~/.local/bin/yard   # any directory on PATH
sudo ./target/release/yard helper install             # in a real terminal
yard start
yard doctor                                           # every check should say ok
```

The symlink keeps `yard` current across rebuilds; it still finds `yardd` and `yard-helper`
beside the binary it points at. `yard start` installs
`~/Library/LaunchAgents/dev.more.yard.daemon.plist` and starts `yardd` from beside the `yard`
binary. A rebuilt yardd runs after `yard stop && yard start`.

Run the helper install in a real terminal: sudo needs one to ask for the password. It is needed
again only when the helper's revision changes; `yard doctor` says so. Re-run over a helper from
before nginx ran as the user, it stops the root nginx that helper started and removes the two
files it left owned by root (`logs/nginx-error.log`, `run/nginx.pid`), naming each file and the
next step.

Yard.app: `cd app && cargo test --workspace --locked`, and `app/scripts/bundle.sh` builds
`app/target/Yard.app` (ad hoc signed, for this Mac).

## Tests

`cargo test --workspace` runs the root suite; it uses a temporary data root and free ports, and
never touches the real `~/.yard`, `/etc/resolver` or ports 53, 80, 443, 8080, 8443 and 53535.
CI also runs `cargo fmt --check` and `cargo clippy --workspace --all-targets -- -D warnings`, and
`cargo deny check` gates dependency changes.

The `scripts/e2e-*.sh` scripts check the real daemon on a real Mac, against `~/.yard`, and clean
up what they add:

- `e2e-m1.sh` links a PHP app and proxies another, curls both on `.yard:8080`, and, where 80 and
  443 are free, switches to the privileged profile and back.
- `e2e-m2.sh` checks multi-PHP and extensions, and `e2e-m3.sh` HTTPS (with PHP calling a
  secured site through Yard's CA bundle).
- `e2e-m4a.sh` checks the `.yard` file, and `e2e-m4a1.sh` the managed `.yard` (and that
  `git status` stays clean).
- `e2e-m4b.sh` adds MySQL, PostgreSQL, Redis and MinIO (installing what is missing with brew),
  asks each one a question, and removes what it added. An instance of those names that already
  exists is skipped and left alone; `YARD_E2E_MYSQL` and `YARD_E2E_PG` pick other lines.
- `e2e-m4c.sh` installs Node 16.14.0 and 22 with fnm, runs them through the shims (a native
  module build included), and removes only what it installed.
- `e2e-m4d.sh` checks emailulator against the agent already installed (it never installs,
  starts or stops it): `yard doctor`, the external port entries, `mail.yard:8080` and a
  project's `MAIL_PORT`.
- `e2e-m4e.sh` lets scratch Redis, MySQL 8.0 and PostgreSQL 17 instances fall asleep, times
  each one's cold start, wakes them from a page and from `php`, and keeps them awake with held
  connections. Like `e2e-m4b.sh`, it skips an instance that already exists and takes other lines
  from `YARD_E2E_MYSQL` and `YARD_E2E_PG`.
- `e2e-m5.sh` checks a quick tunnel with no Cloudflare account (it needs the network and brew's
  `cloudflared`): PHP behind the `trycloudflare.com` URL sees HTTPS, the public host and the
  visitor's address, and `yard untunnel` leaves nothing behind.
- `e2e-db.sh` creates, imports and dumps scratch databases through `yard mysql` and
  `yard postgres` on the real instances (each engine's only one, else `mysql-8.4` and
  `postgres-17`; `YARD_DB_MYSQL` and `YARD_DB_PG` name others), and checks that `yard db` is
  gone and names what replaced it.
- `e2e-engines.sh` adds the carried Valkey, Memcached, Meilisearch and Typesense recipes
  (installing what is missing, Typesense's checksummed download included), asks each a question,
  checks the instance secrets and `meilisearch.yard`, then adds a `path` and an `npm` recipe of its
  own from `~/.yard/engines`, and removes everything it added. It skips Valkey where brew's `redis`
  is linked, since brew will not install the two side by side.
- `e2e-composer.sh` checks Composer per project and the explicit defaults on PHP 7.1 and 8.4 (both
  must be installed): Composer 2.7.7, which a published advisory covers, is refused; installing the
  current 2.x writes it as yard.toml's default, which an 8.4 project then runs; a project isolated to 7.1 gets
  2.2 from `yard runtime install composer` and yardd pins it there; `composer install` works in
  both; a `[runtimes] composer` pin moves a project; a committed `.yard` on 7.1 with no pin is
  refused with the line to add; `self-update` is refused; and `yard runtime uninstall` refuses the
  default and a version in use. It refuses to start while `~/.yard/installs/composer` holds any
  version or `yard.toml` has a Composer default, and removes what it installed.
- `e2e-php-builds.sh` checks PHP builds (runtimes spec §10): `yard php install 8.4-zts` installs
  brew's thread-safe 8.4, a site isolated to it serves `PHP_ZTS = 1` from its own pool; a build
  file `~/.yard/runtimes/php/8.4-e2e.toml` naming brew's own `php@8.4` as its prefix (nothing is
  compiled) is checked, installs nothing and serves a second site from `php-fpm-8.4-e2e`; `yard php
  list` names both kinds, doctor's `php-build:8.4-e2e` is ok, and uninstalling the path build is
  refused while a site runs it. It needs yardd built from this checkout and brew's `php@8.4`,
  refuses to start while `php@8.4-zts` is installed or `~/.yard/runtimes/php` holds a file, and
  removes what it added.
- `e2e-runtimes.sh` checks user runtime recipes (runtimes spec §5, §6): it writes `e2e-jq` (jq
  1.7.1's macOS arm64 binary, a pinned download) and `e2e-py` (Apple's `/usr/bin/python3` as a path
  version) into `~/.yard/runtimes`, checks yardd lists them and links their shims with no restart,
  installs both (the path one installs nothing), runs them through their shims from a pin file and a
  `.yard`, checks a missing version's hint, `yard runtimes check` on a bad hash, a broken recipe in
  `yard runtimes` and doctor while yardd keeps its last good version, that the default jq is not
  uninstalled, and that removing the recipes removes their links. It needs yardd built from this
  checkout, Apple's python3 and the network, refuses to start while either recipe, its install or
  link exists, and puts `yard.toml` and `sites.toml` back once the recipes are gone.

- `e2e-share.sh` checks `yard share` (sharing spec §10): it shares a scratch site, waits while the
  maintainer signs the new device in to his tailnet, curls its `https://….ts.net/` URL from this Mac
  (HTTPS on, a tailnet visitor address, the device's host, port 80 redirecting), checks no new TCP
  listener appeared outside loopback and 1.1.1.1 does not resolve the name, then unshares and checks
  the Keychain item and `~/.yard/tailnet/<site>` are gone. It needs yardd built from this checkout,
  this Mac on the tailnet through the Tailscale app, MagicDNS and HTTPS certificates on in the
  admin console, and the network; it refuses to start while any site is shared. A visit from a
  phone is the maintainer's own step. A yardd you rebuilt is a new program to the Keychain: its
  first read or write of a share's item opens a macOS dialog asking for your login password
  (answer it, then Always Allow), and until then `yard share` prints a note that it is waiting.

The scripts that add or use instances check that the listeners on 3306, 5432 and 6379 (DBngin,
Postgres.app) come out unchanged, leaving out a port Yard's own instance holds: it sleeps and wakes
on its own, and where `yard service port` moved instances onto those ports, they are Yard's.

`YARD=<path to yard>` points a script at another build, such as an installed release
(`/Applications/Yard.app/Contents/Helpers/yard`). Yard.app's checklists are
`app/scripts/checklist.sh`, `checklist-installs.sh` and `checklist-real.sh`; AGENTS.md says what
each needs.

## A scratch daemon

`cargo run -p yard-daemon --bin yardd -- --root /tmp/yard-dev` runs a daemon on a scratch data
root, logging to stderr, and `cargo run -p yard-cli -- --root /tmp/yard-dev sites` talks to it.
Pin its nginx and dnsmasq away from the real ones in its `ports.toml`. It leaves `/etc/resolver`
and ports 80/443 alone. `open app/target/Yard.app --args --root /tmp/yard-dev` runs the app
against it.

## Releasing

`scripts/release.sh X.Y.Z` builds, signs with the keychain's Developer ID, notarizes, and
publishes: it tags the release, uploads the app to GitHub Releases, updates the cask in
`webteractive/homebrew-tap`, and installs the published release on the Mac it runs on.
`--no-publish` stops before publishing, and `--adhoc` builds an ad hoc signed copy for a Mac
without the certificate. A run that fails before it pushes takes back its tag, commit and version
bump. The bundle carries `THIRD-PARTY-NOTICES.txt`, which `scripts/notices.sh` writes from the
crates, Rust and Go standard libraries and Go modules the shipped programs link. `scripts/test-install.sh`, `test-scrub-check.sh`,
`test-release-undo.sh` and `test-notices.sh` check the installer, the name scrub, that undo and
the notices without building or publishing anything. AGENTS.md has the details.
