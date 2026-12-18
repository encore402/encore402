#!/usr/bin/env bash
# Configure GitHub Branch Protection on encore402/encore402 (branch: main).
# Idempotent: safe to re-run at any time after the repository is Public
# (or on a GitHub Pro/Team/Enterprise plan for Private repositories).
#
# Usage:
#   GITHUB_TOKEN="<pat-with-repo-admin-scope>" ./scripts/protect-main.sh
#
# Optional overrides:
#   GITHUB_REPO="encore402/encore402" GITHUB_BRANCH="main" ./scripts/protect-main.sh

set -euo pipefail

REPO="${GITHUB_REPO:-encore402/encore402}"
BRANCH="${GITHUB_BRANCH:-main}"

if [[ -z "${GITHUB_TOKEN:-}" ]]; then
  echo "Error: GITHUB_TOKEN environment variable is required (with repository administration permission)." >&2
  exit 1
fi

if ! command -v curl >/dev/null 2>&1; then
  echo "Error: curl is required." >&2
  exit 1
fi

API_URL="https://api.github.com/repos/${REPO}/branches/${BRANCH}/protection"

PAYLOAD=$(cat <<'JSON'
{
  "required_status_checks": {
    "strict": true,
    "contexts": [
      "Rust Fmt, Clippy & Tests (Postgres 16)",
      "Secret & Stellar Key Scan",
      "Docker Compose Validation & Build"
    ]
  },
  "enforce_admins": false,
  "required_pull_request_reviews": null,
  "restrictions": null,
  "allow_force_pushes": false,
  "allow_deletions": false,
  "required_conversation_resolution": true
}
JSON
)

RESPONSE_FILE="$(mktemp)"
trap 'rm -f "$RESPONSE_FILE"' EXIT

HTTP_STATUS=$(
  curl -sS -o "$RESPONSE_FILE" -w "%{http_code}" \
    -X PUT \
    --config <(printf 'header = "Authorization: Bearer %s"\n' "$GITHUB_TOKEN") \
    -H "Accept: application/vnd.github+json" \
    -H "X-GitHub-Api-Version: 2022-11-28" \
    -H "Content-Type: application/json" \
    -d "$PAYLOAD" \
    "$API_URL"
)

if [[ "$HTTP_STATUS" == "200" ]]; then
  echo "Branch protection successfully configured on ${REPO} (${BRANCH}):"
  echo "  - required_status_checks.strict: true"
  echo "  - required_status_checks.contexts:"
  echo "      * Rust Fmt, Clippy & Tests (Postgres 16)"
  echo "      * Secret & Stellar Key Scan"
  echo "      * Docker Compose Validation & Build"
  echo "  - allow_force_pushes: false"
  echo "  - allow_deletions: false"
  echo "  - required_conversation_resolution: true"
  echo "  - enforce_admins: false"
  exit 0
fi

echo "Failed to configure branch protection on ${REPO} (${BRANCH}) — HTTP ${HTTP_STATUS}." >&2
if [[ "$HTTP_STATUS" == "403" ]]; then
  echo "Note: GitHub returns HTTP 403 for branch protection on Private repositories on Free plans." >&2
  echo "Re-run this script immediately after switching ${REPO} to Public (or with an admin-scoped token)." >&2
fi
cat "$RESPONSE_FILE" >&2
echo "" >&2
exit 1
