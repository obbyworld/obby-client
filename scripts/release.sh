#!/usr/bin/env bash
# Release main as the next patch, minor or major version.
#
# It checks everything here, pushes main, waits until GitHub has checked it too, and only then
# commits the version and pushes its tag, which publishes. A failure leaves nothing behind, so fix it
# and run this again.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

fail() {
  echo "error: $1" >&2
  exit 1
}

require_untouched_main() {
  [[ "$(git branch --show-current)" == main ]] || fail "switch to main first"
  [[ -z "$(git status --porcelain)" ]] || fail "commit or stash your changes first"
}

wait_until_green() {
  gh run watch "$1" --exit-status --interval 30 >/dev/null ||
    fail "this run is not green: $(gh run view "$1" --json url --jq .url)"
}

require_untouched_main
git fetch --quiet origin main
git merge-base --is-ancestor origin/main HEAD || fail "pull first, origin has commits you lack"

current=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)
IFS=. read -r major minor patch <<<"$current"
case "${1:-}" in
  major) new="$((major + 1)).0.0" ;;
  minor) new="$major.$((minor + 1)).0" ;;
  patch) new="$major.$minor.$((patch + 1))" ;;
  *) fail "say patch, minor or major" ;;
esac
for changelog in CHANGELOG.md bindings/obby-dart/CHANGELOG.md; do
  grep -qx "## $new" "$changelog" || fail "write what changed under '## $new' in $changelog first"
done

make ci
checked=$(git rev-parse HEAD)
git push origin main

echo "waiting for GitHub to check $checked"
until ci=$(gh run list --workflow ci.yml --branch main --commit "$checked" --json databaseId \
  --jq '.[0].databaseId // empty') && [[ -n "$ci" ]]; do
  sleep 5
done
wait_until_green "$ci"
# this one only runs when a file it builds from changed, so its last run counts for this commit too
wait_until_green "$(gh run list --workflow libraries.yml --branch main --limit 1 --json databaseId \
  --jq '.[0].databaseId')"

require_untouched_main
[[ "$(git rev-parse HEAD)" == "$checked" ]] || fail "main moved while we waited"

undo() {
  git tag --delete "v$new" 2>/dev/null || true
  git reset --quiet --hard "$checked"
}
trap undo EXIT
# obby-proto and obby-client name their own version as well, which `cargo publish` needs
CURRENT="$current" NEW="$new" perl -pi -e \
  's/version = "\Q$ENV{CURRENT}\E"/version = "$ENV{NEW}"/ if /^(version|obby-proto|obby-client) = /' \
  Cargo.toml
NEW="$new" perl -pi -e 's/^version: .*/version: $ENV{NEW}/' bindings/obby-dart/pubspec.yaml
cargo update --quiet --workspace
git commit --quiet --all --message "release v$new"
git tag --annotate "v$new" --message "v$new"
git push --atomic origin main "v$new"
trap - EXIT

echo "released v$new"
