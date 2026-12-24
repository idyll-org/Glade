#!/usr/bin/env bash
# What has to hold before a version of this repository is released. The same
# file in every idyll-org repository; it finds the version where each keeps it.
#
#   checks.sh new TAG      cut-release.yml, before it makes TAG: TAG is not
#                          there yet, and the run is on the default branch
#   checks.sh tagged TAG   release.yml, before it publishes TAG: the run is
#                          on TAG
#
# Both then check that TAG is `v` and the version the repository says it is,
# that the commit ($GITHUB_SHA) is on the default branch, that no release of
# TAG is there already (a version is published once, and a fix is the next
# version), and that `ci` passed on the commit. A `ci` still queued or running
# is waited for -- a macOS job waits for a runner as long as it takes, up to
# about five and a half hours -- and a job GitHub never gave a runner (one
# cancelled before any step ran, as a macOS job is when the organization's
# Macs are all busy) does not count as failed, as Glade's, Silo's and
# idyllup's releases already treat it. A job that ran and failed stops the
# release: fix it, or re-run `ci`, then start again.
#
# Writes `version=` and `name=` to $GITHUB_OUTPUT when there is one.
#
# Needs GH_TOKEN (reading the repository and its Actions runs), and
# GITHUB_REPOSITORY, GITHUB_SHA and GITHUB_REF, which Actions sets.

set -euo pipefail

mode=${1:?usage: checks.sh new|tagged TAG}
tag=${2:?usage: checks.sh new|tagged TAG}
repo=$GITHUB_REPOSITORY
sha=$GITHUB_SHA

fail() {
  echo "::error::$*" >&2
  exit 1
}

# The first `key = "value"` in a TOML file's [section].
field() {
  awk -v section="[$2]" -v key="$3" -F'"' '
    /^\[/ { inside = ($0 == section) }
    inside && $0 ~ ("^" key "[ \t]*=") { print $2; exit }
  ' "$1"
}

# Where each kind of repository keeps its version: an Idyll package's
# Idyll.toml, the Idyll driver's crate, a Cargo workspace, or one crate.
if [ -f Idyll.toml ]; then
  manifest=Idyll.toml
  version=$(field Idyll.toml package version)
  name=$(field Idyll.toml package name)
elif [ -f idyll-driver/Cargo.toml ]; then
  manifest=idyll-driver/Cargo.toml
  version=$(field idyll-driver/Cargo.toml package version)
  name=idyll
elif [ -n "$(field Cargo.toml workspace.package version)" ]; then
  manifest=Cargo.toml
  version=$(field Cargo.toml workspace.package version)
  name=${repo#*/}
  name=${name,,}
else
  manifest=Cargo.toml
  version=$(field Cargo.toml package version)
  name=$(field Cargo.toml package name)
fi
[ -n "$version" ] || fail "no version in $manifest"
echo "$manifest says $name $version"

[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] ||
  fail "$tag is not a version's tag, like v0.2.1"
[ "$tag" = "v$version" ] ||
  fail "$tag is not $manifest's version, $version: set the version there in a pull request first, and release it once that has merged"

default=$(gh api "repos/$repo" --jq .default_branch)

case "$mode" in
  new)
    [ "${GITHUB_REF:-}" = "refs/heads/$default" ] ||
      fail "run this on $default (it ran on ${GITHUB_REF:-nothing}): a version is cut from $default"
    if gh api "repos/$repo/git/ref/tags/$tag" >/dev/null 2>&1; then
      fail "the tag $tag is there already: a version's tag does not move. Set the next version in $manifest"
    fi
    ;;
  tagged)
    [ "${GITHUB_REF:-}" = "refs/tags/$tag" ] ||
      fail "run this on the tag $tag (it ran on ${GITHUB_REF:-nothing})"
    ;;
  *) fail "checks.sh: no mode $mode" ;;
esac

# On the default branch: the commit is there, or behind it.
status=$(gh api "repos/$repo/compare/$default...$sha" --jq .status)
case "$status" in
  identical | behind) ;;
  *) fail "$sha is not on $default ($status): a version is cut from $default" ;;
esac

if gh release view "$tag" --repo "$repo" >/dev/null 2>&1; then
  fail "$tag is released already: a version is published once. Set the next version in $manifest"
fi

# `ci` on the commit: passed, passed-no-runner, running, failed or none.
ci_state() {
  local runs id status conclusion bad running=no
  # A call that fails is made again on the next turn, as for a run still going.
  runs=$(gh api "repos/$repo/actions/workflows/ci.yml/runs?head_sha=$sha&per_page=100" \
    --jq '.workflow_runs[] | "\(.id) \(.status) \(.conclusion // "-")"') || { echo running; return; }
  [ -n "$runs" ] || { echo none; return; }
  while read -r id status conclusion; do
    [ "$conclusion" = success ] && { echo passed; return; }
    if [ "$status" != completed ]; then
      running=yes
      continue
    fi
    bad=$(gh api "repos/$repo/actions/runs/$id/jobs?per_page=100" \
      --jq '[.jobs[] | select(.conclusion != "success" and .conclusion != "skipped" and ((.conclusion == "cancelled" and (.steps | length) == 0) | not)) | .name] | join(", ")') || { echo running; return; }
    [ -z "$bad" ] && { echo passed-no-runner; return; }
  done <<< "$runs"
  [ "$running" = yes ] && echo running || echo failed
}

none=0
for _ in $(seq 1 330); do
  s=$(ci_state)
  echo "ci on $sha: $s"
  case "$s" in
    passed) break ;;
    passed-no-runner)
      echo "::warning::ci passed on $sha except jobs GitHub gave no runner"
      break ;;
    failed) fail "ci failed on $sha: fix it, or re-run ci, then start the release again" ;;
    none)
      none=$((none + 1))
      [ "$none" -lt 15 ] || fail "ci has not run on $sha" ;;
  esac
  sleep 60
done
case "$s" in
  passed | passed-no-runner) ;;
  *) fail "ci on $sha did not finish in time: start the release again once it has" ;;
esac

if [ -n "${GITHUB_OUTPUT:-}" ]; then
  echo "version=$version" >> "$GITHUB_OUTPUT"
  echo "name=$name" >> "$GITHUB_OUTPUT"
fi
echo "$name $version can be released from $sha"
