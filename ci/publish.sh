#!/bin/sh
# Pushes a folder with results as the only commit of a branch: ci/publish.sh <folder> <branch>
set -eu
cd "$1"
rm -rf .git
git init -q -b "$2"
git config core.autocrlf false
git add -A
git -c user.name=ci -c user.email=ci@users.noreply.github.com commit -qm "run ${GITHUB_RUN_NUMBER:-local} of ${GITHUB_SHA:-}"
git push -qf "https://x-access-token:${GITHUB_TOKEN}@github.com/${GITHUB_REPOSITORY}.git" "HEAD:refs/heads/$2"
rm -rf .git
