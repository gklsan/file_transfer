#!/usr/bin/env bash
# Trigger the GitHub Actions build matrix (macOS + Windows + Android on their
# own runners), wait for it to finish, and download every installer into
# dist-ci/. This is the only way to get all OSes' installers from one command.
#
# Requirements:
#   - gh CLI installed and authenticated (https://cli.github.com)
#   - push access to the repo
#   - the workflow committed AND pushed: CI builds the pushed ref, not your
#     local uncommitted changes. Commit & push first.
#
# Usage: scripts/build-all-os.sh [branch]   (default: current branch)
set -euo pipefail
cd "$(dirname "$0")/.."

WORKFLOW="build.yml"
BRANCH="${1:-$(git rev-parse --abbrev-ref HEAD)}"
DIST="dist-ci"

command -v gh >/dev/null || { echo "error: gh CLI not installed (https://cli.github.com)" >&2; exit 1; }

echo "==> Triggering $WORKFLOW on branch '$BRANCH'"
gh workflow run "$WORKFLOW" --ref "$BRANCH"

echo "==> Waiting for the dispatched run to register"
RUN_ID=""
for _ in $(seq 1 30); do
  sleep 3
  RUN_ID="$(gh run list --workflow "$WORKFLOW" --branch "$BRANCH" \
    --event workflow_dispatch --limit 1 --json databaseId --jq '.[0].databaseId' 2>/dev/null || true)"
  [ -n "$RUN_ID" ] && break
done
[ -n "$RUN_ID" ] || { echo "error: could not find the dispatched run" >&2; exit 1; }
echo "    run id: $RUN_ID"

echo "==> Watching (builds on macOS + Windows + Ubuntu runners; takes a while)"
gh run watch "$RUN_ID" --exit-status

echo "==> Downloading all installer artifacts into $DIST/"
rm -rf "$DIST"
mkdir -p "$DIST"
gh run download "$RUN_ID" --dir "$DIST"

echo
echo "Done. Installers in $DIST/:"
find "$DIST" -type f | sort