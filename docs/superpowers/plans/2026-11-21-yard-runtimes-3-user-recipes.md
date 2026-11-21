# Runtimes plan 3: user runtime recipes — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A new runtime (Bun, Deno, Python, Go, jq…) is one TOML file in `~/.yard/runtimes/`, seen by yardd, the shims, `.yard`, `yard info`, doctor and Yard.app within about 2 s and with no restart.

**Architecture:** The recipe format, the parser (which already reads a user `Origin`), the pin walk, the download installer and `runtime.*` are plan 1's. This plan adds a user-recipe registry beside the carried one (`Runtimes::with_user`, last good kept, as `Engines::with_user` does), publishes it in each reconcile's snapshot instead of the fixed `Context.runtimes`, lets a version be a `path` the user installed, links each recipe's shims into `bin/` (recorded in `state/shims.json`), and teaches `yard-shim` to run any shim a user recipe owns. Yard.app gets a Runtimes screen; `yard runtimes check <file>` checks a recipe with no daemon.

**Tech Stack:** Rust 1.92 workspace (`yard-core`, `yard-daemon`, `yard-proto`, `yard-cli`, `yard-shim`), Yard.app on GPUI (Rust 1.98.1, `app/`), bash 3.2 for the e2e script.

**Spec:** `docs/superpowers/specs/2026-11-18-yard-runtimes-design.md` §5, §6, §7, §8, §12–§16 and §17 row 3 (approved 2026-11-18). Plan 1 (`docs/superpowers/plans/2026-11-18-yard-runtimes-1-contract-composer.md`), the explicit defaults (`docs/superpowers/specs/2026-11-19-yard-explicit-defaults-design.md`) and plan 2 (`docs/superpowers/plans/2026-11-20-yard-runtimes-2-php-builds.md`) are built.

## Global Constraints

- One file per runtime, `~/.yard/runtimes/<key>.toml`, the stem is the key, `deny_unknown_fields`; only `*.toml` files directly in `runtimes/` are recipes (`runtimes/php/` holds PHP build files) (§5).
- Key `[a-z][a-z0-9-]*`, at most 32 characters, not `php` or `node`; a user `composer.toml` replaces the carried Composer recipe (§4, §5.2).
- Shim names `[a-z0-9][a-z0-9._+-]*`; not a carried runtime's shim (except the replaced runtime's own), not `yard`, `yardd` or `yard-shim`, and not another loaded user recipe's: the second to load, in file-name order, fails naming the first (§5.2).
- A user recipe may not name a `driver`, a `fnm` or `brew` source, or an index; its downloads are `https://` with a 64-hex `sha256` per `[versions]` entry (§4, §5.2, §6.2).
- yardd loads the carried recipes, then the user's, at start and when `runtimes/` changes, keeps the last good version of a recipe that turns broken, and reports a broken one in `yard status`, `yard runtimes`, doctor (`runtime:<key>`) and Yard.app with its file and line (§5.3).
- The shims read user recipes themselves; a broken one is skipped with one line on stderr, falling back to the carried recipe where there is one (composer), otherwise exiting 1 naming the file. The shims never read engine recipes (§5.3).
- Reconcile keeps `bin/<name>` a link to `yard-shim` for every shim of every loaded runtime and removes the links it made for a runtime whose recipe is gone, recording them in `state/shims.json`; any other file there is left alone and reported (§5.3).
- A `path` version installs nothing, is refused under Herd's, DBngin's or Postgres.app's folders and under `~/.nvm`, `~/.pyenv`, `~/.local/share/mise`, `~/.asdf` and fnm's own default directory (`PATH_NOT_ALLOWED`), and is never removed by uninstall (§6).
- Spec syntax: major, major.minor or exact, a leading `v` accepted, the newest installed match wins, never re-resolved against the network; ranges, `latest` and `stable` are refused (§6.1).
- §7's walk for every recipe runtime: `.yard` `[runtimes].<key>`, then the site's setting, then `pin_files`, then `yard.toml`'s `[runtimes.<key>] default`; with none, `RUNTIME_MISSING` naming the install (§7).
- A well-named `[runtimes]` key no loaded recipe defines is `RUNTIME_UNKNOWN` (hint: add `~/.yard/runtimes/<key>.toml`), the site is served, and the shims ignore it (§7.1).
- A shim: `exec`s the expanded `exec` with the caller's arguments after the recipe's; PATH is the version's `path` dirs, then (with `runs_on`) that runtime's bin, then Yard's `bin`, then the caller's PATH without Herd's directories; `refuse` exits 1 with `yard: <shim> <args> is managed by Yard` and the hint; a missing version is `RUNTIME_MISSING`, `<Name> <spec> is not installed (<where the spec came from>)`, hint `yard runtime install <key> <spec>`; `wake = true` asks wake.sock first; `YARD_SHIM_DEBUG=1` prints the runtime, version, spec and where it came from (§8).
- The shims never download or install (§2).
- `yard runtimes check <file>` loads a recipe with no daemon and prints its shims, pin files and what `install` would fetch, or its first error (exit 1) (§12).
- Protocol: one minor bump for this plan, 2.16 → 2.17 (§13).
- Never Herd's, nvm's, pyenv's, mise's or another manager's binaries, and never a program found on PATH (§3 anti-goals).

## Decisions this plan makes (the spec leaves them to the builder, §19)

- **`[source]` may be left out when every `[versions]` entry is a `path`** (a recipe for Apple's Python names no download). `SourceDef::Paths` is that recipe's source; a `sha256` entry without `[source] kind = "download"` fails to load naming the line.
- **One installed-versions seam.** `runtimes::select::installed` takes the recipe and returns `Installed { version, home, record }` for download installs *and* path versions (a path counts while its canonical path exists and is allowed), so every caller, Composer's pick included, sees the same set and the right `{home}`.
- **`pick_composer` becomes `pick_runtime`**, with PHP optional: a runtime that does not run on PHP has no `requires` and no PHP to name.
- **The registry lives in the snapshot.** `Context.runtimes` (fixed at start) goes; each reconcile publishes `Snapshot.runtimes: Arc<Runtimes>`, and an RPC before the first reconcile reads the recipes once (`runtimes::load_once`), as the offline doctor does.
- **A sealed install keeps its execute bits.** Plan 1 seals every file 0444, which a Composer phar survives but a downloaded binary does not: a file with any execute bit becomes 0555, every other 0444.
- **`state/shims.json`** is `{ "links": ["bunx", "bun"] }` (sorted), written atomically; only names in it are ever removed.
- **Protocol 2.17**: `Event::RuntimesChanged`; `StatusInfo.runtime_errors`; `RuntimesList.errors` filled (the field exists since 2.14); `RuntimeSummary.kind` (`"php"`, `"node"`, `"recipe"`) and `RuntimeSummary.listed` (the `[versions]` keys, for the app's Install picker), both optional.
- **Yard.app's Runtimes screen is "All runtimes"** in the sidebar's Runtimes group, under PHP and Node; a PHP or Node row's control opens its own screen.

## Review Focus

1. **A downloaded binary that is sealed.** A Bun zip or a bare `jq` download must still run through its shim after install (today's seal clears the execute bit). Test in Task 4.
2. **A broken user recipe never stops `php`, `composer`, `node` or a site.** The PHP and Node shims never read `runtimes/*.toml`; a broken `composer.toml` falls back to the carried recipe with one stderr line; a broken `bun.toml` leaves every site served. Tests in Tasks 3 and 6.
3. **Two recipes, or a recipe and the user's own file, wanting one `bin/` name.** The second recipe fails naming the first; a non-Yard file in `bin/` is left alone, reported and never recorded or removed. Tests in Tasks 1 and 5.
4. **A path version that reaches another manager's folder through a symlink** (`/opt/py -> ~/.pyenv/versions/3.12`) counts as not allowed. Test in Task 2.
5. **A recipe removed while a project pins it.** `[runtimes] bun = "1.2"` becomes `RUNTIME_UNKNOWN` (the site stays served), `bin/bun` and `bin/bunx` go, and running a leftover `bun` link says no recipe defines it, hint `yard runtimes`. Tests in Tasks 5 and 6.

---

### Task 1: user recipes in the registry

**Files:**
- Modify: `crates/yard-core/src/runtimes/mod.rs`, `crates/yard-core/src/runtimes/recipe.rs`
- Create: `crates/yard-core/src/runtimes/user.rs`
- Test: `crates/yard-core/src/runtimes/recipe_tests.rs`

**Interfaces:**
- Produces:
  - `runtimes::user::read(paths: &Paths, list: &dyn Fn(&Path) -> Vec<String>, read: resolve::Read) -> Vec<Result<RuntimeRecipe, RecipeError>>`: every `*.toml` file name `list` gives for `paths.runtimes_dir()`, sorted, parsed with `Origin::User(file)`; a file `read` cannot read is a `RecipeError` with `line: None`.
  - `Runtimes::with_user(user: Vec<Result<RuntimeRecipe, RecipeError>>, last_good: &mut BTreeMap<String, RuntimeRecipe>) -> Runtimes`, `Runtimes::errors(&self) -> &[RecipeError]`, `Runtimes::stale(&self, key: &str) -> Option<&RecipeError>`, with `Engines::with_user`'s rules (§5.3): a recipe replaces a carried one with its key, a broken file keeps its last good version, else the carried recipe it shadowed, else leaves no runtime.
  - `SourceDef::Paths`.

- [ ] **Step 1: Write the failing tests** in `recipe_tests.rs`:
  - `a_user_recipe_joins_the_carried_ones`: a valid `bun.toml` → `get("bun")` is `Origin::User`, `by_shim("bunx")` finds it, `php`, `node`, `composer` still there.
  - `a_user_composer_replaces_the_carried_one` and `a_broken_user_composer_keeps_the_carried_one`: the second has `stale("composer")` set and `get("composer")` carried.
  - `a_broken_recipe_keeps_its_last_good_version`: load good, then broken with the same `last_good` map → `get("bun")` is the good one, `stale("bun")` names the line; a third load with the file gone forgets it.
  - `a_second_recipe_claiming_a_shim_fails_naming_the_first`: `a-bun.toml` and `b-bun.toml` both define `[shims.bun]` → `b-bun` is not loaded and its error says `a-bun`.
  - `a_paths_only_recipe_needs_no_source`: no `[source]`, `[versions."3.9"] path = "/usr"` loads with `SourceDef::Paths`; the same with a `sha256` entry fails, naming the line and `kind = "download"`.
  - `only_top_level_tomls_are_recipes`: `list` returning `["bun.toml", "php", "notes.txt"]` reads only `bun.toml`; `php.toml` and `node.toml` fail as reserved (already the parser's rule; this pins it through `read`).
- [ ] **Step 2: Run them to see them fail.** Run: `cargo test -p yard-core --lib runtimes` — Expected: FAIL (no `user` module, no `with_user`).
- [ ] **Step 3: Implement.** `Runtimes` gains `errors` and `stale` fields; the shim-claim check runs in `with_user`, in file order, after carried-shim reservation (the parser's). `[source]` becomes optional in `Raw`; absent means `SourceDef::Paths` and every entry must be a path. `RuntimeKind` stays `Recipe` for it.
- [ ] **Step 4: Run them to see them pass**, then `cargo test -p yard-core`.
- [ ] **Step 5: Commit** (`user runtime recipes join the registry`).

### Task 2: path versions and one installed-versions seam

**Files:**
- Modify: `crates/yard-core/src/runtimes/select.rs`, `crates/yard-core/src/runtimes/shim.rs`, `crates/yard-core/src/services/engines/recipe.rs` (`path_allowed`'s list is shared), callers in `crates/yard-daemon/src/{runtimes,defaults,doctor}.rs`, `crates/yard-daemon/src/rpc/runtimes.rs`, `crates/yard-shim/src/main.rs`
- Test: `crates/yard-core/src/runtimes/select.rs` tests, `crates/yard-core/src/runtimes/shim.rs` tests

**Interfaces:**
- Consumes: Task 1's `SourceDef::Paths`.
- Produces:
  - `pub struct Installed { pub version: RuntimeVersion, pub home: PathBuf, pub record: Option<InstallRecord> }` (`record` is `None` for a path version).
  - `select::installed(paths: &Paths, recipe: &RuntimeRecipe, home: &Path, list: &dyn Fn(&Path) -> Vec<String>, read: &dyn Fn(&Path) -> Option<String>, canonical: &dyn Fn(&Path) -> Option<PathBuf>) -> Vec<Installed>`, oldest first; `home` is the user's home directory, `canonical` returns `None` for a path that does not exist.
  - `runtime_path_allowed(path: &Path, home: &Path) -> Result<(), YardError>`: `path_allowed`'s refusals plus `~/.nvm`, `~/.pyenv`, `~/.local/share/mise`, `~/.asdf`, `~/.local/share/fnm` and `~/Library/Application Support/fnm`.
  - `shim::pick_runtime(recipe: &RuntimeRecipe, pin: Option<(VersionSpec, PinSource)>, php: Option<(&RuntimeVersion, &str)>, installed: &[Installed], brew_composer: Option<PathBuf>) -> Result<Pick, YardError>`, replacing `pick_composer`; `Pick::Run(version, home)` takes `home` from the entry.

- [ ] **Step 1: Write the failing tests.**
  - `select.rs`: `a_path_version_counts_while_it_exists_and_is_allowed` — recipe with `[versions."3.9"] path = "/usr"` and `"3.12" path = "/opt/py"`; `canonical` maps `/usr` to itself and `/opt/py` to `<home>/.pyenv/versions/3.12` → only `3.9` is installed, with `home == /usr` and `record == None`; a download install beside it keeps `home == installs/<key>/<v>`.
  - `shim.rs`: `pick_runtime_runs_a_path_version_from_its_path` (spec `3` → `Pick::Run(3.9, "/usr")`); `pick_runtime_without_php_never_names_php` (no pin, no default → `RUNTIME_MISSING` whose message has no "PHP"); existing `pick_composer` tests renamed and passing unchanged otherwise.
- [ ] **Step 2: Run them to see them fail.** Run: `cargo test -p yard-core --lib runtimes` — Expected: FAIL.
- [ ] **Step 3: Implement**, then move every caller to the new signatures (the daemon's `installed(paths, key)` becomes `installed(paths, recipe, home)`; the composer shim passes `$HOME` and `std::fs::canonicalize`).
- [ ] **Step 4: Run** `cargo test --workspace` — Expected: PASS, Composer's tests unchanged.
- [ ] **Step 5: Commit** (`a runtime version can be a path the user installed`).

### Task 3: yardd loads, watches and publishes the recipes (protocol 2.17)

**Files:**
- Modify: `crates/yard-daemon/src/runtimes.rs` (loader), `crates/yard-daemon/src/state.rs`, `crates/yard-daemon/src/reconcile.rs` (step 0), `crates/yard-daemon/src/daemon.rs`, `crates/yard-daemon/src/watch.rs`, `crates/yard-daemon/src/rpc/{runtimes,handlers,info}.rs`, `crates/yard-daemon/src/doctor.rs`, `crates/yard-proto/src/{lib,types,events}.rs`
- Test: `crates/yard-daemon/tests/runtimes.rs`, `crates/yard-daemon/tests/doctor.rs`, `crates/yard-proto` round-trip tests

**Interfaces:**
- Consumes: Task 1's `user::read`, `Runtimes::with_user`.
- Produces:
  - `crate::runtimes::RuntimeLoader { last_good, seen }` with `load(&mut self, paths: &Paths) -> (Runtimes, bool)` (the set, and whether a file was added, edited or removed since the last load; never on the first), `load_once(paths) -> Runtimes`, `errors(&Runtimes) -> Vec<YardError>` (a stale one's message ends `(the <key> runtime runs on its last good version)`).
  - `Snapshot.runtimes: Arc<Runtimes>`; `crate::rpc::runtimes::registry(ctx) -> Arc<Runtimes>` (the snapshot's, else `load_once`).
  - Proto 2.17: `Event::RuntimesChanged` (topic `State`), `StatusInfo.runtime_errors: Vec<YardError>` (`serde(default)`), `RuntimeSummary.kind: Option<String>`, `RuntimeSummary.listed: Vec<String>` (`serde(default, skip_serializing_if = "Vec::is_empty")`).
  - Doctor `runtime:<key>`: fail for a file that left no runtime, warn for one on its last good version (or the carried recipe), naming file and line.

- [ ] **Step 1: Write the failing tests** (`tests/runtimes.rs`, test daemon on a temp root):
  - `a_recipe_dropped_in_is_listed_without_a_restart`: write `runtimes/e2e.toml` (a `file://` download fixture, `LoadOptions { allow_file_urls: true }` as the download tests do); within the test daemon's reconcile wait `runtimes.list` has key `e2e` with `origin: "user"`, `kind: "recipe"` and `listed: ["1.0.0"]`, and the client saw `RuntimesChanged`.
  - `a_broken_recipe_is_reported_and_keeps_its_last_good_version`: break the file → `status.runtime_errors[0].message` starts with `<file>:<line>:` and ends with the last-good note; `runtimes.list` still has `e2e`.
  - `a_removed_recipe_leaves_its_pins_unknown` (Review Focus 5): a linked site whose `.yard` says `[runtimes] e2e = "1.0"`; remove `runtimes/e2e.toml` → the site's `info` names `RUNTIME_UNKNOWN` with hint `add ~/.yard/runtimes/e2e.toml`, and the site is still served (no setup page).
  - `a_broken_composer_recipe_leaves_composer_working` (Review Focus 2): a broken `runtimes/composer.toml` → `runtime.list composer` still answers from the carried recipe; every site is still served.
  - `doctor.rs`: `a_broken_recipe_is_doctors_runtime_check` (`runtime:e2e` fail, then `warn` once a good version was loaded first).
  - proto: `runtimes_changed_round_trips`, `status_without_runtime_errors_reads_as_none` (a 2.16 `StatusInfo` deserializes with an empty list).
- [ ] **Step 2: Run them to see them fail.** Run: `cargo test -p yard-daemon --test runtimes && cargo test -p yard-proto` — Expected: FAIL.
- [ ] **Step 3: Implement.** Step 0 of reconcile loads runtimes beside engines, publishes them, emits `RuntimesChanged` after `Reconciled` when changed (as `EnginesChanged`), and step 0b's defaults use the loaded set. The watcher creates and watches `runtimes/` and counts a change to a `*.toml` directly in it as relevant (build files under `php/` keep their scan). `PROTOCOL_VERSION` = `"2.17"`; the rpc-protocol rule's version table moves with it.
- [ ] **Step 4: Run them to see them pass**, then `cargo test --workspace`.
- [ ] **Step 5: Commit** (`yardd loads, watches and reports user runtime recipes`).

### Task 4: installing a user recipe's versions

**Files:**
- Modify: `crates/yard-daemon/src/runtimes.rs` (`install`, `seal`/`set_modes`), `crates/yard-daemon/src/rpc/runtimes.rs`
- Test: `crates/yard-daemon/tests/runtimes.rs`

**Interfaces:**
- Consumes: Task 2's `Installed`, `runtime_path_allowed`; Task 3's `registry(ctx)`.
- Produces: `runtime.install <key> <spec>` for a path version: checks the path (exists, allowed) and installs nothing, job line `<Name> <v> is <path>; Yard installs nothing for it`; a missing path fails `INVALID_ARGUMENT` (`<path> does not exist`, hint `install it there, or edit <file>`); a refused one `PATH_NOT_ALLOWED`.

- [ ] **Step 1: Write the failing tests.**
  - `a_downloaded_program_runs_after_it_is_sealed` (Review Focus 1): a `file://` tar fixture holding `bin/tool` (0755) and a bare-download fixture (`file = "tool"`) → after install both files are mode 0555, every other file 0444, directories 0555.
  - `a_path_version_installs_nothing`: install `3.9` (path to a temp dir) → the job's last line says Yard installs nothing, `installs/<key>/` is not created, `runtime.list` shows `3.9`.
  - `a_path_version_under_another_manager_is_refused`: path under `<home>/.asdf/…` → `PATH_NOT_ALLOWED`.
  - `uninstalling_a_path_version_is_refused` (already the code's behaviour; pinned for user recipes).
- [ ] **Step 2: Run them to see them fail.** Run: `cargo test -p yard-daemon --test runtimes` — Expected: FAIL (mode 0444; path install "not a version its recipe lists").
- [ ] **Step 3: Implement.** `set_modes` keeps an execute bit (0555 for a file with any of `0o111`); `install` answers a path entry before `resolve_install`.
- [ ] **Step 4: Run them to see them pass**, then `cargo test --workspace`.
- [ ] **Step 5: Commit** (`user recipes install, and a downloaded program stays runnable`).

### Task 5: each recipe's shims in `bin/`

**Files:**
- Modify: `crates/yard-daemon/src/reconcile.rs` (`link_shims`), `crates/yard-core/src/paths.rs`
- Test: `crates/yard-daemon/tests/reconcile.rs`

**Interfaces:**
- Consumes: Task 3's `Snapshot.runtimes`.
- Produces: `Paths::shims_state() -> PathBuf` (`state/shims.json`); `link_shims(bin: &Path, shim: &Path, wanted: &BTreeSet<String>, state_file: &Path) -> Vec<String>` (warnings): every carried name and every loaded runtime's shim is linked; names in `wanted` that are not carried are recorded; a recorded name no longer wanted is removed when it is still a link to a `yard-shim`, and dropped from the record either way.

- [ ] **Step 1: Write the failing tests.**
  - `a_recipes_shims_are_linked_and_recorded`: drop `bun.toml` (shims `bun`, `bunx`) → `bin/bun` and `bin/bunx` point at the test's shim, `state/shims.json` is `{"links":["bun","bunx"]}`.
  - `removing_the_recipe_removes_only_its_links` (Review Focus 5): remove the file → both links gone, `php` and the others stay, the record is empty.
  - `a_users_own_file_in_bin_is_left_alone` (Review Focus 3): a regular file `bin/bun` before the recipe arrives → it is unchanged, a reconcile warning names it, and it is not recorded (so removing the recipe leaves it).
- [ ] **Step 2: Run them to see them fail.** Run: `cargo test -p yard-daemon --test reconcile shims` — Expected: FAIL.
- [ ] **Step 3: Implement** with `generated::write_atomic` for the record; an unreadable record is read as empty (nothing is removed on a guess).
- [ ] **Step 4: Run them to see them pass**, then `cargo test --workspace`.
- [ ] **Step 5: Commit** (`a runtime recipe's shims are linked into yard's bin`).

### Task 6: the shim runs any recipe's commands

**Files:**
- Modify: `crates/yard-shim/src/main.rs`, `crates/yard-core/src/runtimes/shim.rs` (`recipe_command`)
- Test: `crates/yard-shim/tests/recipes.rs` (new, in `tests/shim.rs`'s style: a temp root, fake installs, `YARD_ROOT`)

**Interfaces:**
- Consumes: Task 1's `user::read`/`with_user`, Task 2's `installed`/`pick_runtime`.
- Produces: `recipe_command(recipe, shim, home, version, php: Option<&ShimCommand>, node: Option<&Path>, paths, inherited)` (a `{node}` value and Node's bin on PATH with `runs_on = "node"`); `yard-shim` dispatch: `NODE_SHIMS` → Node, `composer` → Composer (the user's `composer.toml` when it loads), the other `PHP_SHIMS` → PHP, any other name → the user recipe that owns it.

- [ ] **Step 1: Write the failing tests** (each runs the built shim through a link named for the command):
  - `a_recipe_shim_runs_the_pinned_version`: `bun.toml` with path versions `1.1` and `1.2` (temp dirs holding a `bin/bun` script that echoes its version and args); `.bun-version` `1.1` in the cwd → prints `1.1 x y` for `bun x y`; `[runtimes] bun = "1.2"` in a `.yard` there wins.
  - `a_recipe_shim_with_no_version_names_the_install`: pin `1.3` → exit 1, `Bun 1.3 is not installed (<file>)`, hint `yard runtime install bun 1.3`.
  - `refuse_and_debug`: a `refuse = [{ args = ["upgrade"], hint = "edit the recipe" }]` → `bun upgrade` exits 1 with `bun upgrade is managed by Yard`; `YARD_SHIM_DEBUG=1` prints `yard-shim: bun runs Bun 1.1 (1.1 from <file>)`.
  - `runs_on_node_gets_its_node`: a recipe with `runs_on = "node"` and `exec = ["{node}", "{home}/cli.js"]` against the Node test fixture of `tests/node.rs` runs that Node.
  - `a_leftover_link_names_yard_runtimes` (Review Focus 5): `bin/gone` with no recipe → exit 1, `no runtime recipe defines gone`, hint `yard runtimes`; with a broken `gone.toml` the error is that file's `<file>:<line>:` message instead.
  - `a_broken_composer_recipe_falls_back` (Review Focus 2): a broken `runtimes/composer.toml` → one stderr line naming it, then Composer runs from the carried recipe.
  - `php_and_node_never_read_user_recipes` (Review Focus 2): with an unreadable `runtimes/bun.toml` (a FIFO) the `php` and `node` shims run as before and print nothing about it.
- [ ] **Step 2: Run them to see them fail.** Run: `cargo test -p yard-shim` — Expected: FAIL.
- [ ] **Step 3: Implement** `run_recipe(name, args)`: resolve the spec with `resolve_pin` (`[runtimes].<key>`, the site's `runtimes`, `pin_files`, then `yard.toml`'s default), pick with `pick_runtime` (PHP resolved only with `runs_on = "php"`, Node only with `runs_on = "node"`), refuse, wake when the recipe or shim says so, debug line, exec. Read user recipes with `read_small` (a FIFO is an error, never a hang).
- [ ] **Step 4: Run them to see them pass**, then `cargo test --workspace`.
- [ ] **Step 5: Commit** (`the shim runs the commands of the user's runtime recipes`).

### Task 7: the CLI

**Files:**
- Modify: `crates/yard-cli/src/cli.rs`, `crates/yard-cli/src/commands/{mod,runtime,status}.rs`
- Test: `crates/yard-cli/tests/cli.rs` (snapshots)

**Interfaces:**
- Consumes: Task 1's parser path, Task 3's protocol fields.
- Produces: `yard runtimes [check <file>]` (`Runtimes { action: Option<RuntimesAction> }`, as `Engines`); `check` prints `<file> loads: <Name> (<key>)`, then `Shims` (each with its expanded `exec`, `{home}` shown as `<home>`), `Pin files`, `Versions` (each with its URL and SHA-256, or its path, and whether that path exists), or the error with exit 1; `--json` gives the same fields. `yard runtimes` adds a `KIND` column and lists stale recipes as `warning:` lines after the errors; `yard status` prints `runtime_errors` as it does `engine_errors`.

- [ ] **Step 1: Write the failing tests:** `runtimes_check_shows_what_a_recipe_runs` (snapshot over a fixture with a download and a path version), `runtimes_check_reports_the_first_error` (exit 1, `<file>:<line>: …`), `runtimes_lists_kind_and_recipe_errors` (snapshot against the fake daemon's answer).
- [ ] **Step 2: Run them to see them fail.** Run: `cargo test -p yard-cli` — Expected: FAIL.
- [ ] **Step 3: Implement**, with `--help` text naming `~/.yard/runtimes/<key>.toml` (cli-output rule).
- [ ] **Step 4: Run them to see them pass**, then `cargo test --workspace`, clippy and fmt.
- [ ] **Step 5: Commit** (`yard runtimes check, and recipe errors in the cli`).

### Task 8: Yard.app's Runtimes screen

**Files:**
- Create: `app/yard-app/src/screens/runtimes.rs`, `app/yard-app-model/src/runtimes.rs`
- Modify: `app/yard-app/src/window/main.rs` (sidebar, `visible_keys`, `shown_on`, toolbar), `app/yard-app/src/state.rs`, `app/yard-app-model/src/refresh.rs`, `app/yard-app/src/screens/{mod,forms}.rs`, `app/scripts/checklist.sh`
- Test: `app/yard-app-model/src/runtimes.rs` tests, `app/yard-app/src/screens/tests.rs`

**Interfaces:**
- Consumes: `api::RUNTIMES_LIST`, `api::RUNTIME_LIST`, `RUNTIME_INSTALL`, `RUNTIME_UNINSTALL`, `RUNTIME_DEFAULT`; Task 3's `kind`, `listed`, `RuntimesChanged`.
- Produces: `ResourceKey::Runtimes` (invalidated by `RuntimesChanged`, `Reconciled` and runtime jobs); `Screen::Runtimes` ("All runtimes"); `yard_app_model::runtimes::{row(&RuntimeSummary) -> RuntimeRow, controls(&RuntimeSummary) -> Vec<RuntimeControl>}` where a `php` or `node` row's control is `Open(Screen)` and a recipe row's are `Install` (picker over `listed`, plus a free spec field when the list is empty or the recipe has an index), `Uninstall(version)` and `MakeDefault(version)` for each installed version.

- [ ] **Step 1: Write the failing tests:** model — `php_and_node_rows_open_their_screens`, `a_recipe_row_offers_its_listed_versions`, `a_path_version_offers_no_uninstall`; screen — `runtimes_screen_lists_errors_above_the_table` (a `RuntimesList` with one error renders its `<file>:<line>` text), `every_control_has_a_label` (the A3 helper).
- [ ] **Step 2: Run them to see them fail.** Run (in `app/`): `cargo test --workspace --locked` — Expected: FAIL.
- [ ] **Step 3: Implement** following `screens/php.rs` (plan 2's Install variant… in the selected item's controls) and the app rule: table columns Runtime, From, Installed, Default; controls in the selected row's detail group; errors from `runtime:` action ids shown on this screen (`shown_on`). Add checklist items RT1 (a recipe written into the scratch root's `runtimes/` appears on the screen within 5 s, then its error once broken) and RT2 (Install… on a `file://` recipe runs the job and the version shows), removing what they add.
- [ ] **Step 4: Run** the app tests, clippy and fmt; then `app/scripts/checklist.sh` (ask the maintainer first: it drives the app).
- [ ] **Step 5: Commit** (`yard.app lists every runtime and installs a recipe's versions`).

### Task 9: the real-machine script and the docs

**Files:**
- Create: `scripts/e2e-runtimes.sh`
- Modify: `README.md`, `DEVELOPMENT.md`, `AGENTS.md`, the runtimes spec (§23, what plan 3's build decided), `.hydra/rules/{config-ownership,cli-output,rpc-protocol,rust-workspace}.md`

- [ ] **Step 1: Write `scripts/e2e-runtimes.sh`** (bash 3.2, `set -euo pipefail`, shellcheck-clean, Herd's resolver checksummed, `yard.toml` and `sites.toml` backed up and restored after the recipes and installs are removed so yardd writes no default into the restored file). It refuses to start while `runtimes/e2e-jq.toml`, `runtimes/e2e-py.toml`, `installs/e2e-jq` or `bin/e2e-jq`/`bin/e2e-py` exists, and needs yardd built from this checkout (it compares the commit, as `e2e-php-builds.sh` does). It checks, each as an `ok` line:
  1. `e2e-jq.toml`: jq 1.7.1's macOS arm64 binary (`https://github.com/jqlang/jq/releases/download/jq-1.7.1/jq-macos-arm64`, `file = "jq"`), its SHA-256 copied into the script from the release's `sha256sum.txt` and checked against a download before committing it; shim `e2e-jq`, pin file `.e2e-jq-version`. Within 5 s `yard runtimes --json` lists it and `bin/e2e-jq` is a link.
  2. `e2e-py.toml`: no `[source]`, `[versions."3.9"] path = "/usr"`, shim `e2e-py` execing `{home}/bin/python3` (Apple's).
  3. `yard runtime install e2e-jq 1.7.1` downloads; `yard runtime install e2e-py 3.9` says Yard installs nothing.
  4. In a scratch dir under `$TMPDIR`, `.e2e-jq-version` `1.7.1` → `e2e-jq --version` prints `jq-1.7.1`; a `.yard` with `[runtimes] e2e-py = "3.9"` → `e2e-py -c 'print(6*7)'` prints `42`; a pin of `9.9` fails naming `yard runtime install e2e-py 9.9`.
  5. `yard runtimes check` on a copy with a bad `sha256` exits 1 with `<file>:<line>:`; breaking `e2e-jq.toml` in place shows in `yard runtimes --json`'s errors (yardd keeps its last good version) and as doctor's `runtime:e2e-jq` warning, and `e2e-jq --version` exits 1 naming the file (the shims keep no last good version, §5.3); putting the file back makes it answer again.
  6. Removing both files: within 5 s the links are gone and `state/shims.json` names neither; `yard runtime uninstall e2e-jq 1.7.1` ran before, and `installs/e2e-jq` is gone.
- [ ] **Step 2: Run** `shellcheck scripts/e2e-runtimes.sh`. Do not run the script: it downloads, so the maintainer approves the run.
- [ ] **Step 3: Docs.** README: a "Runtimes of your own" section with the Bun example from spec §5, `yard runtimes check`, and the path-version form. DEVELOPMENT.md and AGENTS.md: the e2e script, Status, the layout line for `runtimes/user.rs`. Spec §23 lists this plan's decisions (the eight above, and any ruling made while building). Rules: config-ownership (`runtimes/<key>.toml` user-owned, `state/shims.json` generated), cli-output (`yard runtimes check`), rpc-protocol (2.17), rust-workspace (where user recipes are read). Grep the docs for `runtimes.list`, `Context.runtimes`, `pick_composer`, `2.16` and fix what no longer matches.
- [ ] **Step 4: Run** `cargo test --workspace`, clippy and fmt at the root and in `app/`.
- [ ] **Step 5: Commit** (`e2e-runtimes.sh and the user recipe docs`).
