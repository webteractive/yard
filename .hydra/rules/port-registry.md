---
paths:
  - "crates/yard-core/src/ports/**"
  - "crates/yard-daemon/src/probe.rs"
  - "crates/yard-daemon/src/holder.rs"
  - "crates/yard-daemon/src/portscan.rs"
triggers:
  - a unit needs a TCP or UDP port
  - adding a service or proxy that listens on or targets a port
---

# Port registry

- No unit binds a port the registry has not granted (`ports.toml`, spec §7). A new
  listener means a new registry entry with a mode. A proxy target is an `external`
  entry `proxy:<name>`.
- Checks happen at three points: allocation (`Registry::parse` rejects two non-external
  entries on one port as `CONFIG_INVALID` at the later line), pre-start
  (a bind probe of every port in `UnitSpec.ports`, which on the first held one goes straight
  to `Failed` with that port's holder and does not back off, since retrying cannot free a
  foreign port), and runtime (health probes plus
  a 30 s scan of idle registered ports that emits `port.conflict`).
- Probe without `SO_REUSEADDR` first (use `socket2`; std sets it on unix and hides wildcard
  listeners). If that bind is refused, the port still counts as free when a reuse bind
  succeeds and nothing answers on connect: that is TIME_WAIT, which nginx can bind.
  Probe both `127.0.0.1` and `::1`, and UDP as well for dnsmasq.
- A user cannot bind loopback below 1024 (`PermissionDenied`), so for 80 and 443 the
  probe is a connect: free when nothing answers on either address. In the privileged
  profile the nginx unit has no probe port; the helper's `ports.bind` is the pre-start
  check, and its `PORT_IN_USE` takes the same no-backoff path to `Failed` with the
  holder and a `port.conflict` event. A missing or M1-era helper fails nginx without
  retrying, and `ports.profile privileged` refuses up front unless the helper answers
  and hands over both sockets. A unit entering `Failed` releases its privileged ports.
  `nginx -t` binds too, so in the privileged profile every test (reconcile, `units.restart`,
  an override edit) inherits the same sockets; sockets yardd cannot have skip the test, and
  the nginx unit reports why. The fake nginx's `-t` refuses the ports in
  `<brew prefix>/fake-root-ports` without inherited sockets, as real nginx does as the user.
- Before the first nginx start, `NginxCommand::stop_orphan` stops the master in
  `run/nginx.pid` if it is brew's nginx and launchd is its parent (a yardd that was
  killed left it running); it would otherwise hold the port the new nginx needs.
- Service units (`UnitSpec.pid_file`) are found after a killed yardd the same way, by
  `orphans::stop(pid_file, program, grace, signal).await` (async, so it never blocks a runtime
  thread): the process in `run/<instance>.pid` is stopped when it is the unit's own binary
  (`proc_pidpath`, canonicalized) and launchd is its parent, with the unit's own stop signal (an
  orphaned postgres gets SIGINT, its fast shutdown) and SIGKILL after `grace`. Anything else is left
  running, and a stale file is removed. yardd runs it for every instance in `services.toml` at
  startup, before the first reconcile (`services::stop_orphans`, 30 s grace). A unit with two ports registers both
  (`minio`, `minio-console`), and `reconcile::port_owner` maps each to its unit.
- A tunnel (M5) takes two `auto` entries from the range, settled after sites resolve
  (`tunnel::settle_ports`): `nginx-tunnel-<site>`, nginx's loopback listener the tunnel
  connects to (`port_owner` maps it to `nginx`), and `tunnel-<site>`, cloudflared's metrics
  port and the unit's health check. Both go when the tunnel does, or when it cannot run
  (cloudflared missing, a named tunnel with no facts or no credentials file).
- A share (sharing spec §6) takes two `auto` entries, settled after the tunnels'
  (`share::settle_ports`): `nginx-share-<site>` (TCP), nginx's loopback listener with
  `proxy_protocol` that `yard-tailnet` connects to (`port_owner` maps it to `nginx`), and
  `share-<site>` (UDP, `proto_for` says so), the device's WireGuard port, the one socket a share
  binds on every interface. Its health check is its control socket, not a port. A share kept with
  `--keep-device` keeps both entries; they go when the share does. A share's entries and a
  tunnel's never touch each other.
- Every `PORT_IN_USE` names the holder with `holder::label` (`nginx-arm (pid 4534, Herd)`);
  a refused profile switch also lists them in `data.holders`.
- `portscan::infos` is the one place a registered port gets a status and a holder;
  `ports.list`, `ports.check` and `doctor` all call it, so they always agree.
- Holders come from `/usr/sbin/lsof` plus `proc_pidpath`, not the `libproc` crate (its
  bindgen build needs libclang and adds BSD-3/ISC licenses).
- A unit's own running port counts as free for that unit. A busy port whose unit is
  `Starting` or `Running` (`portscan::own_units`, used by `ports.list`, `doctor` and the
  scan) has status `yard`: lsof does see nginx (it runs as the user and holds the
  listening sockets), but only as a plain `nginx` process, so whether it is Yard's
  comes from the unit, not the holder.
- Socket tests take `crate::PORT_TESTS`: macOS hands out ephemeral ports in sequence,
  so parallel tests otherwise land on each other's ports.
- Holder classification (`ports::holder::classify`) is pure and tested: Herd, DBngin
  (`/Users/Shared/DBngin/` or a `/DBngin.app/` path), Postgres.app (`/Postgres.app/`),
  brew services, Docker, Yard, or unknown. Herd is checked first, and the two new kinds
  before brew services, so a conflict reads `mysqld (pid 77034, DBngin)`. When the holder is not visible, say "unknown (not
  visible to this user)", never guess.
- `set_profile` checks every port of the new profile before changing anything, and
  reports all conflicts at once.
- emailulator's ports are `external` entries that follow its LaunchAgent (M4d): reconcile
  `ensure`s `emailulator-smtp` and `emailulator-http` on the ports `service status --json`
  reports while the agent is installed and loaded, moves them when it moves (the 30 s scan asks
  `Reconciler::emailulator_moved` and reconciles), and removes them when no agent serves. Yard
  never binds or allocates them, and never starts what listens on them.
- A service port is allocated once, at `services.add`, and recorded `pinned`:
  `Registry::allocate_from(unit, usual, reserved, is_free)` takes the first port at or above
  the engine's usual one that no other entry holds, that is not reserved and that `is_free`;
  `allocate_exact` is `--port` (`PORT_IN_USE` if registered elsewhere or busy). Never use
  `preferred` for a service: `ensure` moves it back to its preferred port, which would change
  `DB_PORT` under a project's `.env`. Reconcile only re-reads pinned entries (an entry the user
  edited keeps its mode); one `ports.toml` lost is pinned again the same way
  (`Reconciler::settle_service_ports`, around `reserved_ports`), and an instance whose port cannot
  be had is a reconcile warning with no unit, kept in `Snapshot.left_out` with the error, so
  `services.list` shows it failed with that reason and `services.start` refuses with it. `DaemonOptions.usual_ports` (keys `mysql`, `postgres`,
  `redis`, `minio`, `minio-console`) replaces the engine's usual ports and `app_dirs` where DBngin
  and Postgres.app are looked for; tests set the first from `free_port()` and the second to a
  directory with neither, so no test binds 3306, 5432, 6379, 9000 or 9001. `services::reserved(app_dirs,
  usual_ports)` is the one place the reservation is computed (reconcile and the add job both call it):
  with `usual_ports` set, each reserved real port is replaced by that engine's override, so a test
  that fakes `DBngin.app` reserves the test's own usual port, not 3306.
- `services.add` takes its ports in the job (`services::Add::allocate`, one `TomlFile::edit` of
  `ports.toml`, in `spawn_blocking` since it probes and runs lsof): `--port` is the first entry's
  (MinIO's API) and goes through `allocate_exact`; a refusal is rewritten by `refuse_port` to name the
  holder (`port N is held by mysqld (pid …, DBngin)`) and to hint at a different `--port`, since the
  registry's own hint (`yard ports set`, `auto_fallback`) is about something else. A failed or
  cancelled add removes the entries it wrote; `services.remove` removes them with the instance.
- `services.port` (`services::move_port`) moves an instance's first port only (MinIO's API port; the
  console is `yard ports set minio-console`), with `allocate_exact` under one `TomlFile::edit` of
  `ports.toml`, in `spawn_blocking`. Its own current port is not a move (its process holds it, so the
  probe would refuse), and a refusal goes through the same `refuse_port` as `--port` with a hint at
  another `yard service port <i> <port>`. Reconcile then restarts the instance on the new port; a
  stopped one stays stopped.
- While DBngin.app is installed, 3306, 5432 and 6379 are reserved, and while Postgres.app is
  installed, 5432 (`services::reserved::reserved_ports`, which looks for the app bundle in
  `/Applications` and `~/Applications` and reads none of their files). A probe only sees live
  listeners, so without the reservation a stopped DBngin's port would be pinned and DBngin
  could no longer start. `--port` overrides a reservation.
- A sleeping service instance (M4e) keeps its `pinned` ports: nothing listens on them while it
  sleeps, and no other unit may take them. The runtime scan still watches them, so a program
  that binds one meanwhile is a `port_conflict`, and the next wake fails with `PORT_IN_USE`.
  That wake's ask is refused (`403` on `wake.sock`, a 503 page, a shim that exits 1), since
  the program holding the port could pose as the database (M4e spec §5.1). The site stays in
  `run/sleeping` (the `Sleeper`'s `refused` flag), so every later ask is refused too, and the
  first ask after the port is free again restarts the instance (`restart_and_wait`).
