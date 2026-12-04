#!/usr/bin/env bash
# yard share end-to-end check on a real Mac (sharing spec §10), after e2e-m1.sh passes.
#
# Shares a scratch PHP site on the tailnet as its own device, waits for the maintainer to sign it
# in (yard share prints the link and opens it in a terminal; elsewhere the script opens it),
# then curls its https URL from this Mac and checks
# what PHP was told: HTTPS on, a tailnet visitor address and the device's ts.net host. It checks
# that no new TCP listener appeared outside loopback and that public DNS does not resolve the
# name, then unshares and checks the Keychain item and the state directory are gone. A visit from
# another device (a phone) is the maintainer's manual step.
#
# Needs: yardd running and built from this checkout (its yard-tailnet beside it), this Mac on a
# tailnet through the Tailscale app (for the curl), MagicDNS and HTTPS certificates on in the
# tailnet's admin console, jq, dig, and the network. Installs nothing. Ask the maintainer first: it
# makes a tailnet device, which signs in to his account.
#
# It refuses to start while any site is shared. sites.toml and ports.toml are backed up and put
# back if they differ, the scratch site's override stub is removed, and Herd's resolver must come
# out unchanged.
set -euo pipefail
unset YARD_ROOT

repo="$(cd "$(dirname "$0")/.." && pwd)"
yard="${YARD:-$repo/target/release/yard}"
fixtures="$repo/tests/fixtures/e2e"
data="$HOME/.yard"
herd_resolver=/etc/resolver/test
site="yard-e2e-share"

fail() { echo "FAIL $*" >&2; exit 1; }
pass() { echo "ok   $*"; }
# The file's checksum, or "absent": on a Mac without Herd its resolver must stay absent.
sum() { if [[ -e $1 ]]; then shasum -a 256 "$1" | cut -d' ' -f1; else echo absent; fi; }
# TCP listeners on anything but loopback, as "<command> <address>", sorted.
outside_listeners() {
  lsof -nP -iTCP -sTCP:LISTEN 2>/dev/null | awk 'NR > 1 { print $1, $9 }' \
    | grep -v -e ' 127\.0\.0\.1:' -e ' \[::1\]:' | sort -u
}

# 1. What this needs, before anything is touched.
[[ -x $yard ]] || fail "$yard is not built; run cargo build --release"
command -v jq >/dev/null || fail "jq is not installed (brew install jq)"
command -v dig >/dev/null || fail "dig is not available"
"$yard" status --json >/dev/null 2>&1 || fail "yardd is not running; run yard start and scripts/e2e-m1.sh first"
head="$(git -C "$repo" rev-parse --short HEAD)"
"$yard" --version | grep -q "^yardd .*($head" \
  || fail "yardd is not built from this checkout ($head): $("$yard" --version | tr '\n' ' ')"
tailscale="$(command -v tailscale || echo /Applications/Tailscale.app/Contents/MacOS/Tailscale)"
[[ -x $tailscale ]] || fail "the Tailscale app is not installed; this Mac must be on the tailnet to visit the share"
"$tailscale" status >/dev/null 2>&1 || fail "this Mac is not on a tailnet (tailscale status failed)"
[[ $("$yard" shares --json | jq 'length') == 0 ]] || fail "a site is already shared; run this with none"
if "$yard" sites --json | jq -e --arg n "$site" '.[] | select(.name == $n)' >/dev/null; then
  fail "a site named $site already exists"
fi
pass "yardd is built from $head, and this Mac is on a tailnet"

resolver_before="$(sum "$herd_resolver")"
listeners_before="$(outside_listeners)"
work="$(mktemp -d "${TMPDIR:-/tmp}/yard-e2e-XXXXXX")"
for f in sites.toml ports.toml; do
  if [[ -f $data/$f ]]; then cp -p "$data/$f" "$work/$f.bak"; fi
done

cleanup() {
  local stub f
  "$yard" unshare "$site" >/dev/null 2>&1 || true
  "$yard" unlink "$site" >/dev/null 2>&1 || true
  stub="$data/nginx/overrides/$site.conf"
  if [[ -f $stub ]] && ! grep -qv '^#' "$stub"; then rm -f "$stub"; fi
  for f in sites.toml ports.toml; do
    if [[ -f $work/$f.bak ]]; then
      cmp -s "$work/$f.bak" "$data/$f" || cp -p "$work/$f.bak" "$data/$f"
    fi
  done
  rm -rf "$work"
}
trap cleanup EXIT

# 2. A scratch project, outside ~/Herd, whose page shows what PHP was told about the request.
cp -R "$fixtures/hello-php" "$work/$site"
cat >"$work/$site/public/index.php" <<'PHP'
<?php
echo "site=yard-e2e-share\n";
echo "https=", $_SERVER['HTTPS'] ?? '', "\n";
echo "host=", $_SERVER['HTTP_HOST'] ?? '', "\n";
echo "addr=", $_SERVER['REMOTE_ADDR'] ?? '', "\n";
PHP
(cd "$work/$site" && "$yard" link "$site" >/dev/null) || fail "yard link $site failed"
pass "linked $site"

# 3. Share it. yard share prints the sign-in link, opens it, and waits until the device runs.
echo "---- sign the device in when your browser opens (yard share waits up to 10 minutes) ----"
# yard share opens the link only in a terminal; run otherwise (an agent's shell, a pipe), the
# script opens it once itself, as soon as yardd has it, and never prints it.
"$yard" share "$site" &
share_pid=$!
opened=""
while kill -0 "$share_pid" 2>/dev/null; do
  if [[ -z $opened && ! -t 1 ]]; then
    link="$("$yard" shares --json 2>/dev/null | jq -r --arg s "$site" '.[] | select(.site == $s) | .login_url // empty')"
    if [[ $link == https://login.tailscale.com/* ]]; then
      /usr/bin/open "$link" && opened=1 && echo "---- opened the sign-in page in your browser ----"
    fi
  fi
  sleep 1
done
wait "$share_pid" || fail "yard share $site failed"
info="$("$yard" shares --json | jq -c --arg s "$site" '.[] | select(.site == $s)')"
[[ $(jq -r '.state' <<<"$info") == running ]] || fail "the share is not running: $info"
url="$(jq -r '.url' <<<"$info")"
dns="$(jq -r '.dns_name' <<<"$info")"
device="$(jq -r '.device' <<<"$info")"
[[ $url == "https://$dns/" && $dns == *.ts.net ]] || fail "the share's URL is not its ts.net name: $info"
[[ $device != *"$site"* ]] || fail "the generated device name $device names the site"
pass "shared $site as $device at $url"

# 4. Visit it from this Mac over the tailnet: a real certificate, HTTPS on, a tailnet address.
page=""
for _ in $(seq 1 30); do
  page="$(curl -sf --max-time 10 "$url" || true)"
  [[ -n $page ]] && break
  sleep 2
done
[[ $page == *"site=yard-e2e-share"* ]] || fail "$url did not serve the site: $page"
grep -qx 'https=on' <<<"$page" || fail "PHP did not see HTTPS: $page"
grep -qx "host=$dns" <<<"$page" || fail "PHP did not see the device's host: $page"
addr="$(sed -n 's/^addr=//p' <<<"$page")"
[[ $addr == 100.* || $addr == fd7a:* ]] || fail "PHP saw $addr, not a tailnet address"
code="$(curl -s -o /dev/null -w '%{http_code} %{redirect_url}' --max-time 10 "http://$dns/a?b")"
[[ $code == "308 https://$dns/a?b" ]] || fail "port 80 answered '$code', not a redirect to https"
pass "curl over the tailnet: HTTPS on, visitor $addr, host $dns, port 80 redirects"

# 5. Nothing new on the Mac's own interfaces, and the name is not in public DNS.
listeners_after="$(outside_listeners)"
new="$(comm -13 <(echo "$listeners_before") <(echo "$listeners_after"))"
[[ -z $new ]] || fail "new TCP listeners outside loopback: $new"
[[ -z $(dig +short @1.1.1.1 "$dns") ]] || fail "public DNS resolves $dns"
pass "no new TCP listener outside loopback, and 1.1.1.1 does not resolve $dns"

# 6. Unshare: signed out, and its key and state directory are gone.
"$yard" unshare "$site" | tee "$work/unshare.txt"
grep -q "signed out" "$work/unshare.txt" || echo "note: the device was not signed out; remove $device under Machines in the admin console"
[[ $("$yard" shares --json | jq 'length') == 0 ]] || fail "yard shares still lists a share"
set +e
security find-generic-password -s dev.more.yard.tailnet -a "$site" >/dev/null 2>&1
found=$?
set -e
[[ $found == 44 ]] || fail "the Keychain item for $site is still there (security exited $found)"
[[ ! -e $data/tailnet/$site ]] || fail "$data/tailnet/$site is still there"
pass "unshared: the Keychain item and $data/tailnet/$site are gone"

[[ $(sum "$herd_resolver") == "$resolver_before" ]] || fail "Herd's resolver changed"
pass "Herd's resolver is unchanged"
echo "all checks passed. The visit from another device is yours: yard share a site and open its URL on your phone."
