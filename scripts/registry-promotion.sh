#!/usr/bin/env bash
set -euo pipefail

GIT=${GIT_BIN:-git}
GH=${GH_BIN:-gh}

die() {
  echo "registry promotion: $*" >&2
  exit 1
}

require_identity() {
  local id=$1 tag=$2
  [[ $id =~ ^[a-z0-9]+([.-][a-z0-9]+)*$ ]] || die "invalid extension ID: $id"
  [[ $tag == "$id"-v* ]] || die "tag $tag does not belong to extension $id"
}

prepare_pr() {
  local id=$1 tag=$2 root branch remote_ref remote_line remote_sha pr_url error_file changed=true
  require_identity "$id" "$tag"
  root=$($GIT rev-parse --show-toplevel)
  branch="registry-index/$tag"
  remote_ref="refs/heads/$branch"

  $GIT -C "$root" config user.name "shilpo-registry-publisher[bot]"
  $GIT -C "$root" config user.email "shilpo-registry-publisher[bot]@users.noreply.github.com"
  $GIT -C "$root" add index.json schema/
  if $GIT -C "$root" diff --cached --quiet; then
    echo "registry promotion: signed index is already current" >&2
    changed=false
  else
    $GIT -C "$root" commit -m "chore: update registry index for $id [skip ci]" >&2
  fi

  pr_url=$($GH pr list --base main --head "$branch" --state open \
    --json url --jq '.[0].url // empty')
  if [[ $changed == false && -z $pr_url ]]; then
    printf '%s\n' 'NO_CHANGES'
    return
  fi

  remote_line=$($GIT -C "$root" ls-remote --heads origin "$remote_ref")
  remote_sha=${remote_line%%[[:space:]]*}
  if [[ -n $remote_sha ]]; then
    $GIT -C "$root" push \
      "--force-with-lease=$remote_ref:$remote_sha" \
      origin "HEAD:$remote_ref" >&2
  else
    $GIT -C "$root" push origin "HEAD:$remote_ref" >&2
  fi

  if [[ -n $pr_url ]]; then
    printf '%s\n' "$pr_url"
    return
  fi

  error_file=$(mktemp)
  if ! pr_url=$($GH pr create --base main --head "$branch" --draft \
    --title "chore: update registry index for $id" \
    --body "Automated signed registry index update for $id ($tag). The production release must succeed before this pull request is marked ready." \
    2>"$error_file"); then
    while IFS= read -r line; do echo "$line" >&2; done <"$error_file"
    rm -f "$error_file"
    die "could not create the registry pull request. Install the scoped registry-publisher GitHub App (preferred), or explicitly allow GitHub Actions to create pull requests; then rerun the same immutable tag."
  fi
  rm -f "$error_file"
  printf '%s\n' "$pr_url"
}

publish_release() {
  local id=$1 tag=$2 dist=$3 repo package sidecar release_json file name local_digest remote_digest asset_id download
  require_identity "$id" "$tag"
  repo=${GITHUB_REPOSITORY:-}
  [[ -n $repo ]] || die "GITHUB_REPOSITORY is required"

  shopt -s nullglob
  local packages=("$dist/$id-"*.shilpo-ext)
  shopt -u nullglob
  [[ ${#packages[@]} -eq 1 ]] || die "expected exactly one packed archive for $id in $dist; found ${#packages[@]}"
  package=${packages[0]}
  sidecar="$package.sig.json"
  [[ -f $sidecar ]] || die "missing package signature sidecar: $sidecar"

  if release_json=$($GH api "repos/$repo/releases/tags/$tag" 2>/dev/null); then
    for file in "$package" "$sidecar"; do
      name=${file##*/}
      local_digest=$(sha256sum "$file" | awk '{print "sha256:" $1}')
      remote_digest=$(jq -r --arg name "$name" '.assets[] | select(.name == $name) | .digest // empty' <<<"$release_json")
      asset_id=$(jq -r --arg name "$name" '.assets[] | select(.name == $name) | .id // empty' <<<"$release_json")
      if [[ -z $asset_id ]]; then
        $GH release upload "$tag" "$file"
        continue
      fi
      if [[ -z $remote_digest ]]; then
        download=$(mktemp)
        $GH api -H 'Accept: application/octet-stream' \
          "repos/$repo/releases/assets/$asset_id" >"$download"
        remote_digest=$(sha256sum "$download" | awk '{print "sha256:" $1}')
        rm -f "$download"
      fi
      if [[ $remote_digest != "$local_digest" ]]; then
        die "release asset $name already exists with digest $remote_digest, expected $local_digest; refusing to overwrite immutable release data"
      fi
    done
  else
    $GH release create "$tag" "$package" "$sidecar" \
      --verify-tag \
      --title "$tag" \
      --notes "Automated release of $id"
  fi
}

ready_pr() {
  local pr_url=$1 is_draft
  is_draft=$($GH pr view "$pr_url" --json isDraft --jq .isDraft)
  if [[ $is_draft == true ]]; then
    $GH pr ready "$pr_url"
  else
    echo "registry promotion: $pr_url is already ready" >&2
  fi
}

case ${1:-} in
  prepare-pr)
    [[ $# -eq 3 ]] || die "usage: $0 prepare-pr EXTENSION_ID TAG"
    prepare_pr "$2" "$3"
    ;;
  publish-release)
    [[ $# -eq 4 ]] || die "usage: $0 publish-release EXTENSION_ID TAG DIST_DIR"
    publish_release "$2" "$3" "$4"
    ;;
  ready-pr)
    [[ $# -eq 2 ]] || die "usage: $0 ready-pr PR_URL"
    ready_pr "$2"
    ;;
  *) die "usage: $0 {prepare-pr|publish-release|ready-pr} ..." ;;
esac
