#!/usr/bin/env bash
# User runtime recipes end-to-end check on a real Mac (runtimes spec §5, §6, §16), after
# e2e-m1.sh passes.
#
# Writes two recipes into ~/.yard/runtimes: e2e-jq, jq 1.7.1's macOS arm64 binary as a pinned
# download (checked by SHA-256), and e2e-py, Apple's /usr/bin/python3 as a path version (no
# [source]). Checks yardd lists both and links their shims into ~/.yard/bin without a restart,
# that installing jq downloads it and installing the path version installs nothing, that the
# shims run the version a pin file or a .yard picks in a scratch dir under $TMPDIR, that a missing
# version names its install, that `yard runtimes check` reports a bad hash with its line, that a
# broken recipe shows in `yard runtimes` and doctor while yardd keeps its last good version (the
# shim, which keeps none, names the file), that jq, now the default, cannot be uninstalled, and
# that removing the recipes removes their links. It needs yardd running, built from this checkout
# (protocol 2.17), jq, Apple's python3 and the network. It refuses to start while either recipe,
# installs/e2e-jq or either bin link exists, so it removes only what it added; yard.toml and
# sites.toml are backed up and put back once the recipes are gone (so yardd writes no default
# into them), and the run fails if Herd's resolver changed.
set -euo pipefail
unset YARD_ROOT

repo="$(cd "$(dirname "$0")/.." && pwd)"
yard="${YARD:-$repo/target/release/yard}"
data="$HOME/.yard"
recipes="$data/runtimes"
herd_resolver=/etc/resolver/test
jq_sha=0bbe619e663e0de2c550be2fe0d240d076799d6f8a652b70fa04aea8a8362e8a

fail() { echo "FAIL $*" >&2; exit 1; }
pass() { echo "ok   $*"; }
# The file's checksum, or "absent": on a Mac without Herd its resolver must stay absent.
sum() { if [[ -e $1 ]]; then shasum -a 256 "$1" | cut -d' ' -f1; else echo absent; fi; }
# Waits up to 5 s for command $@ to succeed.
within() { local _; for _ in $(seq 1 25); do if "$@"; then return 0; fi; sleep 0.2; done; return 1; }
listed() { "$yard" runtimes --json | jq -e --arg k "$1" 'any(.runtimes[]; .key == $k)' >/dev/null; }
unlisted() { ! listed "$1"; }
linked() { [[ -L $data/bin/$1 ]]; }
unlinked() { [[ ! -e $data/bin/$1 && ! -L $data/bin/$1 ]]; }

# 1. What this needs, and what must come out unchanged.
command -v jq >/dev/null || fail "jq is needed"
[[ -x $yard ]] || fail "no yard at $yard (cargo build --release)"
"$yard" status >/dev/null || fail "yardd is not running"
head="$(git -C "$repo" rev-parse --short HEAD)"
"$yard" --version | grep -q "^yardd .*($head)" \
  || fail "yardd is not built from this checkout ($head): $("$yard" --version | tr '\n' ' ')"
/usr/bin/python3 -c 'pass' 2>/dev/null || fail "Apple's /usr/bin/python3 does not run (xcode-select --install)"
for f in "$recipes/e2e-jq.toml" "$recipes/e2e-py.toml" "$data/installs/e2e-jq" "$data/bin/e2e-jq" "$data/bin/e2e-py"; do
  [[ ! -e $f && ! -L $f ]] || fail "$f exists; move it away first"
done
recipes_existed=no
[[ -e $recipes ]] && recipes_existed=yes
work="$(mktemp -d "${TMPDIR:-/tmp}/yard-e2e-XXXXXX")"
herd_before="$(sum "$herd_resolver")"
for f in yard.toml sites.toml; do
  if [[ -f $data/$f ]]; then cp -p "$data/$f" "$work/$f.bak"; fi
done

cleanup() {
  local f
  rm -f "$recipes/e2e-jq.toml" "$recipes/e2e-py.toml"
  within unlisted e2e-jq || true
  within unlisted e2e-py || true
  for f in yard.toml sites.toml; do
    if [[ -f $work/$f.bak ]] && ! cmp -s "$work/$f.bak" "$data/$f"; then cp -p "$work/$f.bak" "$data/$f"; fi
  done
  # An install is sealed read-only; the recipe is gone, so no RPC can remove it any more.
  if [[ -d $data/installs/e2e-jq ]]; then
    chmod -R u+w "$data/installs/e2e-jq"
    rm -rf "${data:?}/installs/e2e-jq"
  fi
  rmdir "$data/installs" 2>/dev/null || true
  if [[ $recipes_existed == no ]]; then rmdir "$recipes" 2>/dev/null || true; fi
}
trap 'cleanup; rm -rf "$work"' EXIT

# 2. Two recipes, dropped in while yardd runs.
mkdir -p "$recipes"
cat >"$recipes/e2e-jq.toml" <<TOML
schema = 1
key = "e2e-jq"
name = "E2E jq"
pin_files = [".e2e-jq-version"]

[shims.e2e-jq]
exec = ["{home}/jq"]

[source]
kind = "download"
url = "https://github.com/jqlang/jq/releases/download/jq-{version}/jq-macos-arm64"
file = "jq"

[versions."1.7.1"]
sha256 = "$jq_sha"
TOML
cp "$recipes/e2e-jq.toml" "$work/e2e-jq.good"
cat >"$recipes/e2e-py.toml" <<'TOML'
schema = 1
key = "e2e-py"
name = "E2E Python"

[shims.e2e-py]
exec = ["{home}/bin/python3"]

[versions."3.9"]
path = "/usr"
TOML
if ! { within listed e2e-jq && within listed e2e-py; }; then fail "yard runtimes never listed both: $("$yard" runtimes --json)"; fi
if ! { within linked e2e-jq && within linked e2e-py; }; then fail "no bin links: $(ls -l "$data/bin")"; fi
pass "both recipes are listed and their shims linked without a restart"

# 3. Installing them.
"$yard" runtime install e2e-jq 1.7.1 >"$work/install-jq.out" 2>&1 \
  || fail "yard runtime install e2e-jq 1.7.1 failed: $(tail -n 20 "$work/install-jq.out")"
[[ -x $data/installs/e2e-jq/1.7.1/jq ]] || fail "no runnable jq in installs/e2e-jq/1.7.1"
"$yard" runtime install e2e-py 3.9 >"$work/install-py.out" 2>&1 \
  || fail "yard runtime install e2e-py 3.9 failed: $(cat "$work/install-py.out")"
grep -q 'installs nothing' "$work/install-py.out" || fail "the path install said: $(cat "$work/install-py.out")"
pass "jq downloads and checks out; the path version installs nothing"

# 4. The shims, in a scratch directory.
proj="$work/proj"
mkdir -p "$proj"
echo 1.7.1 >"$proj/.e2e-jq-version"
[[ $(cd "$proj" && "$data/bin/e2e-jq" --version) == jq-1.7.1 ]] || fail "e2e-jq --version: $(cd "$proj" && "$data/bin/e2e-jq" --version 2>&1)"
printf '[runtimes]\ne2e-py = "3.9"\n' >"$proj/.yard"
[[ $(cd "$proj" && "$data/bin/e2e-py" -c 'print(6*7)') == 42 ]] || fail "e2e-py: $(cd "$proj" && "$data/bin/e2e-py" -c 'print(6*7)' 2>&1)"
pass "e2e-jq runs the pin file's version and e2e-py the .yard's"
printf '[runtimes]\ne2e-py = "9.9"\n' >"$proj/.yard"
if out="$(cd "$proj" && "$data/bin/e2e-py" -c 'print(1)' 2>&1)"; then fail "a pin of 9.9 ran: $out"; fi
grep -q 'yard runtime install e2e-py 9.9' <<<"$out" || fail "the missing version said: $out"
pass "a version that is not installed names its install"

# 5. A recipe that does not load.
sed "s/$jq_sha/$(printf 'z%.0s' $(seq 1 64))/" "$work/e2e-jq.good" >"$work/e2e-jq.toml"
if out="$("$yard" runtimes check "$work/e2e-jq.toml" 2>&1)"; then fail "runtimes check passed a bad hash: $out"; fi
grep -q 'e2e-jq.toml:[0-9]*:' <<<"$out" || fail "runtimes check said: $out"
pass "yard runtimes check reports a bad hash with its line"
printf 'schema = 1\nkey = "e2e-jq"\nname = \n' >"$recipes/e2e-jq.toml"
stale() { "$yard" runtimes --json | jq -e 'any(.errors[]; .message | test("e2e-jq.toml:3:.*last good"))' >/dev/null; }
within stale || fail "yard runtimes shows no stale e2e-jq: $("$yard" runtimes --json | jq -c .errors)"
[[ $("$yard" doctor --json | jq -r '.checks[] | select(.id == "runtime:e2e-jq") | .status') == warn ]] \
  || fail "doctor's runtime:e2e-jq: $("$yard" doctor --json | jq -c '.checks[] | select(.id | startswith("runtime:"))')"
if out="$(cd "$proj" && "$data/bin/e2e-jq" --version 2>&1)"; then fail "the shim ran a broken recipe: $out"; fi
grep -q 'e2e-jq.toml:3:' <<<"$out" || fail "the shim said: $out"
cp "$work/e2e-jq.good" "$recipes/e2e-jq.toml"
[[ $(cd "$proj" && "$data/bin/e2e-jq" --version) == jq-1.7.1 ]] || fail "e2e-jq did not answer again once fixed"
pass "a broken recipe shows in yard runtimes and doctor, yardd keeps its last good version, and the shim names the file"

# 6. jq is the default yardd wrote, so it stays; removing the recipes removes their links.
if out="$("$yard" runtime uninstall e2e-jq 1.7.1 2>&1)"; then fail "uninstalling the default went through: $out"; fi
pass "yard runtime uninstall refuses the version that is the default"
rm -f "$recipes/e2e-jq.toml" "$recipes/e2e-py.toml"
if ! { within unlinked e2e-jq && within unlinked e2e-py; }; then fail "links left: $(ls -l "$data/bin")"; fi
jq -e '(.links | index("e2e-jq")) == null and (.links | index("e2e-py")) == null' "$data/state/shims.json" >/dev/null \
  || fail "state/shims.json still names them: $(cat "$data/state/shims.json")"
pass "removing the recipes removes their links and state/shims.json drops them"

# 7. Clean up, then the configs and Herd's resolver, after.
trap 'rm -rf "$work"' EXIT
cleanup
for f in yard.toml sites.toml; do
  if [[ -f $work/$f.bak ]]; then cmp -s "$work/$f.bak" "$data/$f" || fail "$data/$f was not restored"; fi
done
pass "yard.toml and sites.toml are restored"
[[ ! -e $data/installs/e2e-jq ]] || fail "installs/e2e-jq is still there"
pass "the jq install and both recipes are gone"
[[ $herd_before == "$(sum "$herd_resolver")" ]] || fail "$herd_resolver changed"
pass "$herd_resolver is unchanged"
echo "e2e-runtimes: all checks passed"
