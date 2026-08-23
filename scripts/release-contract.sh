#!/usr/bin/env bash
set -euo pipefail

ROOT=$(git rev-parse --show-toplevel)
SEMVER='[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?'

die() { echo "release contract: $*" >&2; exit 1; }

require_git_cliff() {
  command -v git-cliff >/dev/null || die "git-cliff 2.13.1 is required"
  [[ $(git cliff --version) == "git-cliff 2.13.1" ]] || die "git-cliff 2.13.1 is required"
}

require_extension() {
  local id=$1
  [[ $id =~ ^[a-z0-9]+([.-][a-z0-9]+)*$ ]] || die "invalid extension ID: $id"
  [[ -f "$ROOT/extensions/$id/extension.toml" ]] || die "unknown extension ID: $id"
}

manifest_version() {
  sed -n 's/^version *= *"\([^"]*\)".*/\1/p' "$ROOT/extensions/$1/extension.toml" | head -n 1
}

require_clean_tree() {
  git diff --quiet || die "tracked files have unstaged changes"
  git diff --cached --quiet || die "tracked files have staged changes"
  [[ -z $(git ls-files --others --exclude-standard) ]] || die "worktree has untracked files"
}

validate_tag() {
  local tag=$1 expected_id=${2:-} id version expected
  [[ $tag =~ -v$SEMVER$ ]] || die "tag must match <extension-id>-v<semver>; got $tag"
  id=${tag%-v*}
  require_extension "$id"
  [[ -z $expected_id || $id == "$expected_id" ]] || die "tag $tag does not belong to requested extension $expected_id"
  git rev-parse --verify --quiet "refs/tags/$tag^{commit}" >/dev/null || die "tag does not exist: $tag"
  git rev-parse --verify --quiet "origin/main^{commit}" >/dev/null || die "origin/main is unavailable; fetch it before validation"
  git merge-base --is-ancestor "refs/tags/$tag" origin/main || die "tag $tag is not an ancestor of origin/main"
  version=$(manifest_version "$id")
  expected="$id-v$version"
  [[ $tag == "$expected" ]] || die "tag $tag does not match $id manifest version $version"
}

generate_notes() {
  local id=$1 latest escaped_id
  require_extension "$id"
  escaped_id=${id//./\\.}
  latest=$(git tag --merged HEAD --list "$id-v*" --sort=-version:refname | head -n 1)
  if [[ -n $latest ]]; then
    git cliff --config "$ROOT/cliff.toml" --tag-pattern "^${escaped_id}-v${SEMVER}$" --include-path "extensions/$id/**/*" --strip header "$latest..HEAD"
  else
    git cliff --config "$ROOT/cliff.toml" --tag-pattern "^${escaped_id}-v${SEMVER}$" --include-path "extensions/$id/**/*" --unreleased --strip header
  fi
}

dry_run() {
  local id=$1 first second
  require_git_cliff
  first=$(mktemp); second=$(mktemp)
  trap 'rm -f "$first" "$second"' RETURN
  generate_notes "$id" >"$first"; generate_notes "$id" >"$second"
  cmp --silent "$first" "$second" || die "identical history produced different notes for $id"
  [[ -s $first ]] || die "git-cliff produced empty notes for $id"
  echo "release contract: deterministic notes verified for $id"
}

case ${1:-} in
  dry-run)
    [[ $# -eq 2 ]] || die "usage: $0 dry-run EXTENSION_ID"
    dry_run "$2"
    ;;
  validate-tag)
    [[ $# -eq 2 || $# -eq 3 ]] || die "usage: $0 validate-tag TAG [EXPECTED_EXTENSION_ID]"
    require_clean_tree; validate_tag "$2" "${3:-}"; echo "release contract: $2 is valid"
    ;;
  *) die "usage: $0 {dry-run EXTENSION_ID|validate-tag TAG}" ;;
esac
