#!/bin/sh
# Opt-in integration branch. No push, force reset or automatic conflict resolution.
set -eu
cd "$(git rev-parse --show-toplevel)"
test -z "$(git status --porcelain)" || { echo "Commit or stash local changes first"; exit 1; }
git fetch https://github.com/mpv-player/mpv.git refs/heads/master
tip=$(git rev-parse FETCH_HEAD)
if git merge-base --is-ancestor "$tip" HEAD; then
    echo "Already includes $tip"
    exit 0
fi
git switch -c "integrate-$(git rev-parse --short "$tip")"
git merge --no-commit --no-ff "$tip"
echo "Review the merge and run the mpvx checks before committing."
