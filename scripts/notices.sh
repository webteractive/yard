#!/usr/bin/env bash
# Writes THIRD-PARTY-NOTICES.txt for a release: Yard's own license, then every crate the shipped
# binaries link (the root workspace's and Yard.app's, normal dependencies only: no dev or
# build-only ones) with each toolchain's Rust standard library, and every Go module yard-tailnet
# links, with Go's standard library. Each
# license text found beside a package is printed once, under the packages that carry it; a
# package with no license file is listed with its license and repository. It reads the crates
# and Go modules a build already fetched and reaches no network.
#
#   scripts/notices.sh <out>
#
# bundle.sh --release puts the file in Yard.app's Contents/Resources. It refuses to leave a file
# that names this Mac's home or user.
set -euo pipefail

out="${1:?usage: notices.sh <out>}"
root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
found="$work/found"    # label <TAB> license file
bare="$work/bare"      # label <TAB> license <TAB> repository
: >"$found"
: >"$bare"

# The files that hold a package's license, beside its manifest.
license_files() {
  find "$1" -maxdepth 1 -type f \( -iname 'LICENSE*' -o -iname 'LICENCE*' -o -iname 'COPYING*' \
    -o -iname 'NOTICE*' -o -iname 'COPYRIGHT*' -o -iname 'UNLICENSE*' \) 2>/dev/null | sort || true
}

# Fields are split on the unit separator: read joins runs of tabs, which loses an empty field.
US=$'\x1f'

# Every package a workspace's members reach through normal dependencies, members left out.
shipped_crates() { # shipped_crates <workspace dir>
  (cd "$1" && cargo metadata --format-version 1 --locked --offline --filter-platform aarch64-apple-darwin) |
    jq -r '
      .workspace_members as $ws
      | (.resolve.nodes
         | map({key: .id, value: [.deps[] | select(any(.dep_kinds[]; .kind == null)) | .pkg]})
         | from_entries) as $deps
      | ({todo: $ws, seen: {}}
         | until(.todo | length == 0;
             .todo[0] as $x | .todo |= .[1:]
             | if .seen[$x] then . else .seen[$x] = true | .todo += $deps[$x] end)
         | .seen) as $reached
      | .packages[]
      | select($reached[.id] and (.id as $id | $ws | index($id) | not))
      | [.name, .version, (.license // "see its license file"), (.repository // ""),
         (.manifest_path | sub("/Cargo.toml$"; "")), .source // ""]
      | join("\u001f")'
}

add_crates() { # add_crates <workspace dir>
  local name version license repo dir source files up
  while IFS="$US" read -r name version license repo dir source; do
    files="$(license_files "$dir")"
    # A crate from a git checkout (GPUI's) keeps its license at the checkout's root.
    up="$dir"
    while [[ -z "$files" && "$source" == git+* && "$up" != / && ! -e "$up/.git" ]]; do
      up="$(dirname "$up")"
      files="$(license_files "$up")"
    done
    record "$name $version ($license)" "$license" "$repo" "$files"
  done < <(shipped_crates "$1")
}

record() { # record <label> <license> <repository> <files, one per line>
  if [[ -z "$4" ]]; then
    printf '%s\t%s\t%s\n' "$1" "$2" "$3" >>"$bare"
  else
    while IFS= read -r f; do printf '%s\t%s\n' "$1" "$f" >>"$found"; done <<<"$4"
  fi
}

# Rust's standard library, linked into every binary a workspace builds, under the notice its
# toolchain carries (HTML only, so it is read as text).
add_rust_std() { # add_rust_std <workspace dir>
  local version notice text
  version="$(cd "$1" && rustc --version | cut -d' ' -f2)"
  notice="$(cd "$1" && rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html"
  [[ -f "$notice" ]] || { echo "notices.sh: Rust $version has no COPYRIGHT-library.html" >&2; exit 1; }
  text="$work/rust-std-$version.txt"
  textutil -convert txt -stdout "$notice" >"$text"
  record "Rust standard library $version (Apache-2.0 OR MIT)" "Apache-2.0 OR MIT" "https://www.rust-lang.org" "$text"
}

add_crates "$root"
add_crates "$root/app"
add_rust_std "$root"
add_rust_std "$root/app"

go_dir="$root/crates/yard-tailnet/go"
tags="$(sed -nE 's/.*const TAGS: &str = "([^"]+)".*/\1/p' "$root/crates/yard-tailnet/build.rs")"
[[ -n "$tags" ]] || { echo "notices.sh: cannot read yard-tailnet's Go build tags" >&2; exit 1; }
while IFS="$US" read -r path version dir; do
  [[ -n "$version" ]] || continue # the binding itself, which is Yard's
  record "$path $version (Go module)" "" "https://$path" "$(license_files "$dir")"
done < <(cd "$go_dir" && CGO_ENABLED=1 GOTOOLCHAIN=local GOFLAGS=-mod=readonly \
  go list -deps -tags "$tags" -f '{{with .Module}}{{.Path}}{{"\x1f"}}{{.Version}}{{"\x1f"}}{{.Dir}}{{end}}' . | sort -u)
goroot="$(cd "$go_dir" && GOTOOLCHAIN=local go env GOROOT)"
go_version="$(cd "$go_dir" && GOTOOLCHAIN=local go env GOVERSION)"
# Brew's Go keeps LICENSE in the keg, one above GOROOT; PATENTS stays in GOROOT.
go_files="$(license_files "$goroot")"
grep -q '/LICENSE$' <<<"$go_files" || go_files="$(license_files "$(dirname "$goroot")")"$'\n'"$go_files"
[[ -f "$goroot/PATENTS" ]] && go_files="$go_files"$'\n'"$goroot/PATENTS"
record "Go standard library $go_version (BSD-3-Clause)" "BSD-3-Clause" "https://go.dev" \
  "$(sed '/^$/d' <<<"$go_files")"

version="$(cd "$root" && cargo metadata --no-deps --format-version 1 --offline |
  jq -r '[.packages[] | select(.name == "yard-cli") | .version][0]')"
{
  echo "Third-party notices for Yard $version"
  echo
  echo "Yard is distributed under the MIT License, below. Its programs (Yard.app, yard, yardd,"
  echo "yard-helper, yard-shim and yard-tailnet) include the software listed after it, each under"
  echo "its own license, whose text follows the packages that carry it."
  echo
  cat "$root/LICENSE"
  # One section per distinct text, naming every package that carries it.
  while IFS= read -r f; do
    printf '%s\t%s\n' "$(shasum -a 256 "$f" | cut -d' ' -f1)" "$f"
  done < <(cut -f2 "$found" | sort -u) >"$work/hashes"
  join -t $'\t' -1 2 -2 2 <(sort -t $'\t' -k2,2 "$found") <(sort -t $'\t' -k2,2 "$work/hashes") |
    awk -F'\t' '{print $3 "\t" $2 "\t" $1}' | sort -t $'\t' -k1,1 -k2,2 >"$work/by-hash"
  while IFS= read -r hash; do
    echo
    echo "================================================================================"
    grep "^$hash"$'\t' "$work/by-hash" | cut -f2 | sort -u
    echo "--------------------------------------------------------------------------------"
    cat "$(grep -m1 "^$hash"$'\t' "$work/by-hash" | cut -f3)"
  done < <(cut -f1 "$work/by-hash" | sort -u)
  if [[ -s "$bare" ]]; then
    echo
    echo "================================================================================"
    echo "These carry no license file in their published source; each is under the license it"
    echo "names, at its repository:"
    echo
    sort -u "$bare" | awk -F'\t' '{print $1 (length($3) ? "  " $3 : "")}'
  fi
} >"$out.tmp"

if grep -qF -- "$HOME" "$out.tmp" || grep -qF -- "/$(id -un)/" "$out.tmp"; then
  rm -f "$out.tmp"
  echo "notices.sh: the notices name this Mac's home or user; nothing written" >&2
  exit 1
fi
mv "$out.tmp" "$out"
echo "$out: $(sort -u "$found" | cut -f1 | sort -u | wc -l | tr -d ' ') packages with license text, $(sort -u "$bare" | wc -l | tr -d ' ') without"
