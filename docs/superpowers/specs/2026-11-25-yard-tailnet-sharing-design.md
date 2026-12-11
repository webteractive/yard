# Sharing a site on the tailnet (`yard share`)

Status: approved by the maintainer on 2026-12-03.

## 1. Intent

The maintainer wants to open a local Yard site from his other devices (phone, laptop) over
Tailscale, which every one of his machines is already on. The trigger was a non-PHP dev server
(an Astro site) that had to be rebound to the Tailscale address by hand: `localhost` stopped
working, the dev server rejected the unknown Host header, and plain http broke passkey login and
Secure cookies. Yard should make this one command, per site, with real https, and leave the site
working on this Mac exactly as before.

A share is private: only devices on the maintainer's tailnet can reach it. That is why it is its
own command, `yard share`, and not a kind of `yard tunnel`, which means public (§5).

## 2. Goals, non-goals, anti-goals

Goals:

- One command shares a linked site (PHP or `yard proxy`) on the tailnet at its own name,
  `https://<name>.<tailnet>.ts.net` (`awesome-squid-k7m2q9.<tailnet>.ts.net`, §5.2), with a
  certificate browsers trust, so passkeys, Secure cookies and other secure-context APIs work on
  the visiting device.
- Sharing is per site, survives a yardd restart, and is turned off with one command.
- A site can be shared and tunnelled at once; the two never affect each other.
- The site keeps answering at `<site>.yard` on this Mac; nothing it binds or serves changes.
- It does not need the Tailscale app or daemon on this Mac, and never touches them.

Non-goals:

- Public sharing. That stays `yard tunnel` (cloudflared). Tailscale Funnel is never turned on.
- Restricting visitors beyond the tailnet's own access rules (maintainer, 2026-11-25: "Anyone
  your tailnet's access rules allow"). Yard does not check who a visitor is.
- Linux, Windows, Intel Macs (Yard's v1 scope).
- Sharing a port that is not a Yard site. A bare dev server is shared by `yard proxy`-ing it
  first.

Anti-goals (a failure even if it works):

- Any TCP listener on this Mac's own network interfaces. The LAN must not reach a shared
  site. Each device's WireGuard UDP socket is the one exception (§6): tsnet binds it on every
  interface to make direct connections, as the Tailscale app does, and it answers only
  authenticated WireGuard.
- A share reachable from the internet. The name is public (below); the site never is: public
  DNS does not resolve a tailnet name, its address is a tailnet `100.x` one, and Funnel stays off.
- A device's node state (its private key) in a plain file, anywhere a VM or another account
  mounting the home folder could read it. Whoever holds it is that device.
- A sign-in link in a log file. The link enrolls the device into whichever account opens it.
- A Go runtime inside yardd, where a crash or a signal problem would take every site down.
- A site's or project's name in a public log by default. Every ts.net certificate is published
  in the Certificate Transparency logs, which anyone can search (crt.sh), and entries are never
  removed; site names are often client projects. Only a prefix the user chooses with `--name`
  may say what the site is.
- A private share and a public tunnel that read alike. The CLI, the app and doctor never call
  one by the other's words (§5.1).

## 3. Decisions (maintainer, 2026-11-25)

- **Approach: Tailscale embedded, through Yard's own Rust binding** over Tailscale's Go library
  (`tailscale.com/tsnet`), not the `tailscale serve` CLI and not a third-party crate. The
  maintainer chose this over `tailscale serve` (least code, but a port per site and state
  written into the user's Tailscale config) after seeing the trade-offs; Tailscale's own Rust
  implementation (`tailscale-rs`) is an unaudited preview without direct connections as of
  2026-11, so it is not used now. The binding is ours to maintain.
- **Its own command, `yard share`, not a tunnel provider** ("Let's do share"). A tunnel is for
  public consumption; a share is private.
- **A device per site.** Each shared site joins the tailnet as its own device, so it gets its
  own ts.net name and certificate. The cost, a sign-in the first time each site is shared and a
  device per site in the admin console, was accepted.
- **Device names: a friendly random name by default** ("a nice name with the random like
  awesome-squid-<hash>"), so the public certificate log says nothing about the site. `--name`
  replaces only the words: the device is `<name>-<hash>`. §5.2.
- **Visitors: anyone the tailnet's access rules allow.** This includes other users on the
  tailnet, shared-in devices, and anything else on the maintainer's Macs that is on the tailnet
  (another account, a VM). `yard share --help` and the README say so.

## 4. Approaches considered

1. **`tailscale serve` per site.** A port per site on the Mac's one ts.net name, pointing at
   the site's loopback listener. Least code, no new language. Rejected: no name per site, it
   needs the Tailscale app running and logged in, and it writes into the user's Tailscale config,
   which Yard must clean up without clobbering the user's own entries.
2. **nginx listening on the Mac's Tailscale address,** with a certificate from `tailscale cert`.
   Rejected: nginx cannot start while that address is gone, so Tailscale stopping could take
   every site down; and still one name for the Mac.
3. **Tailscale embedded (chosen).** Yard runs its own tailnet devices. Name per site, no
   dependency on the Tailscale app, nothing written into its config, nothing on the Mac's
   interfaces. Costs: Go in the build, our own binding to maintain, a sign-in flow.

Within 3, where it sits in Yard:

- **A tunnel provider** (the tunnels spec §7.1 planned Tailscale as one). Least new surface: the
  listener, config, RPC, CLI and app screen exist. Rejected by the maintainer: `yard tunnel`
  means public, mixing a private share into it invites the one mistake that matters (thinking a
  public URL is private, or the reverse), and a site could not be on both at once.
- **Its own command (chosen).** New CLI, RPC and app surface; the internals (a per-site loopback
  listener in nginx, a supervised unit, a state file) are reused as patterns, not shared code
  paths that would tie the two together.

## 5. The command and its config

```
yard share blog                   # shares blog on the tailnet as awesome-squid-k7m2q9
yard share blog --name blog       # shares it as blog-k7m2q9 (§5.2)
yard share                        # in a linked project: shares that site
yard unshare blog                 # stops it, signs the device out, forgets its name
yard unshare blog --keep-device   # stops it, keeps the device signed in and its name
yard shares                       # lists every share: site, URL, state, key expiry
```

```toml
# sites.toml
[sites.blog.share]
device = "awesome-squid-k7m2q9"   # written by Yard at the first share
```

- A site has at most one share. A share and a tunnel live in separate tables (`[sites.<site>.share]`, `[sites.<site>.tunnel]`), units, listeners, port
  entries and state files, and removing one never touches the other.
- `yard share` on a site already shared prints its URL and state and changes nothing (exit 0);
  with a different `--name` it is refused (§5.2).
- `yard shares --json` and `yard share --json` follow the CLI output rule (data for agents,
  prose for humans); the URL is the DNS name Tailscale actually gave the device. When that name
  is taken (another Mac shares a device called `blog-k7m2q9`, practically never for a generated
  one), Tailscale names it `blog-k7m2q9-1`, and Yard shows that.
- `yard unlink` refuses a shared site with `SITE_SHARED`, naming `yard unshare`, as it refuses a
  tunnelled one with `SITE_TUNNELLED` **(Claude's call)**.
- RPC: `shares.list`, `shares.add`, `shares.remove`, and an event `ShareChanged` on a new topic
  `Shares`, mirroring the tunnel methods; protocol minor bump. `yard info` and the site detail
  show the share's URL beside the tunnel's.

### 5.1 Words: share is private, tunnel is public

Today's tunnel surface already says "share": the CLI prints "Share {site} at:", and Yard.app's
Tunnels screen has a Share… button and a "Share a site" sheet. Those move to tunnel words
(Tunnel…, "Put a site on the internet", "Tunnel {site} at:") in the same change, so "share"
only ever means private **(Claude's call)**. Every share's output says where it is reachable
("on your tailnet only"); every tunnel's says "public".

Yard.app gets a Shares section of its own, beside Tunnels: Share… (site, optional name), each
share's URL with Copy URL and Open, a Sign in… button while one needs login, and Unshare.

### 5.2 Device names

- **Shape:** always `<prefix>-<6 characters>`. By default the prefix is `<adjective>-<animal>`,
  so `awesome-squid-k7m2q9`; `--name blog` makes it `blog-k7m2q9`. The words come from two
  lists Yard carries (a few hundred each, plain and inoffensive in any pairing), the characters
  from `a-z` and `2-9` without the ones that read alike (`l`, `o`, `0`, `1`), all drawn from the
  OS's random source. Nothing in it comes from the site, its path or the project unless
  `--name` puts it there. The name is for telling devices apart and for keeping the site's name
  out of the public log; it is not a secret and grants nothing, since the tailnet's access rules
  decide who connects.
- **Kept:** yardd writes the whole name as `device` in the site's `[sites.<site>.share]` table at
  the first share and reuses it on every start, so bookmarks, cookies and passkeys, which are
  bound to the exact host, keep working. `yard unshare` removes the table and signs the device
  out, so the next share gets a new name and logins made on the old one are gone with it;
  `--keep-device` keeps the device, the table and the name, marked stopped.
- **`--name <prefix>`** replaces the two words, never the 6 characters: lowercase `a-z`, `0-9`
  and `-`, 1 to 56 characters (so the whole name fits DNS's 63), not starting or ending with
  `-`; anything else is refused as a usage error. It applies when the name is made, at the
  first share; on a site that already has a `device` (running or kept), a different `--name` is
  refused, naming `yard unshare` to start over. The first share with `--name` says once that the
  prefix will be published in the public certificate logs. A hand edit of `device` is checked
  as a DNS label (1 to 63 characters) and used as written; changing it while the share runs is
  refused.
- **Telling them apart:** the admin console lists devices by these names; `yard shares`, the
  app's Shares section and doctor name the site beside each one.

## 6. How it runs

```
phone ──WireGuard──▶ yard-tailnet (share-blog unit)             this Mac
                     │ Go: tsnet node "awesome-squid-k7m2q9", ListenTLS :443
                     │ Rust: accept, PROXY v1 header, splice
                     ▼
                     nginx 127.0.0.1:<share port> (proxy_protocol) ──▶ blog
```

- **`yard-tailnet`, one process per shared site,** run by yardd as the unit `share-<site>`. A
  process per site keeps the binding single-node (simpler) and isolates a failure to one site.
  Its arguments name the site, the device name, the origin port and a control socket.
- **Its own nginx listener.** Each share gets a loopback listener of its own, like a tunnel's
  but separate from it: one site, any Host, plain http on `127.0.0.1`, with
  `listen 127.0.0.1:<port> proxy_protocol;` and `real_ip_header proxy_protocol;`, so PHP and a
  proxied app see the visitor's tailnet address, `HTTPS=on` and the device's Host. Its port is
  an `auto` entry `nginx-share-<site>`. Whether the renderer generalizes the tunnel's listener
  block or adds a sibling is the builder's call; a tunnel's listener must render exactly as
  today.
- **The binding is thin; the logic is Rust.** The Go side (a C archive, `-buildmode=c-archive`)
  only wraps tsnet: start a node from a state blob, report status (backend state, login URL,
  DNS name, key expiry) and persist changes through callbacks, `ListenTLS` on 443, accept a
  connection and hand Rust a file descriptor (one end of a socketpair it splices to the tsnet
  connection), log out, stop. Rust does the rest: the accept loop, a PROXY protocol v1 header
  carrying the visitor's tailnet address, the byte splice to nginx, the control socket.
- **TLS ends in the device,** with the ts.net certificate tsnet obtains (through a DNS
  challenge Tailscale answers, so nothing has to be reachable to get it). The hop to nginx is
  plain http on loopback.
- **The WireGuard socket.** tsnet's magicsock binds UDP on every interface (not removable by a
  build tag); it carries only authenticated WireGuard. Each device gets a fixed UDP port from the
  port registry (an `auto` entry `share-<site>`), so the port stays the same across restarts and
  the macOS firewall, when on, asks once per binary rather than per start **(Claude's call)**.
- **Reserved names.** `share-` joins the reserved prefixes for recipe keys
  (`services/engines/key.rs`), so no service instance can take a share's unit or port entry.
- **tsnet's state directory** is `~/.yard/tailnet/<site>/`, mode 0700. tsnet always writes
  there, and it keeps the ts.net certificate and its key there as files (its ACME cert store,
  which a custom state store does not replace). Keeping them lets restarts reuse the certificate:
  a throwaway directory would request a new one each start and run into Let's Encrypt's weekly
  limits. The node key itself stays in the Keychain, never in this directory **(Claude's call)**.
- **Port 80 on the device** answers every request with a redirect to the https URL
  **(builder's call)**.
- **Node state lives in the login Keychain,** one item per site (service
  `dev.more.yard.tailnet`, account the site name). Only yardd touches it, through the Keychain
  API (Security.framework, the `security-framework` crate): yardd passes the blob to
  `yard-tailnet` over its control socket at start and writes back each persist callback
  `yard-tailnet` reports. The item trusts yardd's code signature, so another process of this user
  reading it gets a prompt, a signed release keeps access across updates, and an ad hoc dev build
  asks once per site after each rebuild (the read waits for the answer). Tests never touch a
  Keychain: a `DaemonOptions.security` other than `/usr/bin/security` (the tests' fake, or
  `YARD_SECURITY`) is run as a program instead. Until 2026-12-03 yardd wrote the item through
  `/usr/bin/security -i`; the first real run found that tool has no `quit` and reads lines of
  about 4 KB, less than a signed-in node's encoded state, so the maintainer chose the API, prompts
  on dev builds included **(maintainer, 2026-12-03)**. Each Keychain call runs on its own thread
  and yardd waits 10 s for it; one still out (a dialog nobody answered) is left running, not asked
  twice, and the share's `last_error` says yardd waits for Keychain access until it returns. The
  monitor records a share's status before it saves the node state, so a save that fails or waits
  never hides the sign-in link, and `yard share` prints such an error once as a note.
- **Hardening the Go side must keep:**
  - build tags `ts_omit_peerapiserver` (otherwise tsnet opens a listener on every interface) and
    `ts_omit_logtail`, and `TS_NO_LOGS_NO_SUPPORT=1` in the process environment, so nothing
    is uploaded and no log buffer holds a sign-in link;
  - Funnel never enabled: no code path calls it;
  - the hostname set again after a logout, which clears it;
  - tsnet's own log lines go to the unit's log only after the login URL is redacted.
- **Status.** `yard-tailnet` answers a control socket in `run/` (user-only) with its state:
  `starting`, `needs_login` with the login URL, `needs_approval`, `running` with the DNS name and
  key expiry, or `failed` with a reason. yardd keeps it in `state/shares.json` (without the
  login URL) and publishes `ShareChanged`. yardd asks each share in a task of its own and
  publishes each answer when it comes, so one share slow to answer (an `init` may take 15 s)
  holds up no other; a share still being asked is not asked again.
- **Turning it off.** `yard unshare` stops the unit and, unless `--keep-device`, logs the device
  out and deletes its Keychain item and its state directory, so no orphan device stays behind;
  whether a logged-out device leaves the admin console by itself must be checked, and if not,
  the output says where to remove it. When the logout cannot reach Tailscale, unshare still goes
  ahead, deletes the item and the directory, and says the device is left in the admin console
  **(Claude's call)**. `--keep-device` keeps both, so sharing the site again needs no sign-in.
- **Sleeping services** wake through the share's listener as they do through any site listener.

## 7. Sign-in, in the CLI and the app

- `yard share blog` starts the unit and waits. On `needs_login` it prints the link and opens it
  in the browser (the CLI runs `open`, as it does for other links); on `needs_approval` it says
  the device waits for approval in the admin console; on `running` it prints the URL. It waits
  up to 10 minutes for a sign-in, then leaves the share in `needs_login` and says how to finish
  later (`yard shares` shows the link again) **(builder's call on the wait)**. On `failed` it
  exits 1 with the reason and says the share keeps trying (`yard-tailnet` retries a failed
  listen and the supervisor restarts a failed unit), that `yard shares` shows when it runs, and
  that `yard unshare <site>` stops it.
- The login URL travels only over yardd's socket to the local user. It is never logged and never
  written to `state/shares.json`.
- Yard.app's Shares section shows a Sign in… button while a share needs login.

## 8. Doctor

Per share (`share:<site>`): `needs_login` and `needs_approval` warn with what to do; a node key
expiring within 14 days warns with how to renew (sign in again), and one already past its expiry
says it expired on that date; a DNS name other than the
device name asked for is info, naming the real one. A missing `yard-tailnet` binary fails.

## 9. Build, supply chain, release

- **Layout:** a new crate `crates/yard-tailnet` with the Go module in `crates/yard-tailnet/go/`
  (`go.mod`, `go.sum` committed, pinned `tailscale.com` version), a `build.rs` that runs
  `go build -buildmode=c-archive -trimpath -mod=readonly -tags ts_omit_peerapiserver,ts_omit_logtail`
  and links it, the Rust binding module, and the `yard-tailnet` binary.
- **Go becomes a build dependency** of the workspace: `cargo build`/`test --workspace` need
  brew's `go` (1.27 or later). `build.rs` fails with a message naming `brew install go` when it is
  missing. AGENTS.md's Setting up a Mac, DEVELOPMENT.md and CI gain Go.
- **Supply chain:** `go mod verify` runs in CI; the Go dependency tree is reviewed on every
  `tailscale.com` bump like a `Cargo.lock` change (the rust-dependencies rule's vetting applies);
  `govulncheck` belongs in the release check once installed (installing it needs the maintainer's
  approval). The Rust side's new crates, if any, go through `cargo deny`.
- **Release:** `yard-tailnet` ships in `Contents/Helpers/` with the other helpers, signed and
  notarized by `release.sh`. Apple Silicon only. Tailscale's code is BSD-3-Clause, so the release
  carries its notice: `scripts/notices.sh` writes `Contents/Resources/THIRD-PARTY-NOTICES.txt`
  with the license text of every crate and Go module the shipped programs link, Rust's and Go's
  standard libraries included (added 2026-12-08, after 0.1.12 shipped without one).

## 10. Testing

- Rust unit tests: the name generator and `--name` validation, the PROXY v1 header, the splice,
  the state mapping, the control socket, the Keychain store behind its trait, and the share
  listener's nginx block (and the tunnel's, unchanged).
- Daemon tests: a fake `yard-tailnet` (a mode of `yard-fake-unit`, like the fake cloudflared)
  that walks through `needs_login`, `running` and `failed`, so share, list, unshare, restart,
  unlink's refusal, a site both shared and tunnelled, and doctor are tested with no network and
  no Go runtime.
- Go tests for the binding's C API where they can run offline.
- `checklist-installs.sh` gains the Shares section against the fake unit.
- A real-machine script, `scripts/e2e-share.sh`, run only with the maintainer's approval: shares
  a scratch site, waits for the maintainer to sign in, curls the https URL from this Mac (which
  needs this Mac on the tailnet through the Tailscale app) and checks the page, `HTTPS=on`, the
  visitor address and that no new TCP listener is on the Mac's interfaces (`lsof`), checks the
  name does not resolve through public DNS (1.1.1.1), then unshares and checks the device and
  the Keychain item are gone. A check from another device is the maintainer's manual step.

## 11. Calls Claude made (for the maintainer to check)

- **"Share" words leave the tunnel surface** (§5.1), so the CLI and app never call a public
  tunnel a share.
- **`yard unshare` signs the device out by default** and forgets its name; `--keep-device` keeps
  it, so devices are not left behind by accident.
- **`yard unlink` refuses a shared site** (`SITE_SHARED`), as it does a tunnelled one.
- **A process per shared site,** not one process for all of them.
- **PROXY protocol to nginx,** so Yard never parses HTTP in the device; the cost is no
  identity headers for the app, which "anyone the access rules allow" does not need.
- **Go stays thin.** Only tsnet calls are Go; accepting, forwarding, state and storage are Rust.
- **The generated name's shape:** two carried word lists plus 6 characters (about 30 bits),
  stored whole as `device` until `yard unshare`. `--name` warns once that its prefix will be
  public. A hand-edited `device` is used as written, hash or not.
- **Certificate files on disk** in `~/.yard/tailnet/<site>/` (0700); the node key in the
  Keychain, touched only by yardd through the Keychain API (§6).
- **An unreachable Tailscale does not block `yard unshare`**; it says the device is left behind.
- **The tunnels spec is left as it was,** apart from a note in its §7.1 that private sharing
  is `yard share`, here. The Tailscale Funnel provider it plans is public, so it stays a possible
  tunnel provider; this design does not build it.

## 12. Left to the builder

The two word lists, the control socket's protocol, the share listener's rendering (generalized
or a sibling block), the exact `ShareState` variants and the protocol version, the C API's
names, how the fake unit is driven, the redirect on port 80, the sign-in wait, and how a dev
server that checks Host (Vite's `allowedHosts`) is documented: Yard passes the device's Host
unchanged, so such a server needs `.ts.net` allowed, as it already needs `.yard`.

## 13. What the build decided (2026-12-03)

Built on main from `docs/superpowers/plans/2026-12-03-yard-share.md`, with protocol 2.18.

- **Rulings the plan made for the maintainer to check:** a hand edit of `device` in `sites.toml` is
  used at the next start (the unit restarts with the new name and Tailscale issues a new
  certificate), since yardd cannot refuse an edit to a file; only `--name` on an existing share is
  refused. `shares.add` answers at once instead of running as a job, so the sign-in link travels
  only in its answer and in `share_changed`, never in job lines the app's Activity keeps.
  `--keep-device` writes `stopped = true` in `[sites.<site>.share]`, and `yard share` removes it.
  The Go side never calls back into Rust: Rust polls it for the status and for node state whose
  write count moved.
- **Versions:** `tailscale.com` v1.106.3, the newest stable release on the build day, which needs
  Go 1.27.4; `build.rs` asks for that and runs Go with `GOTOOLCHAIN=local`.
- **The tailnet must have MagicDNS and HTTPS certificates on:** tsnet's `ListenTLS` refuses
  otherwise, and the share reports `failed` with tsnet's reason (doctor and `yard share` show it).
  `yard-tailnet` tries the listen again every 10 s, so turning them on needs no restart (found by
  the final review: the first build gave up, and nothing short of `yard unshare` recovered it).
- **Sign-in links never reach a log:** the Go side replaces any link on Tailscale's login host, in
  any case or scheme, and any control server's `/a/` link, before tsnet's lines reach the unit's log.
- **Port 80 redirects only to the device's own name;** until the device has a valid DNS name a
  visitor on 80 is closed without an answer, so an empty name cannot make an open redirect.
- **The node state store** is one in-memory map serialized to a blob, kept as the item's raw bytes
  through the Keychain API (§6). Only a site name can name an item. A fake `security` (tests,
  `YARD_SECURITY`) gets the blob in base64 through `security -i` on stdin, ended by end of input,
  and it is read back.
- **yardd and orphans:** a killed yardd's `yard-tailnet` is asked for node state it never saved
  before it is stopped, and a stopping yardd makes one last save pass, so a restart does not cost
  a device its sign-in. `shares.remove` takes one lock for writing, and every question the
  monitor asks holds it for reading, so no question can write a removed share's key back.
- **The WireGuard port** is an `auto` entry probed as UDP on the wildcard addresses (what tsnet
  binds); a share's unit is health-checked through its control socket, as it opens no local TCP
  port.
- **Doctor** has no info level, so a renamed device is said in its `share:<site>` ok message.
- **Words:** the tunnel surface's "share" moved to tunnel words everywhere, yardd's messages
  included (`SITE_TUNNELLED`, doctor's tunnel check, `yard env`'s tunnel note); tests fail if the
  CLI's or the app's tunnel source says "share" again. `sites.info` carries the site's tunnel and
  share, and `yard info` shows both, each saying whether it is public.
- **Fakes for scratch roots:** yardd reads `YARD_TAILNET` and `YARD_SECURITY`, so
  `checklist-installs.sh`'s scratch yardd runs the fake `yard-tailnet` and `security`; without them
  a share there would make a real tailnet device and write the login keychain.
- **The first `e2e-share.sh` run (2026-12-03)** failed before sign-in: `security -i` has no
  `quit`, which the fake accepted, so no node state was saved and the share stayed starting. The
  fake now refuses an unknown word as the real tool does, and yardd moved to the Keychain API
  (§6). The second run saw the sign-in link reach tsnet at once but `yard shares` only after ten
  minutes, with no error recorded; a probe then showed a rebuilt program's Keychain call waiting on
  a password dialog. The monitor now records the status before saving and gives each Keychain call
  10 s (§6), so such a wait shows as a note instead of hiding the link.
- **`e2e-share.sh` passed** on the Mac mini on 2026-12-04 (its fifth run), after the script
  learned to open the sign-in link itself when `yard share` runs outside a terminal (it opens the
  browser only in one, so the runs from an agent's shell never showed the page).
- **`checklist-installs.sh` passed** 16/16 on 2026-12-04 against b763e04, SH1 and SH2 included.
- **The review's deferred minors were fixed on 2026-12-08:** the monitor asks shares
  concurrently (§6), `yard share` says a failed share keeps trying (§7), doctor words a key past
  its expiry as expired (§8), `yard-tailnet`'s accept thread logs each new failure once and backs
  off from 200 ms to 5 s instead of logging every 200 ms once its listener closes, and the release
  carries third-party notices (§9).
- **`e2e-share.sh` passed again on 2026-12-11** against yardd built from 673df08, and the
  maintainer opened a site shared by the installed 0.1.12 from his phone over the tailnet.
