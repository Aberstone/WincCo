# Real-time dual-agent pair programming UI strings (English).

pair-sidebar-tab = Pair
pair-cmd-show = Show Pair Programming
pair-cmd-create = Create Pair Session...
pair-cmd-send-selection = Send Selection to Pair Agents...
pair-cmd-finish = Finish Pair Development
pair-cmd-follow-a = Follow Agent A
pair-cmd-follow-b = Follow Agent B
pair-menu-send-selection = Send Selection to Pair Agents…

pair-title-create = Create Pair Session
pair-field-requirement = Requirement
pair-field-requirement-placeholder = Describe the goal for both pair agents...
pair-field-agent-a = Agent A
pair-field-agent-b = Agent B
pair-field-target-branch = Target Branch
pair-field-target-branch-placeholder = e.g. feature/pair-task
pair-field-verify-command = Verification Command (Optional)
pair-field-verify-placeholder = e.g. cargo test
pair-repo-info = Repository: { $repo } (base { $base })
pair-no-folder = Open a local Git repository folder before starting a pair session.

pair-btn-create = Start Pairing
pair-btn-creating = Starting Pair...
pair-btn-cancel = Cancel
pair-btn-finish = Finish
pair-btn-finishing = Verifying...
pair-btn-abort = Abort Pair

pair-track-thought = Thinking
pair-track-edit = Editing
pair-track-idle = Idle
pair-timeline-empty = Agents are ready, waiting for activity...
pair-composer-placeholder = Send guidance to pair agents...
pair-composer-send = Send
pair-target-both = Both
pair-target-a = Agent A
pair-target-b = Agent B

pair-tag-proposal = Proposal
pair-tag-counterexample = Counterexample
pair-tag-contract = Contract
pair-tag-relay = Steer Relay
pair-tag-edit = Code Edit
pair-tag-conflict = Sync Conflict
pair-tag-user = Prompt
pair-tag-selection = Selection
pair-tag-error = Error

pair-status-active = Active
pair-status-finishing = Finishing
pair-status-ready = Ready
pair-following-badge = Following { $peer }

pair-delivery-title = Finish Development · Deliver Branch
pair-delivery-converged = 3-Way Converged
pair-delivery-test-passed = Verification passed (exit { $code })
pair-delivery-test-failed = Verification failed (exit { $code })
pair-delivery-test-timeout = Verification timed out
pair-delivery-test-none = No verification command configured
pair-delivery-changed-files = Changed Files ({ $count })
pair-delivery-no-changes = No file changes relative to baseline
pair-delivery-diff-title = Diff Preview
pair-delivery-commit-label = Commit Message
pair-delivery-commit-placeholder = Enter commit message for the local branch...
pair-delivery-btn-resume = Continue Developing
pair-delivery-btn-deliver = Create Local Branch
pair-delivery-btn-delivering = Delivering...

pair-notice-delivered = Local branch { $branch } (@ { $sha }) is ready; switched back to main repository.
pair-notice-aborted = Pair session aborted and temporary sandbox cleaned up.
pair-notice-conflict = Sync conflict detected in { $path }; both sides preserved. Click timeline to inspect.

pair-err-empty-requirement = Please enter a requirement
pair-err-empty-branch = Please enter a target branch name
pair-err-no-session = No active pair session
pair-err-no-selection = Select code in the editor first
