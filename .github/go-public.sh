#!/bin/bash
# Makes this repository public and turns on its protection, which GitHub's free plan only offers to public repositories.
# Run it once, as an admin, signed in with gh: .github/go-public.sh
set -euo pipefail
repo=Admin-or-Admin/BetterDocker
read -rp "Everyone will be able to read $repo and its whole history. Type 'public' to go on: " answer
[ "$answer" = public ] || exit 1

gh repo edit "$repo" --visibility public --accept-visibility-change-consequences

# main only changes through a pull request with an approval and passed checks. Admins may go around that.
# Role 5 is "admin".
rules='{
  "name": "main", "target": "branch", "enforcement": "active",
  "conditions": { "ref_name": { "include": ["~DEFAULT_BRANCH"], "exclude": [] } },
  "bypass_actors": [{ "actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "always" }],
  "rules": [
    { "type": "deletion" },
    { "type": "non_fast_forward" },
    { "type": "pull_request", "parameters": {
      "required_approving_review_count": 1, "require_code_owner_review": true, "dismiss_stale_reviews_on_push": true,
      "require_last_push_approval": false, "required_review_thread_resolution": true } },
    { "type": "required_status_checks", "parameters": {
      "strict_required_status_checks_policy": false, "required_status_checks": [{ "context": "passed" }] } }
  ]
}'
id=$(gh api "repos/$repo/rulesets" -q '.[] | select(.name == "main") | .id') # there already if this is a second run
gh api -X "$([ -n "$id" ] && echo PUT || echo POST)" "repos/$repo/rulesets${id:+/$id}" --input - <<<"$rules" >/dev/null

# Strangers cannot run workflows until a maintainer has looked at their first pull request.
gh api -X PUT "repos/$repo/actions/permissions/fork-pr-contributor-approval" -f approval_policy=first_time_contributors
gh api -X PUT "repos/$repo/private-vulnerability-reporting"
gh api -X PATCH "repos/$repo" --input - >/dev/null <<<'{ "security_and_analysis": {
  "secret_scanning": { "status": "enabled" }, "secret_scanning_push_protection": { "status": "enabled" } } }'
echo "Done: https://github.com/$repo/settings/rules"
