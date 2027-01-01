#!/usr/bin/env bash
# 依上一個 tag 之後的 commit 標題算出下一個版本，輸出 tag=vX.Y.Z。
# 1.0.0 之前：feat 與破壞性變更升 minor，其餘升 patch。1.0.0 之後：破壞性變更升 major。
set -euo pipefail

last=$(git tag --list 'v[0-9]*.[0-9]*.[0-9]*' --sort=-v:refname | sed -n 1p)
if [ -z "$last" ]; then
  echo "tag=v0.1.0"
  exit
fi

IFS=. read -r major minor patch <<<"${last#v}"
subjects=$(git log --format=%s "$last..HEAD")

if grep -qE '^[a-z]+(\([^)]*\))?!:' <<<"$subjects"; then
  if [ "$major" -eq 0 ]; then bump=minor; else bump=major; fi
elif grep -qE '^feat(\([^)]*\))?:' <<<"$subjects"; then
  bump=minor
else
  bump=patch
fi

case $bump in
  major) major=$((major + 1)) minor=0 patch=0 ;;
  minor) minor=$((minor + 1)) patch=0 ;;
  patch) patch=$((patch + 1)) ;;
esac
echo "tag=v$major.$minor.$patch"
