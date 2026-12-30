#!/bin/bash
# Makes this repository public and turns on its protection, which GitHub's free plan only offers to public repositories.
# Run it once, as an admin, signed in with gh: .github/go-public.sh
set -euo pipefail
repo=Admin-or-Admin/Cr8
[ "$(gh api "repos/$repo" -q .permissions.admin)" = true ] || { echo "Only an admin of $repo can do this." >&2; exit 1; }
if [ "$(gh api "repos/$repo" -q .visibility)" != public ]; then
  read -rp "Everyone will be able to read $repo and its whole history. Type 'public' to go on: " answer
  [ "$answer" = public ] || exit 1
  gh repo edit "$repo" --visibility public --accept-visibility-change-consequences
fi

# Nobody pushes to main or dev; both change through pull requests with passed checks. Only maintainers can merge: the
# roles Maintain (2) and Admin (5). They may do so without an approval or passed checks, but not push directly. main takes merges from dev only, which the check "passed" looks after.
protect() { # branch, ways to merge
  local rules id
  rules='{
    "name": "'$1'", "target": "branch", "enforcement": "active",
    "conditions": { "ref_name": { "include": ["refs/heads/'$1'"], "exclude": [] } },
    "bypass_actors": [
      { "actor_id": 2, "actor_type": "RepositoryRole", "bypass_mode": "pull_request" },
      { "actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "pull_request" }
    ],
    "rules": [
      { "type": "deletion" },
      { "type": "non_fast_forward" },
      { "type": "update" },
      { "type": "pull_request", "parameters": {
        "required_approving_review_count": 1, "require_code_owner_review": true, "dismiss_stale_reviews_on_push": true,
        "require_last_push_approval": false, "required_review_thread_resolution": true, "allowed_merge_methods": '$2' } },
      { "type": "required_status_checks", "parameters": {
        "strict_required_status_checks_policy": false, "required_status_checks": [{ "context": "passed" }] } }
    ]
  }'
  id=$(gh api "repos/$repo/rulesets" -q ".[] | select(.name == \"$1\") | .id") # there already if this is a second run
  gh api -X "$([ -n "$id" ] && echo PUT || echo POST)" "repos/$repo/rulesets${id:+/$id}" --input - <<<"$rules" >/dev/null
  echo "$1 is protected"
}
protect main '["merge"]' # so that main and dev keep the same history
protect dev '["squash", "rebase", "merge"]'

# Strangers cannot run workflows until a maintainer has looked at their first pull request.
gh api -X PUT "repos/$repo/actions/permissions/fork-pr-contributor-approval" -f approval_policy=first_time_contributors
gh api -X PUT "repos/$repo/private-vulnerability-reporting"
gh api -X PATCH "repos/$repo" --input - >/dev/null <<<'{ "security_and_analysis": {
  "secret_scanning": { "status": "enabled" }, "secret_scanning_push_protection": { "status": "enabled" } } }'
echo "Done: https://github.com/$repo/settings/rules"
