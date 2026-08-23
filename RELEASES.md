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
