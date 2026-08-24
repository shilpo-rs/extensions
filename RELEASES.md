# Extension release contract

The extension registry preserves its per-extension release scheme. Every directory under `extensions/` is an
independent release unit with an `<extension-id>-vX.Y.Z` tag whose version exactly matches that directory's
`extension.toml`. There is no repository-wide extension tag, and releasing one extension does not release or advance
another.

The other organization repositories also release independently: `shilpo-vX.Y.Z` names the product, `ui-vX.Y.Z` the
synchronized UI trio, and `rust-sdk-vX.Y.Z`/`typescript-sdk-vX.Y.Z` the two SDKs. Existing migrated tags remain
untouched.

## Changelog policy

Pull-request titles use Conventional Commit style; local commits need not. `git-cliff` 2.13.1 and `cliff.toml` define
the grouping. Historical unconventional commits remain under **Other changes**. Notes for an extension include only
`extensions/<extension-id>/**` and begin after the latest ancestor tag for that same extension, so interleaved tags do
not truncate its history.

Run `scripts/release-contract.sh dry-run org.shilpo.weather` (substitute any extension ID) to generate the same notes
twice and compare them byte for byte.

## Tag preflight

Update the selected `extension.toml`, merge it, and create `<extension-id>-vX.Y.Z` on that commit. The reusable release
workflow runs `scripts/release-contract.sh validate-tag "$TAG"` before building. It requires a clean tree, an existing
tag that is an ancestor of the fetched `origin/main`, a known extension directory, valid semantic-version syntax, and
an exact manifest version match. It validates only and never changes historical tags.

## Production registry publisher

The selected credential model is a repository-scoped GitHub App, not the broad `GITHUB_TOKEN` workflow switch and not
a long-lived personal access token. An organization owner must create and install a `registry-publisher` App only on
`shilpo-rs/extensions`, with repository **Contents: read and write**, **Pull requests: read and write**, and the implicit
**Metadata: read** permission. Configure its numeric App ID as the `production` environment variable
`REGISTRY_PUBLISHER_APP_ID` and its private key as the `production` environment secret
`REGISTRY_PUBLISHER_APP_PRIVATE_KEY`.

The `production` environment must require at least one signing custodian (a user or team independent of the triggering
change) as a reviewer, and administrator bypass should be disabled. The same environment owns `INDEX_SIGNING_KEY` and
`PACKAGE_SIGNING_KEY`. A repository administrator may configure the App and environment policy, but only the signing
secret owner may confirm or replace those two signing secrets. The workflow verifies every newly signed index against
the public root key compiled into Shilpo before it creates a pull request or release; a mismatch is a hard stop, never a
reason to change or weaken the pinned key.

Promotion uses a stable `registry-index/<tag>` branch and a draft pull request. A retry updates that same branch and PR.
Only after the named release exists with byte-identical assets does the workflow mark the PR ready. Existing asset
digest mismatches fail closed and are never overwritten. The workflow deliberately does not approve or merge its own
PR; normal protected-branch policy owns that transition.

If the App cannot create the PR, confirm its installation and Pull requests permission. The alternative organization
setting at **Settings → Actions → General → Workflow permissions → Allow GitHub Actions to create and approve pull
requests** is intentionally not the chosen production credential model. The failure-path test in
`tests/test_registry_promotion.sh` keeps the diagnostic actionable for installations that choose that fallback.

### Recovery after a partial publication

Do not move an existing release tag, delete/recreate a release, rotate a signing key, or replace an immutable asset as
an automated recovery step. After the App, protected-environment reviewer, and signing-key match are confirmed, merge
the repository fix, bump the affected extension manifest, and create a new matching tag on that merged commit. This is
required because tag workflows execute the workflow definition from the tagged commit; rerunning an older moved tag
cannot acquire a fix that only exists on `main`. The signed-index PR must show the new named release and pass registry
validation before a human or authorized App merges it. Finally, rerun the hermetic production-registry acceptance in
[`shilpo-rs/shilpo#308`](https://github.com/shilpo-rs/shilpo/issues/308).
