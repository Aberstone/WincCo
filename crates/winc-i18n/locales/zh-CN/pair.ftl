# 实时双 Agent 结对编程界面文案（简体中文）。

pair-sidebar-tab = Agent 结对
pair-module-name = Agent 结对
pair-module-desc = 由两位原生编程 Agent 在独立沙盒工作树中实时 CRDT 协同编码，支持双轨时间线、选区补充、远端光标与本地单提交分支交付。
pair-cmd-show = 显示 Agent 结对面板
pair-cmd-create = 创建 Agent 结对会话…
pair-cmd-send-selection = 发送选区至结对 Agent…
pair-cmd-finish = 完成 Agent 结对开发
pair-cmd-follow-a = 跟随 Agent A
pair-cmd-follow-b = 跟随 Agent B
pair-menu-send-selection = 发送选区至结对 Agent…

pair-title-create = 创建 Agent 结对
pair-field-requirement = 开发需求
pair-field-requirement-placeholder = 描述两位结对 Agent 共同完成的目标…
pair-field-agent-a = Agent A
pair-field-agent-b = Agent B
pair-field-target-branch = 目标分支名
pair-field-target-branch-placeholder = 例如 feature/pair-task
pair-field-verify-command = 验证命令（可选）
pair-field-verify-placeholder = 例如 cargo test
pair-repo-info = 主仓库：{ $repo }（基线 { $base }）
pair-no-folder = 请先打开一个本地 Git 仓库目录再创建 Agent 结对会话。

pair-btn-create = 创建 Agent 结对
pair-btn-creating = 正在创建沙盒…
pair-btn-cancel = 取消
pair-btn-finish = 完成开发
pair-btn-finishing = 验证中…
pair-btn-abort = 中止结对

pair-track-thought = 思考主导
pair-track-edit = 实际编辑
pair-track-idle = 待命
pair-timeline-empty = 双 Agent 已就绪，等待协作进展…
pair-composer-placeholder = 向结对 Agent 发送补充指令…
pair-composer-send = 发送
pair-target-both = 双方
pair-target-a = Agent A
pair-target-b = Agent B

pair-tag-proposal = 方案
pair-tag-counterexample = 反例
pair-tag-contract = 约定
pair-tag-relay = 引导转发
pair-tag-edit = 代码编辑
pair-tag-conflict = 同步冲突
pair-tag-user = 用户指令
pair-tag-selection = 选区补充
pair-tag-error = 错误

pair-status-active = 协作中
pair-status-finishing = 收尾中
pair-status-ready = 待交付
pair-following-badge = 正在跟随 { $peer }

pair-delivery-title = 完成开发 · 交付分支
pair-delivery-converged = 三目录已收敛
pair-delivery-test-passed = 验证通过（退出码 { $code }）
pair-delivery-test-failed = 验证失败（退出码 { $code }）
pair-delivery-test-timeout = 验证命令超时
pair-delivery-test-none = 未配置验证命令
pair-delivery-changed-files = 变更文件（{ $count }）
pair-delivery-no-changes = 相对基线暂无文件改动
pair-delivery-diff-title = 差异预览
pair-delivery-commit-label = 提交信息
pair-delivery-commit-placeholder = 输入本地分支的提交说明…
pair-delivery-btn-resume = 继续开发
pair-delivery-btn-deliver = 创建本地分支
pair-delivery-btn-delivering = 正在交付…

pair-notice-delivered = 本地分支 { $branch }（@ { $sha }）已就绪，已切换回主仓库。
pair-notice-aborted = 已中止 Agent 结对会话并清理临时沙盒目录。
pair-notice-conflict = 同步引擎在 { $path } 检测到并发冲突，已保留双方内容，请点击时间线检查。

pair-err-empty-requirement = 请输入开发需求
pair-err-empty-branch = 请输入目标分支名
pair-err-no-session = 当前没有活跃的 Agent 结对会话
pair-err-no-selection = 请先在编辑器中选中一段代码
