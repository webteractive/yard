#!/usr/bin/env bash
# PHP builds end-to-end check on a real Mac (runtimes spec §10, §16), after e2e-m1.sh passes.
#
# Installs brew's thread-safe PHP 8.4 (yard php install 8.4-zts), links a scratch project
# isolated to it and checks a page reports PHP_ZTS = 1 from a pool of its own. Then writes
# ~/.yard/runtimes/php/8.4-e2e.toml, a build of one's own whose prefix is brew's own php@8.4 (a
# stand-in: nothing is compiled), links a second project isolated to it and checks it serves
# PHP 8.4 from php-fpm-8.4-e2e, a unit apart from php-fpm-8.4; yard php list names both builds'
# kinds, and doctor's php-build:8.4-e2e is ok. It needs yardd running, built from this checkout
# (protocol 2.16), brew's php@8.4 and the network. It refuses to start while php@8.4-zts is
# installed, ~/.yard/runtimes/php holds a file, or php/8.4-zts or php/8.4-e2e exists in the data
# root, so it removes only what it added: the two sites, the build file, the zts keg (yard php
# uninstall), the php/<build>/ folders and brew's etc/php/8.4-zts it leaves. yard.toml and
# sites.toml are backed up and put back, and the run fails if Herd's resolver changed.
set -euo pipefail
unset YARD_ROOT

repo="$(cd "$(dirname "$0")/.." && pwd)"
yard="${YARD:-$repo/target/release/yard}"
data="$HOME/.yard"
brew_prefix="$(brew --prefix)"
herd_resolver=/etc/resolver/test
builds="$data/runtimes/php"
zts=e2e-php-zts
own=e2e-php-own

fail() { echo "FAIL $*" >&2; exit 1; }
pass() { echo "ok   $*"; }
# The file's checksum, or "absent": on a Mac without Herd its resolver must stay absent.
sum() { if [[ -e $1 ]]; then shasum -a 256 "$1" | cut -d' ' -f1; else echo absent; fi; }
# Waits up to 30 s for command $@ to succeed.
within() { local _; for _ in $(seq 1 150); do if "$@"; then return 0; fi; sleep 0.2; done; return 1; }
# The URL yard sites gives site $1.
url_of() { "$yard" sites --json | jq -r --arg n "$1" '.[] | select(.name == $n) | .url'; }

# 1. What this needs, and what must come out unchanged.
command -v jq >/dev/null || fail "jq is needed"
[[ -x $yard ]] || fail "no yard at $yard (cargo build --release)"
"$yard" status >/dev/null || fail "yardd is not running"
head="$(git -C "$repo" rev-parse --short HEAD)"
"$yard" --version | grep -q "^yardd .*($head)" \
  || fail "yardd is not built from this checkout ($head): $("$yard" --version | tr '\n' ' ')"
[[ -x $brew_prefix/opt/php@8.4/bin/php-config ]] || fail "brew's php@8.4 is not installed"
[[ ! -e $brew_prefix/opt/php@8.4-zts ]] || fail "php@8.4-zts is installed; this run installs and removes it, so remove it first"
if [[ -d $builds ]] && [[ -n "$(ls -A "$builds")" ]]; then fail "$builds holds files; move them away first"; fi
for b in 8.4-zts 8.4-e2e; do
  [[ ! -e $data/php/$b ]] || fail "$data/php/$b exists; move it away first"
done
for s in $zts $own; do
  [[ ! -e $data/sites/$s ]] || fail "$data/sites/$s already exists; move it away first"
done
zts_conf_existed=no
[[ -e $brew_prefix/etc/php/8.4-zts ]] && zts_conf_existed=yes
runtimes_existed=no
[[ -e $data/runtimes ]] && runtimes_existed=yes
work="$(mktemp -d "${TMPDIR:-/tmp}/yard-e2e-XXXXXX")"
herd_before="$(sum "$herd_resolver")"
for f in yard.toml sites.toml; do
  if [[ -f $data/$f ]]; then cp -p "$data/$f" "$work/$f.bak"; fi
done

cleanup() {
  local s f stub
  for s in $zts $own; do
    "$yard" unlink "$s" >/dev/null 2>&1 || true
    stub="$data/nginx/overrides/$s.conf"
    if [[ -f $stub && $(wc -l <"$stub") -le 1 ]] && grep -q '^# USER-OWNED' "$stub"; then rm -f "$stub"; fi
    rm -rf "${data:?}/sites/$s"
  done
  rm -f "$builds/8.4-e2e.toml"
  rmdir "$builds" 2>/dev/null || true
  if [[ $runtimes_existed == no ]]; then rmdir "$data/runtimes" 2>/dev/null || true; fi
  if [[ -e $brew_prefix/opt/php@8.4-zts ]]; then "$yard" php uninstall 8.4-zts >/dev/null 2>&1 || true; fi
  for f in yard.toml sites.toml; do
    if [[ -f $work/$f.bak ]] && ! cmp -s "$work/$f.bak" "$data/$f"; then cp -p "$work/$f.bak" "$data/$f"; fi
  done
  # Once no build is left, reconcile drops them: then their folders and brew's leftover inis go.
  sleep 3
  rm -rf "${data:?}/php/8.4-zts" "${data:?}/php/8.4-e2e"
  if [[ $zts_conf_existed == no ]]; then rm -rf "${brew_prefix:?}/etc/php/8.4-zts"; fi
}
trap 'cleanup; rm -rf "$work"' EXIT

# 2. Two projects, each a page printing what its PHP is.
for s in $zts $own; do
  mkdir -p "$work/$s"
  printf '<?php echo PHP_VERSION, " zts=", (int) PHP_ZTS;\n' >"$work/$s/index.php"
done

# 3. brew's thread-safe 8.4, its own pool.
"$yard" php install 8.4-zts >"$work/install-zts.out" 2>&1 \
  || fail "yard php install 8.4-zts failed: $(tail -n 20 "$work/install-zts.out")"
[[ -x $brew_prefix/opt/php@8.4-zts/sbin/php-fpm ]] || fail "brew left no php@8.4-zts keg"
(cd "$work/$zts" && "$yard" link "$zts" --yes >"$work/link-$zts.out" 2>&1) \
  || fail "yard link $zts failed: $(cat "$work/link-$zts.out")"
"$yard" isolate 8.4-zts --site "$zts" >/dev/null || fail "yard isolate 8.4-zts --site $zts failed"
zts_page() { curl -fsS "$(url_of "$zts")" 2>/dev/null | grep -q 'zts=1'; }
within zts_page || fail "$zts did not answer zts=1: $(curl -sS "$(url_of "$zts")" 2>&1 | head -c 300)"
pass "8.4-zts installs from brew and serves $zts with PHP_ZTS = 1"

# 4. A build of one's own: brew's php@8.4 named by a build file.
mkdir -p "$builds"
cat >"$builds/8.4-e2e.toml" <<TOML
schema = 1
name = "8.4-e2e"
description = "brew's php@8.4, standing in for a build of one's own"
[source]
kind = "path"
prefix = "$brew_prefix/opt/php@8.4"
TOML
"$yard" php install 8.4-e2e >"$work/install-own.out" 2>&1 \
  || fail "yard php install 8.4-e2e failed: $(cat "$work/install-own.out")"
grep -q 'PHP 8.4-e2e is ready' "$work/install-own.out" || fail "the check did not say it is ready: $(cat "$work/install-own.out")"
(cd "$work/$own" && "$yard" link "$own" --yes >"$work/link-$own.out" 2>&1) \
  || fail "yard link $own failed: $(cat "$work/link-$own.out")"
"$yard" isolate 8.4-e2e --site "$own" >/dev/null || fail "yard isolate 8.4-e2e --site $own failed"
own_page() { curl -fsS "$(url_of "$own")" 2>/dev/null | grep -q '^8\.4\..* zts=0'; }
within own_page || fail "$own did not serve PHP 8.4: $(curl -sS "$(url_of "$own")" 2>&1 | head -c 300)"
pass "8.4-e2e, a build file naming a prefix, is checked, installs nothing and serves $own"

# 5. What yard and doctor say about them.
list="$("$yard" php list --json)"
[[ $(jq -r '.[] | select(.version == "8.4-zts") | .kind' <<<"$list") == variant ]] || fail "php list: $list"
[[ $(jq -r '.[] | select(.version == "8.4-e2e") | .kind' <<<"$list") == path ]] || fail "php list: $list"
units="$("$yard" status --json | jq -r '.units[].name')"
for u in php-fpm-8.4-zts php-fpm-8.4-e2e; do
  grep -qx "$u" <<<"$units" || fail "no $u unit: $units"
done
pass "yard php list names both builds' kinds, and each has a pool of its own"
doctor="$("$yard" doctor --json || true)"
[[ $(jq -r '.checks[] | select(.id == "php-build:8.4-e2e") | .status' <<<"$doctor") == ok ]] \
  || fail "doctor's php-build:8.4-e2e: $(jq -c '.checks[] | select(.id | startswith("php-build"))' <<<"$doctor")"
pass "doctor's php-build:8.4-e2e is ok"
"$yard" php uninstall 8.4-e2e >"$work/uninstall-own.out" 2>&1 && fail "yard php uninstall 8.4-e2e succeeded"
grep -q 'in use\|runs\|isolated' "$work/uninstall-own.out" || fail "the uninstall refusal said: $(cat "$work/uninstall-own.out")"
pass "yard php uninstall 8.4-e2e is refused while a site runs it"

# 6. Clean up, then the configs and Herd's resolver, after.
trap 'rm -rf "$work"' EXIT
cleanup
for f in yard.toml sites.toml; do
  if [[ -f $work/$f.bak ]]; then cmp -s "$work/$f.bak" "$data/$f" || fail "$data/$f was not restored"; fi
done
pass "yard.toml and sites.toml are restored"
[[ ! -e $brew_prefix/opt/php@8.4-zts ]] || fail "php@8.4-zts is still installed"
[[ ! -e $builds/8.4-e2e.toml ]] || fail "the build file is still there"
pass "the zts keg and the build file are gone"
[[ $herd_before == "$(sum "$herd_resolver")" ]] || fail "$herd_resolver changed"
pass "$herd_resolver is unchanged"
echo "e2e-php-builds: all checks passed"
