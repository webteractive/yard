#!/usr/bin/env bash
# Checks notices.sh against this checkout: what the shipped binaries link is named with its
# license text, what only tests or build scripts use is not, and nothing from this Mac (a home
# path, the username) reaches the file. It needs the crates and Go modules already fetched (any
# earlier build did that) and reaches no network.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
failures=0
out="$tmp/THIRD-PARTY-NOTICES.txt"

pass() { echo "PASS  $1"; }
failed() { echo "FAIL  $1"; failures=$((failures + 1)); }
has() { # has <name> <fixed text>
  if grep -qF -- "$2" "$out"; then pass "$1"; else failed "$1: no '$2'"; fi
}
lacks() { # lacks <name> <fixed text>
  if grep -qF -- "$2" "$out"; then failed "$1: '$2' is there"; else pass "$1"; fi
}

if scripts/notices.sh "$out" >"$tmp/log" 2>&1; then pass runs; else failed "runs: $(tail -5 "$tmp/log")"; fi
if [[ -s "$out" ]]; then
  has names_yard_itself "Yard is distributed under the MIT License"
  has a_root_crate "security-framework 3.7.0"
  has an_app_crate "gpui "
  has tailscale "tailscale.com v1.106.3"
  has the_go_standard_library "Go standard library"
  # Each workspace's toolchain links its own standard library into what it builds.
  has the_root_rust_standard_library "Rust standard library $(rustc --version | cut -d' ' -f2) "
  has the_app_rust_standard_library "Rust standard library $(cd app && rustc --version | cut -d' ' -f2) "
  has the_rust_standard_library_text "Copyright notices for The Rust Standard Library"
  has a_license_text "Permission is hereby granted, free of charge"
  has the_bsd_text "Redistribution and use in source and binary forms"
  lacks no_test_only_crate "insta 1."
  lacks no_test_only_crate_either "assert_cmd "
  # Brew's Go keeps LICENSE beside libexec, not in GOROOT.
  if sed -n '/carry no license file/,$p' "$out" | grep -qF "Go standard library"; then
    failed "the_go_standard_library_has_its_text: listed without one"
  else
    pass the_go_standard_library_has_its_text
  fi
  lacks no_home "$HOME"
  lacks no_username "/$(id -un)/"
else
  failed "writes $out"
fi

echo
if [[ "$failures" -gt 0 ]]; then echo "$failures failed"; exit 1; fi
echo "all passed"
