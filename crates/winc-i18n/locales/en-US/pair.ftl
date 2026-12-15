# Real-time dual-agent pair programming UI strings (English, aligned with Winc native tone).

pair-sidebar-tab = Agent Pair
pair-module-name = Agent Pair Programming
pair-module-desc = Two native coding agents collaborate in real time via CRDT sync inside an isolated worktree sandbox, with a unified timeline, selection steering, remote cursors, and single-commit local branch delivery.
pair-cmd-show = Show Agent Pair Panel
pair-cmd-create = Start Agent Pair…
pair-cmd-send-selection = Send Selection to Pair Agents…
pair-cmd-finish = Finish Agent Pair Development
pair-cmd-follow-a = Follow First Pair Agent
pair-cmd-follow-b = Follow Second Pair Agent
pair-menu-send-selection = Send Selection to Pair Agents…

# Panel toggle & tabs
pair-panel-show = Expand Agent Pair
pair-panel-hide = Collapse Agent Pair
pair-draft-untitled = New Pair
pair-title-recruit = New Agent
pair-settings-group-agents = Agents

# Three-column headers & filters
pair-col-requirement = Requirement
pair-col-branch-verify = Branch & Verify
pair-col-live = Live Pair
pair-col-timeline = Timeline
pair-col-changed-files = Changed Files
pair-col-verify-output = Verification Output
pair-col-delivery = Delivery
pair-filter-all = All
pair-filter-edit = Edits
pair-btn-latest = Latest
pair-sync-ok = Synced
pair-sync-status-title = Sync Status
pair-sync-status-subtitle = RGA CRDT · All 3 replicas converged
pair-sync-status-synced = Synced

# Create form
pair-field-requirement-placeholder = Describe the task…
pair-tool-add-file = Add File
pair-tool-github-issue = GitHub Issue
pair-section-employees = Pair Agents
pair-btn-manage-employees = Manage
pair-field-base = Base
pair-base-current = Current
pair-base-empty = No Git branches found
pair-field-target-branch = Branch
pair-field-target-branch-placeholder = feature/…
pair-field-verify-command = Verify Command
pair-field-verify-placeholder = Optional
pair-no-folder = Open a local Git repository folder first.

# Settings › Agent Pair
pair-emp-field-name = Name
pair-emp-field-color = Color
pair-emp-field-client = Client
pair-emp-field-model = Model
pair-emp-field-effort = Reasoning Effort
pair-emp-field-speed = Speed
pair-emp-other-selected = Selected
pair-model-default = Default
pair-section-usage = Subscription & Usage
pair-btn-edit-soul = Edit
pair-btn-remove-employee = Remove
pair-btn-confirm-remove = Confirm Remove
pair-btn-save = Save
pair-btn-add = Add

# Subscription & usage readouts
pair-usage-loading = Loading…
pair-usage-unknown = Unknown
pair-usage-no-quota = No quota data yet
pair-quota-signed-in = Signed in
pair-quota-signed-out = Signed out
pair-quota-remaining = { $pct }% left
pair-quota-5h-short = 5h { $pct }% left
pair-quota-week-short = Week { $pct }% left
pair-quota-reset-at = Resets { $time }
pair-quota-reset-unknown = Reset unknown
pair-window-5h = 5 Hour
pair-window-week = Weekly

# Pickers & confirmation dialogs
pair-dialog-add-file = Add Requirement File
pair-dialog-add-issue = Add GitHub Issue
pair-dialog-close-title = Stop and close pair session?
pair-dialog-close-body = This stops both agents and cleans up the temporary sandbox for { $branch }.
pair-btn-confirm-stop = Stop & Close
pair-files-tab-open = Open Tabs
pair-files-tab-project = Project Files
pair-files-tab-local = Local File
pair-files-filter-placeholder = Filter path…
pair-files-empty = No matching files
pair-btn-browse-local-file = Browse Local File…
pair-issue-query-placeholder = #123, owner/repo#123, or GitHub Issue URL…
pair-btn-fetch-issue = Fetch
pair-issues-empty = No open issues

# Common actions
pair-btn-create = Start Pair
pair-btn-creating = Starting…
pair-btn-cancel = Cancel
pair-btn-finish = Finish
pair-btn-finishing = Verifying…
pair-btn-reverify = Re-verify
pair-btn-new-pair = New Pair
pair-btn-locate-branch = Locate Branch

# Live pair & timeline
pair-track-thought = Reasoning
pair-track-idle = Idle
pair-timeline-empty = Both agents are ready, waiting for activity…
pair-speaker-user = Me
pair-composer-placeholder = Add guidance…
pair-composer-send = Send
pair-target-both = Both

pair-tag-proposal = Proposal
pair-tag-counterexample = Counterexample
pair-tag-contract = Contract
pair-tag-relay = Relay
pair-tag-edit = Code Edit
pair-tag-user = User
pair-tag-selection = Selection
pair-tag-error = Error

pair-following-badge = Following { $peer }

# Delivery & delivered
pair-delivered-title = Local Branch Delivered
pair-delivery-field-status = Status
pair-delivery-field-branch = Target Branch
pair-delivery-field-base = Baseline
pair-delivery-field-commit = Commit
pair-delivery-test-passed = Verification passed (exit { $code })
pair-delivery-test-failed = Verification failed (exit { $code })
pair-delivery-test-timeout = Verification timed out
pair-delivery-test-none = No verification command configured
pair-delivery-no-changes = No file changes relative to baseline
pair-delivery-commit-placeholder = Commit message for the local branch…
pair-delivery-btn-resume = Resume
pair-delivery-btn-deliver = Create Local Branch
pair-delivery-btn-delivering = Delivering…

# Notices & validation errors
pair-notice-delivered = Local branch { $branch } (@ { $sha }) is ready; switched back to main repository.
pair-notice-aborted = Agent pair session aborted and temporary sandbox cleaned up.
pair-notice-employee-saved = Saved "{ $name }"
pair-notice-employee-removed = Removed "{ $name }"

pair-err-empty-requirement = Add a file, issue, or task description
pair-err-empty-branch = Enter a target branch name
pair-err-same-employee = Choose two different agents
pair-err-employee-name-len = Name must be 1 to 16 characters
pair-err-employee-name-dup = That name is already in use
pair-err-keep-one-employee = At least one agent must remain
pair-err-no-session = No active agent pair session
pair-err-no-selection = Select code in the editor first
