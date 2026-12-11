#!/usr/bin/env bash
# Rebuilds crates/feeds/data/catalog.json.gz, the transit feed catalogue that
# is compiled into NetWeevil. For maintainers; users run
# `netweevil transit catalog update`.
#
#   scripts/build_feed_catalog.sh [--transitous <commit>] [--atlas <commit>] [--sources <dir>]
#
# Without commits it takes the newest ones. With --sources it keeps the four
# downloads in that directory and reuses those that are there. The same
# sources give the same bytes. Only feed files are read from the archives.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
transitous="refs/heads/main"
atlas="refs/heads/main"
sources=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --transitous) transitous="$2"; shift 2 ;;
    --atlas) atlas="$2"; shift 2 ;;
    --sources) sources="$2"; shift 2 ;;
    *) sed -n '2,12p' "$0"; exit 2 ;;
  esac
done
if [[ -z "$sources" ]]; then
  sources="$(mktemp -d)"
  trap 'rm -rf "$sources"' EXIT
fi
mkdir -p "$sources"

version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -n 1)"
agent="netweevil/$version (+https://github.com/elqniemi/netweevil)"
get() { # file url; keeps the date of the server on the file
  [[ -s "$sources/$1" ]] && return
  curl -fsSL --retry 3 -R -A "$agent" -o "$sources/$1.part" "$2"
  mv "$sources/$1.part" "$sources/$1"
}
get transitous.tar.gz "https://codeload.github.com/public-transport/transitous/tar.gz/$transitous"
get atlas.tar.gz "https://codeload.github.com/transitland/transitland-atlas/tar.gz/$atlas"
get feeds_v2.csv "https://files.mobilitydatabase.org/feeds_v2.csv"
get license.json "https://api.transitous.org/gtfs/license.json"
day() { TZ=UTC date -r "$sources/$1" +%Y-%m-%d; }

cd "$root"
cargo run --quiet -p netweevil-feeds --example build_catalog -- \
  --transitous "$sources/transitous.tar.gz" \
  --atlas "$sources/atlas.tar.gz" \
  --mobility-database "$sources/feeds_v2.csv" \
  --mobility-database-date "$(day feeds_v2.csv)" \
  --licenses "$sources/license.json" \
  --licenses-date "$(day license.json)" \
  --out crates/feeds/data/catalog.json.gz
