#!/usr/bin/env bash
set -euo pipefail

ROOT=$(git rev-parse --show-toplevel)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/bin" "$TMP/repo/schema"
touch "$TMP/repo/index.json"

cat >"$TMP/bin/git" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
printf 'git %s\n' "$*" >>"$MOCK_LOG"
if [[ ${1:-} == rev-parse && ${2:-} == --show-toplevel ]]; then
  printf '%s\n' "$MOCK_ROOT"
elif [[ $* == *'diff --cached --quiet'* ]]; then
  [[ ${MOCK_INDEX_CURRENT:-false} == true ]] || exit 1
elif [[ $* == *'ls-remote --heads'* ]]; then
  printf '%s\trefs/heads/registry-index/org.shilpo.weather-v1.0.0\n' "${MOCK_REMOTE_SHA:-abc123}"
fi
MOCK

cat >"$TMP/bin/gh" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
printf 'gh %s\n' "$*" >>"$MOCK_LOG"
if [[ ${1:-} == pr && ${2:-} == list ]]; then
  if [[ ${MOCK_GH_MODE:-} == existing ]]; then
    printf '%s\n' 'https://github.com/shilpo-rs/extensions/pull/42'
  fi
elif [[ ${1:-} == pr && ${2:-} == create ]]; then
  if [[ ${MOCK_GH_MODE:-} == denied ]]; then
    echo 'GraphQL: GitHub Actions is not permitted to create or approve pull requests' >&2
    exit 1
  fi
  printf '%s\n' 'https://github.com/shilpo-rs/extensions/pull/43'
elif [[ ${1:-} == api ]]; then
  printf '%s\n' "${MOCK_RELEASE_JSON:?}"
fi
MOCK
chmod +x "$TMP/bin/git" "$TMP/bin/gh"

export PATH="$TMP/bin:$PATH"
export MOCK_ROOT="$TMP/repo"
export MOCK_LOG="$TMP/calls.log"

export MOCK_GH_MODE=denied
if output=$("$ROOT/scripts/registry-promotion.sh" prepare-pr org.shilpo.weather org.shilpo.weather-v1.0.0 2>&1); then
  echo 'expected prepare-pr to fail when Actions cannot create pull requests' >&2
  exit 1
fi
grep -q 'GitHub App' <<<"$output"
grep -q 'not permitted to create or approve pull requests' <<<"$output"
! grep -q 'gh release' "$MOCK_LOG"
! grep -q 'gh pr merge' "$MOCK_LOG"

: >"$MOCK_LOG"
export MOCK_GH_MODE=existing
output=$("$ROOT/scripts/registry-promotion.sh" prepare-pr org.shilpo.weather org.shilpo.weather-v1.0.0)
[[ $output == 'https://github.com/shilpo-rs/extensions/pull/42' ]]
grep -q 'registry-index/org.shilpo.weather-v1.0.0' "$MOCK_LOG"
! grep -q 'gh pr create' "$MOCK_LOG"
! grep -q 'gh pr merge' "$MOCK_LOG"

: >"$MOCK_LOG"
export MOCK_GH_MODE=none
export MOCK_INDEX_CURRENT=true
output=$("$ROOT/scripts/registry-promotion.sh" prepare-pr org.shilpo.weather org.shilpo.weather-v1.0.0)
[[ $output == 'NO_CHANGES' ]]
! grep -q 'git .* push ' "$MOCK_LOG"
! grep -q 'gh pr create' "$MOCK_LOG"
unset MOCK_INDEX_CURRENT

: >"$MOCK_LOG"
mkdir -p "$TMP/dist"
printf 'package' >"$TMP/dist/org.shilpo.weather-1.0.0.shilpo-ext"
printf 'signature' >"$TMP/dist/org.shilpo.weather-1.0.0.shilpo-ext.sig.json"
export GITHUB_REPOSITORY=shilpo-rs/extensions
export MOCK_RELEASE_JSON='{"assets":[{"id":123,"name":"org.shilpo.weather-1.0.0.shilpo-ext","digest":"sha256:wrong"}]}'
if output=$("$ROOT/scripts/registry-promotion.sh" publish-release \
  org.shilpo.weather org.shilpo.weather-v1.0.0 "$TMP/dist" 2>&1); then
  echo 'expected immutable release digest mismatch to fail' >&2
  exit 1
fi
grep -q 'refusing to overwrite immutable release data' <<<"$output"
! grep -q 'gh release upload' "$MOCK_LOG"
! grep -q 'gh release create' "$MOCK_LOG"

workflow="$ROOT/.github/workflows/release-extension.yml"
grep -q 'actions/create-github-app-token@fee1f7d63c2ff003460e3d139729b119787bc349' "$workflow"
grep -q -- '-- verify-index' "$workflow"
! grep -q 'gh pr merge' "$workflow"
prepare_line=$(grep -n 'name: Prepare draft signed-index PR' "$workflow" | cut -d: -f1)
publish_line=$(grep -n 'name: Publish or verify immutable GitHub Release' "$workflow" | cut -d: -f1)
[[ $prepare_line -lt $publish_line ]]

echo 'registry promotion tests passed'
