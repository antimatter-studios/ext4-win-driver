#!/usr/bin/env bash
# check-skeleton-pin.sh -- SKELETON_REF in chores.yml is merged or released.
#
# The pin has to be a tag of winfsp-fs-skeleton or a commit on its `main`. A
# commit of an unmerged pull request builds until its branch is force-pushed
# or deleted, and then nothing keeps it; it is also code nobody has merged
# (btrfs-win-driver#45).
#
# It asks the skeleton's repository, so it needs the network. CI runs it
# beside the sibling checkout, which needs the network too.
set -euo pipefail

cd "$(dirname "$0")/.."

pin() { sed -n "s/^  $1: *//p" chores.yml | tr -d '\r'; }
url="$(pin SKELETON_URL)"
ref="$(pin SKELETON_REF)"
if [ -z "$url" ] || [ -z "$ref" ]; then
  echo "skeleton pin: chores.yml declares no SKELETON_URL or no SKELETON_REF" >&2
  exit 1
fi

mkdir -p tmp
work="$(mktemp -d "$PWD/tmp/skeleton-pin.XXXXXX")"
trap 'rm -rf "$work"' EXIT

# Only main and the tags are fetched, never the pin itself: a commit GitHub
# still serves by name is exactly what this must not accept.
git init --quiet --bare "$work/repo"
git -C "$work/repo" fetch --quiet --no-tags "$url" \
  '+refs/heads/main:refs/heads/main' '+refs/tags/*:refs/tags/*'

if git -C "$work/repo" show-ref --verify --quiet "refs/tags/$ref"; then
  echo "skeleton pin: $ref is a tag"
  exit 0
fi

git -C "$work/repo" rev-list refs/heads/main > "$work/main"
git -C "$work/repo" for-each-ref --format='%(objectname) %(*objectname)' refs/tags |
  tr ' ' '\n' > "$work/tags"
if grep -qxF -- "$ref" "$work/main" "$work/tags"; then
  echo "skeleton pin: $ref is on main or tagged"
  exit 0
fi

echo "skeleton pin: SKELETON_REF $ref is neither a tag of $url nor a full commit id on its main" >&2
echo "              Merge the skeleton change there first, then pin what landed." >&2
exit 1
