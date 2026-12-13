# Real-time dual-agent pair programming UI strings (English, aligned with Winc native tone).

pair-sidebar-tab = Agent Pair
pair-module-name = Agent Pair Programming
pair-module-desc = Two native coding agents collaborating in real time via CRDT inside an isolated worktree sandbox, with dual-track timeline, peer carets, and local branch delivery.
pair-cmd-show = Show Agent Pair Panel
pair-cmd-create = New Agent Pair Session...
pair-cmd-send-selection = Send Selection to Pair Agents...
pair-cmd-finish = Finish Agent Pair Development
pair-cmd-follow-a = Follow First Pair Employee
pair-cmd-follow-b = Follow Second Pair Employee
pair-menu-send-selection = Send Selection to Pair Agents…

# Main island top bar and sidebar navigation
pair-tab-create = New Pair
pair-tab-employees = Agent Employees
pair-sidebar-tasks = Pair Tasks
pair-sidebar-draft = Draft
pair-draft-untitled = Untitled Pair
pair-title-create = New Pair
pair-title-recruit = Recruit Agent Employee

# Create pair form
pair-field-requirement-placeholder = Describe what to build…
pair-tool-add-file = Add File
pair-tool-github-issue = GitHub Issue
pair-section-employees = Pair Employees
pair-btn-manage-employees = Manage
pair-section-delivery = Verification & Delivery
pair-field-base = Base
pair-field-target-branch = Branch Name
pair-field-target-branch-placeholder = feature/…
pair-field-verify-command = Verify Command
pair-field-verify-placeholder = Optional
pair-no-folder = Open a local Git repository folder first.

# Agent employee settings
pair-emp-field-name = Name
pair-emp-field-color = Color
pair-emp-field-client = Client
pair-emp-field-model = Model
pair-emp-field-effort = Reasoning Effort
pair-emp-other-selected = Selected
pair-model-default = Default
pair-effort-default = Default
pair-effort-low = Low
pair-effort-medium = Medium
pair-effort-high = High
pair-effort-xhigh = Extra High
pair-section-usage = Subscription & Usage
pair-section-prompt = Prompt
pair-btn-edit-soul = Edit
pair-btn-remove-employee = Remove
pair-btn-save = Save
pair-btn-recruit = Recruit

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
pair-dialog-select-employee = Select Pair Employee
pair-dialog-add-file = Add Requirement File
pair-dialog-add-issue = Add GitHub Issue
pair-dialog-remove-title = Remove Agent Employee
pair-dialog-remove-body = Remove "{ $name }"?
pair-files-tab-open = Open Tabs
pair-files-tab-project = Project Files
pair-files-tab-local = Local File
pair-files-filter-placeholder = Filter path…
pair-files-empty = No matching files
pair-btn-browse-local-file = Choose Local File…
pair-issue-query-placeholder = #123, owner/repo#123, or GitHub Issue URL…
pair-btn-fetch-issue = Fetch
pair-issues-empty = No open issues found

# General buttons
pair-btn-create = Start Pairing
pair-btn-creating = Preparing…
pair-btn-return-live = Return to Pair
pair-btn-return-session = Return to Active Pair
pair-btn-cancel = Cancel
pair-btn-finish = Finish
pair-btn-finishing = Verifying…
pair-btn-abort = Abort Pair

# Active sidebar & timeline
pair-track-thought = Thinking
pair-track-edit = Editing
pair-track-idle = Idle
pair-timeline-empty = Both agents are ready, waiting for activity…
pair-speaker-user = Me
pair-composer-placeholder = Send guidance, or select code in the editor…
pair-composer-send = Send
pair-target-both = Both

pair-tag-proposal = Proposal
pair-tag-counterexample = Counterexample
pair-tag-contract = Contract
pair-tag-relay = Steer Relay
pair-tag-edit = Code Edit
pair-tag-conflict = Sync Conflict
pair-tag-user = Prompt
pair-tag-selection = Selection
pair-tag-error = Error

pair-status-active = Running
pair-status-finishing = Verifying
pair-status-ready = Ready
pair-following-badge = Following { $peer }

# Delivery preview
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
pair-delivery-commit-placeholder = Enter commit message for the local branch…
pair-delivery-btn-resume = Continue Developing
pair-delivery-btn-deliver = Create Local Branch
pair-delivery-btn-delivering = Delivering…

# Notices & validation errors
pair-notice-delivered = Local branch { $branch } (@ { $sha }) is ready; switched back to main repository.
pair-notice-aborted = Agent Pair session aborted and temporary sandbox cleaned up.
pair-notice-conflict = Sync conflict detected in { $path }; both sides preserved. Click timeline to inspect.
pair-notice-employee-saved = Saved employee "{ $name }"
pair-notice-employee-removed = Removed employee "{ $name }"

pair-err-empty-requirement = Add a file, issue, or requirement description
pair-err-empty-branch = Enter a branch name
pair-err-same-employee = Choose two different employees
pair-err-employee-name-len = Name must be 1 to 16 characters
pair-err-employee-name-dup = That name is already in use
pair-err-keep-one-employee = At least one Agent employee is required
pair-err-no-session = No active Agent Pair session
pair-err-no-selection = Select code in the editor first
