# Releasing Ferric

Releases are automatic. You pick the version bump with a PR label and write
the release notes in the PR description; CI does the rest.

## The flow

```
feature PR ──merge──▶ dev ──▶ v0.2.0-rc.1   pre-release, image :edge
feature PR ──merge──▶ dev ──▶ v0.2.0-rc.2
dev ──────── merge ─▶ main ─▶ v0.2.0        stable release, images :latest :0.2 :0.2.0
```

1. **Branch from `dev` and open a PR into `dev`** with one version label:
   `semver-major`, `semver-minor` or `semver-patch`. No label means merging
   won't cut a release (fine for chores, CI and docs).
2. **Fill in "Release notes"** in the PR description. The *PR release notes*
   check previews how the entry will look.
3. **Merge.** A pre-release tag `vX.Y.Z-rc.N` is created and the Release
   workflow builds the Docker image (`:edge`) and a GitHub pre-release.
4. **When dev is ready, open a PR from `dev` into `main`** (no label needed)
   and merge it. The pending version is released as stable `vX.Y.Z`. That
   PR's "Release notes" become the release's introduction.

Hotfix: a PR straight into `main` with `semver-patch` releases `vX.Y.(Z+1)`.
Merge `main` back into `dev` afterwards.

## Labels that shape the notes

| Label | Effect |
| --- | --- |
| `highlight` | Shown in full under **Highlights** at the top. |
| `breaking` / major | **Breaking changes** |
| `feature`, `enhancement` / minor | **New** |
| `bug`, `fix` / patch | **Fixes** |
| `security`, `performance`, `documentation` | Their own sections |
| `chore`, `dependencies`, `refactor`, `test`, `ci`, `build` | Folded into **Maintenance** |
| `skip-changelog` | Left out |

Anything in a PR's **Upgrade notes** section is collected under
**Before you upgrade** at the top of the release.

## What each release publishes

- `ghcr.io/<owner>/ferric` for linux/amd64, tagged with the version, `X.Y`
  and `:latest` (stable) or `:edge` (pre-release). The repo is private, so
  the image is too: `docker login ghcr.io` with a token that has
  `read:packages` before pulling.
- A GitHub release with generated notes.

The version shown by the server comes from the tag: release builds stamp it
into `Cargo.toml` first. The version committed in `Cargo.toml` is only used
for local builds.

## How it's wired

- `auto-tag-release.yml` runs on every push to `dev`/`main`, finds the merged
  PR, works out the next tag (`.github/scripts/next_version.py`), pushes it
  and starts `release.yml`. No personal access token is needed.
- Branches are deleted automatically after their PR is merged.
- Dependabot only opens **security** PRs (labelled `security` +
  `semver-patch`). Routine version updates are off.

## Trying the notes locally

```sh
python3 .github/scripts/release_notes.py --repo <owner>/ferric --tag v0.2.0
python3 .github/scripts/release_notes.py --repo <owner>/ferric --pr 12
```
