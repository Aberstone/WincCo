# 实时双 Agent 结对编程界面文案（简体中文，对齐 Winc 原生词风）。

pair-sidebar-tab = Agent 结对
pair-module-name = Agent 结对
pair-module-desc = 由两位原生编程 Agent 在独立沙盒工作树中实时 CRDT 协同编码，支持双轨时间线、选区补充、远端光标与本地单提交分支交付。
pair-cmd-show = 显示 Agent 结对面板
pair-cmd-create = 发起 Agent 结对…
pair-cmd-send-selection = 发送选区至结对 Agent…
pair-cmd-finish = 完成 Agent 结对开发
pair-cmd-follow-a = 跟随第一位结对员工
pair-cmd-follow-b = 跟随第二位结对员工
pair-menu-send-selection = 发送选区至结对 Agent…

# 主岛顶栏与侧栏导航
pair-tab-create = 发起结对
pair-tab-employees = Agent 员工
pair-sidebar-tasks = 结对任务
pair-sidebar-draft = 草稿
pair-draft-untitled = 新建结对
pair-title-create = 发起结对
pair-title-recruit = 招募 Agent 员工

# 发起结对表单
pair-field-requirement-placeholder = 输入需求描述…
pair-tool-add-file = 添加文件
pair-tool-github-issue = GitHub Issue
pair-section-employees = 结对员工
pair-btn-manage-employees = 管理员工
pair-section-delivery = 验证与交付
pair-field-base = 基于
pair-field-target-branch = 分支名称
pair-field-target-branch-placeholder = feature/…
pair-field-verify-command = 验证命令
pair-field-verify-placeholder = 可选
pair-no-folder = 请先打开一个本地 Git 仓库目录。

# Agent 员工配置
pair-emp-field-name = 名称
pair-emp-field-color = 颜色
pair-emp-field-client = 客户端
pair-emp-field-model = 模型
pair-emp-field-effort = 推理强度
pair-emp-other-selected = 另一位已选
pair-model-default = 默认
pair-effort-default = 默认
pair-effort-low = 低
pair-effort-medium = 中
pair-effort-high = 高
pair-effort-xhigh = 超高
pair-section-usage = 订阅与用量
pair-section-prompt = 提示词
pair-btn-edit-soul = 编辑
pair-btn-remove-employee = 移除
pair-btn-save = 保存
pair-btn-recruit = 招募

# 订阅与用量读数
pair-usage-loading = 正在读取…
pair-usage-unknown = 未知
pair-usage-no-quota = 暂未读取到配额
pair-quota-signed-in = 已登录
pair-quota-signed-out = 未登录
pair-quota-remaining = 剩余 { $pct }%
pair-quota-5h-short = 5 小时余 { $pct }%
pair-quota-week-short = 周余 { $pct }%
pair-quota-reset-at = { $time } 重置
pair-quota-reset-unknown = 重置时间未知
pair-window-5h = 5 小时
pair-window-week = 每周

# 选择器与确认弹窗
pair-dialog-select-employee = 选择结对员工
pair-dialog-add-file = 添加需求文件
pair-dialog-add-issue = 添加 GitHub Issue
pair-dialog-remove-title = 移除 Agent 员工
pair-dialog-remove-body = 要移除「{ $name }」吗？
pair-files-tab-open = 打开的标签
pair-files-tab-project = 项目文件
pair-files-tab-local = 本地文件
pair-files-filter-placeholder = 搜索路径…
pair-files-empty = 没有匹配的文件
pair-btn-browse-local-file = 选择本地文件…
pair-issue-query-placeholder = #123、owner/repo#123 或 GitHub Issue 网址…
pair-btn-fetch-issue = 拉取
pair-issues-empty = 暂无开放的 Issue

# 通用按钮
pair-btn-create = 创建结对
pair-btn-creating = 准备中…
pair-btn-return-live = 返回结对
pair-btn-return-session = 返回当前结对
pair-btn-cancel = 取消
pair-btn-finish = 完成开发
pair-btn-finishing = 验证中…
pair-btn-abort = 中止结对

# 运行态侧栏与时间线
pair-track-thought = 思考主导
pair-track-edit = 实际编辑
pair-track-idle = 待命
pair-timeline-empty = 双 Agent 已就绪，等待协作进展…
pair-speaker-user = 我
pair-composer-placeholder = 补充要求，或先在编辑器中选取代码…
pair-composer-send = 发送
pair-target-both = 双方

pair-tag-proposal = 方案
pair-tag-counterexample = 反例
pair-tag-contract = 约定
pair-tag-relay = 引导转发
pair-tag-edit = 代码编辑
pair-tag-conflict = 同步冲突
pair-tag-user = 用户指令
pair-tag-selection = 选区补充
pair-tag-error = 错误

pair-status-active = 开发中
pair-status-finishing = 验证中
pair-status-ready = 待交付
pair-following-badge = 正在跟随 { $peer }

# 交付预览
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

# 通知与校验错误
pair-notice-delivered = 本地分支 { $branch }（@ { $sha }）已就绪，已切换回主仓库。
pair-notice-aborted = 已中止 Agent 结对会话并清理临时沙盒目录。
pair-notice-conflict = 同步引擎在 { $path } 检测到并发冲突，已保留双方内容，请点击时间线检查。
pair-notice-employee-saved = 已保存员工「{ $name }」
pair-notice-employee-removed = 已移除员工「{ $name }」

pair-err-empty-requirement = 请添加文件、Issue 或文字描述
pair-err-empty-branch = 请输入分支名称
pair-err-same-employee = 请选择两位不同的员工
pair-err-employee-name-len = 名称需为 1 至 16 个字符
pair-err-employee-name-dup = 该名称已被使用
pair-err-keep-one-employee = 至少需要保留一名 Agent 员工
pair-err-no-session = 当前没有活跃的 Agent 结对会话
pair-err-no-selection = 请先在编辑器中选中一段代码
