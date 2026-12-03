---
paths:
  - "crates/yard-proto/**"
  - "crates/yard-daemon/src/rpc/**"
  - "crates/yard-cli/src/client.rs"
triggers:
  - adding or changing a daemon API method, event or error code
---

# Daemon protocol

- JSON-RPC 2.0, one JSON object per line (NDJSON), over `yardd.sock` (mode 0600). The
  helper uses the same framing on its own socket.
- The first request on a connection must be `hello { protocol, client }`. A major
  version mismatch is `PROTOCOL_MISMATCH` and the connection closes.
  `PROTOCOL_VERSION` lives in `yard-proto`. Bump the minor for additive changes and the
  major for anything breaking.
- Every Yard error is JSON-RPC code `-32000` with `data = { code, message, hint, data? }`.
  Codes are stable SCREAMING_SNAKE strings and are never renamed. A new failure mode
  gets a new code, and its `hint` is the exact command that fixes it.
- Types are defined once in `yard-proto` and used unchanged by the CLI's `--json`
  output. From M6 Yard.app uses them directly too (it is Rust, the maintainer 2026-11-06), so a field
  rename breaks an app from an older build; an app and a yardd from different builds still
  meet, which is why extendable enums carry fallbacks.
- An enum a newer daemon may extend in a minor version carries a `#[serde(other)]` variant
  the daemon never sends (`SettingSource::Other`, shown as `elsewhere`), so an older client
  still reads the answer instead of failing on an unknown variant. `#[serde(other)]` only
  catches a unit variant: an enum with data variants that may gain more with data
  (`ServiceState`) uses `#[serde(remote = "Self")]` and a hand-written `Deserialize` that reads
  an unknown `{"<variant>": …}` as `Other` too, and still fails a known variant that does not parse.
- The fallbacks (M6): `ErrorCode::Other` (`"OTHER"`), `Event::Unknown` (`{"type":"unknown"}`,
  whose `topic()` is `None`), and `Other` (`"other"`) on `UnitState`, `PortMode`, `PortStatus`,
  `HolderKind`, `CheckStatus`, `SiteSource`, `SiteKind`, `ProjectFileKind`, `IgnoredBecause` and
  `Profile`; the CLI prints any of them as `unknown`. `Topic` has none (a client sends it). A
  fallback is for reading answers, never the daemon's inputs: `ports.toml` and `ProfileParams`
  read `PortMode` and `Profile` through `yard_proto::strict`, which refuses an unknown name.
  `methods::ALL` lists every method name in file order; add a new one to it.
- The `node.*` methods (protocol 2.7, M4c): `node.list` (`NodeListParams`, `null` is the
  defaults), `node.install` and `node.uninstall` (jobs), `node.default`, `node.use` and
  `node.unuse`; `SiteInfo.node` is filled per request, not in reconcile's snapshot.
- Protocol 2.8 (M4e): `ServiceInfo.sleeping_since` (RFC 3339) marks a sleeping instance
  (`stopped` with it) and a waking one (`starting` with it), so an older client still sees a true
  state; `sleep_after_secs` and `sleep_after_source` give the effective setting, and
  `StatusInfo.sleeping` lists the sleeping instances. `ServiceState` has an `Other` fallback
  from 2.8, so a later state can be a variant, with or without data. `services.sleep.set { name, after }` takes a
  duration, `off` or `default`.
- Protocol 2.9 (M4d): `ServiceInfo.managed_by` (`{"kind":"yard"}` or `{"kind":"launch_agent",
  "label", "pid"}`, `yard` when absent) says who runs an instance; emailulator's web UI URL rides
  `console`. `Need::Manual { what, command }` is a need Yard cannot install (`installable()` is
  false): the confirm flow lists it and leaves it to the user. `ServiceAddParams.path` is the
  emailulator binary the CLI found on its PATH; `services.*` for the name `emailulator` are
  handled in `rpc/emailulator.rs` (add a job, the rest `SERVICE_EXTERNAL` while its agent is
  installed and `SERVICE_NOT_FOUND` without one, `remove` then forgetting `[emailulator]`, logs
  from the agent's log), and `env.print` adds an `emailulator` block. `Need` and `ServiceManager` are tagged by
  `kind`, and each has an `Other` fallback the daemon never sends: `#[serde(other)]` on an
  internally tagged enum reads an unknown kind with fields too. An `Other` need is not
  installable, and `ServiceManager::Other` shows as `-`.
- Protocol 2.11 (M6): topic `state` and event `reconciled { config_error }`, emitted once at the end
  of every `Reconciler::reconcile` after `last_error` is set (`config_error` is that error or `null`).
  A client of an older yardd leaves `state` out of `subscribe`, which would refuse it.
  `SERVICE_VERSION_UNSUPPORTED` carries `data.available`, the lines brew has (Yard.app's line
  picker); the M6 design promised it with 2.11 and yardd sent it only from 2026-11-06.
- Protocol 2.15 (explicit defaults, explicit-defaults spec §2.4–§2.5): `runtime.default` answers
  `RuntimeDefaultSet { unfit: [UnfitSite { site, hint }] }` (a 2.14 yardd answered `null`, which
  the CLI and `yard-client` read as an empty set) and takes only an exact version for a recipe
  runtime or Node (a prefix is `INVALID_ARGUMENT` listing the matches); `RuntimeSummary.default`
  is the version written in `yard.toml` or `null`, and `RuntimeList.default` the version or `""`
  (a string still, so a 2.14 CLI reads it; rule text before); `SiteInfo.php_source` (absent from an older yardd) says where a PHP site's version comes
  from. A committed `.yard` that needs its own Composer pin has a `SiteRuntime.error`
  (`RUNTIME_MISSING`, `data.needs_pin` the version, hint the line to add). `NodeList.default` stays
  a string, `""` while none is written.
- Protocol 2.18 (tailnet sharing, sharing spec §5): `shares.list` (`[ShareInfo]`), `shares.add`
  (`{site, name?}` → `ShareInfo`, a quick method so the sign-in link travels only in its answer and
  in `share_changed`, never in a job line), `shares.remove` (`{site, keep_device?}` → a job whose
  result is `ShareRemoved`), the `share_changed` event on the new topic `shares`, and
  `SITE_SHARED`, `SHARE_NOT_FOUND`, `TAILNET_MISSING`. `ShareInfo.login_url` is set only while
  `needs_login` and only for a `https://login.tailscale.com/` link; no file or log holds it. An
  older yardd refuses `shares` in `subscribe`, so a client leaves it out against one.
- Protocol 2.17 (user runtime recipes, runtimes spec §5.3, §13): the `runtimes_changed` event
  (topic `state`) follows `reconciled` when a recipe in `~/.yard/runtimes` was added, edited,
  broken or removed; `StatusInfo.runtime_errors` and `RuntimesList.errors` carry each recipe that
  did not load (`RUNTIME_RECIPE_INVALID`, `<file>:<line>: <why>`), a stale one's message ending
  `(the <key> runtime runs on its last good version)`; `RuntimeSummary.kind` (`php`, `node`,
  `recipe`) and `RuntimeSummary.listed` (the recipe's `[versions]`) are optional. yardd reads
  its runtimes from each reconcile's snapshot, never a set fixed at start.
- Protocol 2.16 (PHP builds, runtimes spec §10, §13): every method that names a PHP takes a
  build name (`8.4`, `8.4-zts`, `8.4-<label>`), which an older yardd refuses as an unsupported
  version. `PhpInfo.kind` (`brew`, `variant` or `path`; absent from an older yardd, which has
  plain builds only) and `PhpInfo.variants` (with `available`, a plain line's variant builds that
  are not installed; omitted when empty) are both optional, so a 2.15 client reads a 2.16 row.
- Protocol 2.14 (runtimes, runtimes spec §13): `runtimes.list` (`RuntimesList`: each
  `RuntimeSummary`, and the recipes that did not load) and `runtime.list|install|uninstall|default|use|unuse`,
  each with a `key`; for `php` and `node` they hand over to `php.*`, `sites.isolate` and `node.*`.
  `runtime.install` and `runtime.uninstall` are jobs (`runtime-install-N`, `runtime-uninstall-N`).
  `SiteInfo.runtimes` (absent from an older yardd: no row) carries each recipe runtime the site uses
  as a `SiteRuntime`, filled per request like `node`; `SettingSource::PinFile`. New codes:
  `RUNTIME_MISSING`, `RUNTIME_IN_USE`, `RUNTIME_RECIPE_INVALID`, `RUNTIME_UNKNOWN`. A Composer too new
  for a site's PHP is `INVALID_ARGUMENT` whose data names `version` and `needs_php`.
- Protocol 2.13 (service recipes, recipes spec §11): `engines.list` (`EnginesListResult`: each
  `EngineInfo`, and the recipes that failed with no last good version) and `engines.install { key }`
  (a job); event `engines_changed` (topic `state`); `ServiceInfo.engine_name` (empty from an older
  yardd: fall back to `engine_display`); `ConnectInfo.clients`; `StatusInfo.engine_errors` (the recipes that did not load); `DbTarget.engine` limits the instance
  choice to one engine (`yard mysql`). `EngineSourceKind` and `EngineOrigin` (tagged by `kind`) have
  `Other` fallbacks. New codes: `ENGINE_UNKNOWN`, `ENGINE_RECIPE_INVALID`, `ENGINE_NOT_INSTALLED`,
  `DOWNLOAD_HASH_MISMATCH`, `PATH_NOT_ALLOWED`, `FORMULA_CONFLICT` (brew refused an install over a
  linked formula that ships the same commands; the hint names it to `brew unlink`).
- Protocol 2.12 (`yard db`, db spec §11): `db.list`, `db.create`, `db.connect { wake }` and
  `db.command`, each taking `DbTarget` (`path`, `site`, `service`, flattened). `db.command` runs no
  tool: it picks and wakes the instance, checks the name and the passed-through flags, creates an
  import's database or refuses one with tables, and answers `DbCommand` (program, args, env,
  `env_remove`, `filter`), which the client runs, since yardd as a LaunchAgent cannot open the
  user's protected folders. `StreamFilter` is tagged by `kind` with an `Other` fallback. New codes:
  `DB_SERVICE_AMBIGUOUS`, `DB_NO_SERVICE`, `DB_UNSUPPORTED_ENGINE`, `DB_NOT_EMPTY`, `DB_FLAG_RESERVED`,
  `DB_DUMP_SWITCHES_DATABASE`, `DB_NO_HANDLER` and `DB_TOOL_FAILED` (the client's), `FILE_EXISTS`,
  `SERVICE_STOPPED`, `SERVICE_WAKE_TIMEOUT`.
- Protocol 2.10 (M5, tunnels): `job_finished` carries an optional `result` (a job's answer, sent
  only on success); `tunnels.list` returns every tunnel the last reconcile ran as `TunnelInfo`,
  sorted by site, and `tunnel_changed` (topic `tunnels`) goes out when a tunnel's state, url or
  last error changes. `tunnel::monitor` asks each running tunnel's metrics server `/ready` (and
  a quick one's `/quicktunnel` until it has a hostname) every `DaemonOptions.tunnel_poll` (2 s);
  losing the edge is `connecting`, never a restart. `tunnels.add` (a `tunnel-add` job) checks
  the site, provider, an existing tunnel and cloudflared before it starts, then waits up to
  `DaemonOptions.tunnel_ready_wait` (30 s) for the tunnel to be ready with a URL and sends its
  `TunnelInfo` as the result; a quick tunnel that does not connect is removed again
  (`TUNNEL_NOT_READY`, `data.tail`). `tunnels.remove` (`tunnel-remove`) answers
  `TunnelRemoved`. Quick tunnels live only in yardd's memory, end with it, and end when their
  site is unlinked or unproxied (P8). `tunnels.domains` lists `[tunnels.cloudflared] domains`
  with `logged_in`; `tunnels.domain_add` (a `tunnel-login` job) runs `cloudflared tunnel login`
  only when the domain has no certificate yet and records the domain only once it has one;
  `tunnels.domain_remove` forgets a domain and keeps its certificate. With a `host`, `tunnels.add`
  is a named tunnel (spec §8): it creates `yard-<site>` (or adopts `tunnel`), routes the host
  (`TUNNEL_DNS_EXISTS` without `overwrite_dns`), writes `[sites.<site>.tunnel]` and records the
  facts; a failure deletes a tunnel the job made and leaves a routed host in `dns_left`, and a
  tunnel that is not ready in time keeps its config. `tunnels.remove` of one deletes it only
  when Yard made it and `keep_tunnel` is not set (and also acts on a site with only a facts entry,
  retrying a delete that failed), and `sites.unlink`/`unproxy` refuse a site
  with a named tunnel (`SITE_TUNNELLED`). `env.print` for a site ends with an `instance: "tunnel"`
  block, `APP_URL=<url>`, while the site's tunnel has a URL. `TunnelProvider`, `TunnelKind` and
  `TunnelState` each have an `Other` fallback the daemon never sends.
- `run/wake.sock` (M4e) is not JSON-RPC and has no `yard-proto` types: minimal HTTP/1.1, one
  route (`GET /wake/<site>?wait=<s>`, capped at 30), for nginx's `auth_request` and the shims.
  It answers `204`, except `403` with one line per instance (`redis: port 6380 is held by …`)
  when an instance the site needs failed because another program holds its port: nginx then
  serves a 503 and the shims exit 1 without running PHP (M4e spec §5.1). Every ask is refused
  until the port is free, and the next one then restarts the instance. At most
  `wake::WAKE_SLOTS` (64) asks wait at once; the rest are answered straight away. It never
  adds, changes or removes anything; keep it that narrow.
- Adding a method touches, in one change: the `yard-proto` const and params, the daemon
  handler, the CLI command, the CLI tests' `MockDaemon`, and the method list in spec §6.2.
- Mutations go through `TomlFile` and then `reconcile`. Handlers never write generated
  files directly.
- A method that gained params after clients shipped accepts `null` (what a client with none sends) as
  the defaults: `doctor` reads `DoctorParams { client_env }`, empty for `null`, `{}` or an older CLI.
