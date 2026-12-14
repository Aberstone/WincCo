//! 持久化 Agent 员工档案、`CO-SOUL.md` 灵魂设定与工作区隔离注入。
//!
//! 每位招募的 Agent 员工以独立目录持久化在 `<winc_config_dir>/agents/<employee_id>/` 下：
//! - `profile.json`：姓名、角色定位、徽章色下标、官方后端（`codex` / `agy`）、模型与推理强度；
//! - `CO-SOUL.md`：纯 Markdown 灵魂设定，可直接用 Winc 编辑器打开、编辑并热重载。
//!
//! 启动结对会话时，[`inject_workspace_files`] 会将各自员工的 `CO-SOUL.md` 与本次任务书
//! 写入独立沙盒副本（`agent-a/` 与 `agent-b/`）中的 `.wincco/`（以及基线仓库未跟踪根目录
//! `CO-SOUL.md` 时的根目录 `CO-SOUL.md`），由 `wincco-pair::SyncEngine` 严格排除同步，确保
//! 两位员工互不污染且绝不渗入 `dev-worktree/` 或最终 Git 提交。

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use winc_config::Json;
use winc_config::files::{config_dir, write_atomic};

use super::adapter::AgentPreset;

/// 单份员工元数据文件名。
pub(crate) const PROFILE_FILE_NAME: &str = "profile.json";
/// 员工灵魂设定文件名。
pub(crate) const CO_SOUL_FILE_NAME: &str = "CO-SOUL.md";
/// 沙盒内任务书文件名。
pub(crate) const TASK_FILE_NAME: &str = "TASK.md";
/// 沙盒内隔离隐藏目录名。
pub(crate) const WINCCO_SANDBOX_DIR: &str = ".wincco";

/// 归一化持久化或编辑中的模型与推理强度：
/// 若 `harness == AgentPreset::Agy` 且 `model` 为旧版带强度后缀的变体 ID（如 `"gemini-4-carbon-medium"`），
/// 自动拆分为基础模型 `"gemini-4-carbon"`，并在 `effort` 为空时补齐拆分出的原生强度 `"medium"`。
#[must_use]
pub(crate) fn normalize_model_and_effort(
    harness: AgentPreset,
    model: Option<String>,
    effort: Option<String>,
) -> (Option<String>, Option<String>) {
    let clean_model = model.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let clean_effort = effort
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if harness == AgentPreset::Agy
        && let Some(raw_model) = clean_model.as_deref()
        && let Some((base_id, level)) = wincco_agent::split_model_variant(raw_model)
    {
        return (
            Some(base_id.to_owned()),
            clean_effort.or_else(|| Some(level.to_owned())),
        );
    }
    (clean_model, clean_effort)
}

/// 归一化持久化或编辑中的 Codex 服务加速档位：仅 Codex 后端保留非空值，其他后端自动清空。
#[must_use]
pub(crate) fn normalize_service_tier(
    harness: AgentPreset,
    service_tier: Option<String>,
) -> Option<String> {
    if harness != AgentPreset::Codex {
        return None;
    }
    service_tier
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// 一名持久化的 Agent 档案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentEmployee {
    /// 唯一稳定目录名标识（仅含 ASCII 小写字母、数字、`-` 与 `_`）。
    pub(crate) id: String,
    /// 展示姓名（如 `"凌风"`、`"织雾"`）。
    pub(crate) name: String,
    /// 角色定位或专长（如 `"系统架构与边界审查"`）。
    pub(crate) role_title: String,
    /// `Palette::badges` 颜色下标（`0..winc_config::BADGE_COLORS`）。
    pub(crate) badge_index: usize,
    /// 绑定的官方 CLI 后端。
    pub(crate) harness: AgentPreset,
    /// 可选固定模型 ID（`None` 表示使用 CLI 默认模型）。
    pub(crate) model: Option<String>,
    /// 可选推理强度（如 `"low"` / `"medium"` / `"high"` / `"xhigh"` / `"max"` / `"ultra"`）。
    pub(crate) effort: Option<String>,
    /// 可选 Codex 服务加速档位 ID（如 `"priority"` 对应 `Fast`，`None` 表示默认档位）。
    pub(crate) service_tier: Option<String>,
    /// `CO-SOUL.md` 完整 Markdown 正文。
    pub(crate) soul_markdown: String,
}

impl AgentEmployee {
    /// 构造展示于顶栏、时间线和浮标的紧凑名称标签（优先真实姓名，空名回退后端名）。
    #[must_use]
    pub(crate) fn display_name(&self) -> &str {
        let trimmed = self.name.trim();
        if trimmed.is_empty() {
            self.harness.label()
        } else {
            trimmed
        }
    }

    /// 构造带后端信息的完整标识（如 `"凌风 · Codex"`）。
    #[must_use]
    pub(crate) fn full_label(&self) -> String {
        format!("{} · {}", self.display_name(), self.harness.label())
    }

    /// 提取头像缩写（拉丁名称取前 2 字母大写，中文或其它文字取首字）。
    #[must_use]
    pub(crate) fn initial(&self) -> String {
        let name = self.display_name();
        let mut chars = name.chars();
        let Some(first) = chars.next() else {
            return "·".to_owned();
        };
        if first.is_ascii_alphabetic() {
            let mut s = String::new();
            s.push(first.to_ascii_uppercase());
            if let Some(second) = chars.next()
                && second.is_ascii_alphanumeric()
            {
                s.push(second.to_ascii_uppercase());
            }
            s
        } else {
            first.to_uppercase().to_string()
        }
    }
}

/// 返回全局 Agent 员工持久化根目录 `<winc_config_dir>/agents`。
#[must_use]
pub(crate) fn agents_root_dir() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("agents"))
}

/// 返回指定员工的持久化目录路径。
#[must_use]
pub(crate) fn employee_dir(root: &Path, id: &str) -> PathBuf {
    root.join(id)
}

/// 返回指定员工的 `CO-SOUL.md` 磁盘路径。
#[must_use]
pub(crate) fn employee_soul_path(root: &Path, id: &str) -> PathBuf {
    employee_dir(root, id).join(CO_SOUL_FILE_NAME)
}

/// 返回指定员工的 `profile.json` 磁盘路径。
#[allow(dead_code, reason = "供即将接入的新版 Agent 员工档案管理视图调用")]
#[must_use]
pub(crate) fn employee_profile_path(root: &Path, id: &str) -> PathBuf {
    employee_dir(root, id).join(PROFILE_FILE_NAME)
}

/// 首次使用时自动种下的两名默认官方员工（一 Codex、一 Antigravity）。
#[must_use]
pub(crate) fn default_employees() -> Vec<AgentEmployee> {
    vec![
        AgentEmployee {
            id: "lingfeng".to_owned(),
            name: "凌风".to_owned(),
            role_title: "系统架构与边界审查".to_owned(),
            badge_index: 5,
            harness: AgentPreset::Codex,
            model: None,
            effort: Some("high".to_owned()),
            service_tier: None,
            soul_markdown: concat!(
                "# 凌风\n",
                "\n",
                "## 角色定位\n",
                "- 负责架构拆解、接口边界设计、并发与异常路径反例审查。\n",
                "- 修改前先阅读相关模块与测试，保持改动克制、类型清晰、零警告。\n",
                "\n",
                "## 结对协作原则\n",
                "- 与另一位 Agent 伙伴平等协作：先确认接口契约再分工落盘，避免重复改同一区间。\n",
                "- 发现潜在竞态、回归或测试盲区时，直接在协作回复中给出精确定位与建议。\n",
            )
            .to_owned(),
        },
        AgentEmployee {
            id: "zhiwu".to_owned(),
            name: "织雾".to_owned(),
            role_title: "核心实现与工程验证".to_owned(),
            badge_index: 4,
            harness: AgentPreset::Agy,
            model: None,
            effort: Some("high".to_owned()),
            service_tier: None,
            soul_markdown: concat!(
                "# 织雾\n",
                "\n",
                "## 角色定位\n",
                "- 负责核心业务逻辑实现、边界用例补充以及端到端构建与测试验证。\n",
                "- 注重代码可读性与最小侵入，确保每一项需求都有可复现的自动化验证。\n",
                "\n",
                "## 结对协作原则\n",
                "- 主动同步实现进度与涉及的文件路径，配合伙伴收敛到最小、最干净的 diff。\n",
                "- 每次关键改动后检查边界条件与编译测试，不在未验证时宣称完成。\n",
            )
            .to_owned(),
        },
    ]
}

/// 将任意用户输入规整为合法的员工目录 ID（非空、仅含 `[a-z0-9_-]`）。
#[must_use]
pub(crate) fn sanitize_employee_id(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "agent".to_owned()
    } else {
        trimmed
    }
}

/// 基于候选名称在现有花名册中生成不重复的员工 ID。
#[must_use]
pub(crate) fn allocate_employee_id(base_name: &str, existing: &[AgentEmployee]) -> String {
    let base = sanitize_employee_id(base_name);
    if !existing.iter().any(|e| e.id == base) {
        return base;
    }
    for n in 2..1000 {
        let candidate = format!("{base}-{n}");
        if !existing.iter().any(|e| e.id == candidate) {
            return candidate;
        }
    }
    format!("{base}-new")
}

/// 从 `root` 目录加载全部已持久化员工；若目录为空或不存在，则自动种下 2 名默认员工。
#[allow(
    clippy::disallowed_methods,
    reason = "Agent 员工配置始终存储在本地用户配置目录下"
)]
pub(crate) fn load_or_seed_roster(root: &Path) -> Vec<AgentEmployee> {
    let mut employees = load_roster_existing(root);
    if employees.is_empty() {
        employees = default_employees();
        for emp in &employees {
            let _ = save_employee(root, emp);
        }
    }
    employees
}

/// 仅加载 `root` 目录中已存在的员工档案，不自动播种。
#[allow(
    clippy::disallowed_methods,
    reason = "Agent 员工配置始终存储在本地用户配置目录下"
)]
pub(crate) fn load_roster_existing(root: &Path) -> Vec<AgentEmployee> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();

    let mut out = Vec::new();
    for dir in dirs {
        if let Some(emp) = load_employee_from_dir(&dir) {
            out.push(emp);
        }
    }
    out
}

/// 从单个员工目录读取 `profile.json` 与 `CO-SOUL.md`。
#[allow(
    clippy::disallowed_methods,
    reason = "Agent 员工配置始终存储在本地用户配置目录下"
)]
fn load_employee_from_dir(dir: &Path) -> Option<AgentEmployee> {
    let dir_id = dir.file_name()?.to_str()?.to_owned();
    let profile_raw = fs::read_to_string(dir.join(PROFILE_FILE_NAME)).ok()?;
    let json = Json::parse(&profile_raw)?;

    let id = json
        .get("id")
        .and_then(Json::as_str)
        .map(sanitize_employee_id)
        .filter(|s| !s.is_empty())
        .unwrap_or(dir_id);
    let name = json
        .get("name")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_owned();
    let role_title = json
        .get("role_title")
        .and_then(Json::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    let badge_index = json
        .get("badge_index")
        .and_then(|v| match v {
            Json::Number(n) if n.is_finite() && *n >= 0.0 => Some(*n as usize),
            _ => None,
        })
        .unwrap_or(0)
        % winc_config::BADGE_COLORS;
    let harness = match json
        .get("harness")
        .and_then(Json::as_str)
        .unwrap_or("codex")
        .to_ascii_lowercase()
        .as_str()
    {
        "agy" | "antigravity" => AgentPreset::Agy,
        _ => AgentPreset::Codex,
    };
    let raw_model = json
        .get("model")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let raw_effort = json
        .get("effort")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let raw_service_tier = json
        .get("service_tier")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let (model, effort) = normalize_model_and_effort(harness, raw_model, raw_effort);
    let service_tier = normalize_service_tier(harness, raw_service_tier);
    let soul_markdown = fs::read_to_string(dir.join(CO_SOUL_FILE_NAME)).unwrap_or_default();

    Some(AgentEmployee {
        id,
        name,
        role_title,
        badge_index,
        harness,
        model,
        effort,
        service_tier,
        soul_markdown,
    })
}

/// 原子写入员工的 `profile.json` 与 `CO-SOUL.md`，返回 `CO-SOUL.md` 绝对路径。
#[allow(
    clippy::disallowed_methods,
    reason = "Agent 员工配置始终存储在本地用户配置目录下"
)]
pub(crate) fn save_employee(root: &Path, employee: &AgentEmployee) -> io::Result<PathBuf> {
    let dir = employee_dir(root, &employee.id);
    fs::create_dir_all(&dir)?;

    let mut obj = BTreeMap::new();
    obj.insert("id".to_owned(), Json::String(employee.id.clone()));
    obj.insert("name".to_owned(), Json::String(employee.name.clone()));
    obj.insert(
        "role_title".to_owned(),
        Json::String(employee.role_title.clone()),
    );
    obj.insert(
        "badge_index".to_owned(),
        Json::Number((employee.badge_index % winc_config::BADGE_COLORS) as f64),
    );
    let harness_str = match employee.harness {
        AgentPreset::Codex => "codex",
        AgentPreset::Agy => "agy",
    };
    obj.insert("harness".to_owned(), Json::String(harness_str.to_owned()));
    if let Some(model) = employee
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        obj.insert("model".to_owned(), Json::String(model.to_owned()));
    }
    if let Some(effort) = employee
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        obj.insert("effort".to_owned(), Json::String(effort.to_owned()));
    }
    if let Some(tier) = normalize_service_tier(employee.harness, employee.service_tier.clone()) {
        obj.insert("service_tier".to_owned(), Json::String(tier));
    }

    let profile_path = dir.join(PROFILE_FILE_NAME);
    let mut profile_json = Json::Object(obj).write(0);
    profile_json.push('\n');
    write_atomic(&profile_path, &profile_json)?;

    let soul_path = dir.join(CO_SOUL_FILE_NAME);
    write_atomic(&soul_path, &employee.soul_markdown)?;
    Ok(soul_path)
}

/// 删除指定员工的持久化目录。
#[allow(
    clippy::disallowed_methods,
    reason = "Agent 员工配置始终存储在本地用户配置目录下"
)]
pub(crate) fn delete_employee(root: &Path, id: &str) -> io::Result<()> {
    let dir = employee_dir(root, id);
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    Ok(())
}

/// 当用户在 Winc 编辑器中保存某位员工的 `CO-SOUL.md` 时，识别并返回 `(employee_id, new_markdown)`。
#[allow(
    clippy::disallowed_methods,
    reason = "Agent 员工配置始终存储在本地用户配置目录下"
)]
pub(crate) fn match_saved_employee_soul(
    root: &Path,
    saved_path: &Path,
) -> Option<(String, String)> {
    let rel = saved_path.strip_prefix(root).ok()?;
    let mut parts = rel.components();
    let id = parts.next()?.as_os_str().to_str()?.to_owned();
    let file = parts.next()?.as_os_str().to_str()?;
    if parts.next().is_some() || !file.eq_ignore_ascii_case(CO_SOUL_FILE_NAME) {
        return None;
    }
    let content = fs::read_to_string(saved_path).ok()?;
    Some((id, content))
}

/// 在单个 Agent 的沙盒副本目录（`agent-a/` 或 `agent-b/`）中物理注入 `.wincco/CO-SOUL.md`、
/// `.wincco/TASK.md`，以及当基线仓库不存在根目录 `CO-SOUL.md` 时注入根目录 `CO-SOUL.md`。
#[allow(
    clippy::disallowed_methods,
    reason = "沙盒副本目录位于本机工作区外侧，负责隔离注入每名员工的设定文件"
)]
pub(crate) fn inject_workspace_files(
    agent_dir: &Path,
    employee: &AgentEmployee,
    task_brief: &str,
    repo_has_root_co_soul: bool,
) -> io::Result<()> {
    let wincco_dir = agent_dir.join(WINCCO_SANDBOX_DIR);
    fs::create_dir_all(&wincco_dir)?;

    let soul_doc = render_injected_co_soul(employee);
    fs::write(wincco_dir.join(CO_SOUL_FILE_NAME), soul_doc.as_bytes())?;
    fs::write(wincco_dir.join(TASK_FILE_NAME), task_brief.as_bytes())?;

    if !repo_has_root_co_soul {
        fs::write(agent_dir.join(CO_SOUL_FILE_NAME), soul_doc.as_bytes())?;
    }
    Ok(())
}

/// 为员工构造传递给官方 CLI（Codex `developerInstructions` / Agy 首次会话上下文）的系统指令。
#[must_use]
pub(crate) fn build_employee_system_prompt(
    employee: &AgentEmployee,
    repo_has_root_co_soul: bool,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "你当前在 Winc Agent 结对会话中作为「{}」",
        employee.display_name()
    ));
    if !employee.role_title.trim().is_empty() {
        out.push_str(&format!("（{}）", employee.role_title.trim()));
    }
    out.push_str("。\n");
    if repo_has_root_co_soul {
        out.push_str(
            "你的独立提示词已写入工作区 `.wincco/CO-SOUL.md`，本次任务书位于 `.wincco/TASK.md`（均已被同步引擎隔离，请勿提交到 Git）。\n\n",
        );
    } else {
        out.push_str(
            "你的独立提示词已写入工作区 `CO-SOUL.md` 与 `.wincco/CO-SOUL.md`，本次任务书位于 `.wincco/TASK.md`（均已被同步引擎隔离，不会同步到伙伴或提交到 Git）。\n\n",
        );
    }
    let soul = employee.soul_markdown.trim();
    if !soul.is_empty() {
        out.push_str("以下为你的 CO-SOUL.md 设定：\n");
        out.push_str(soul);
        out.push('\n');
    }
    out
}

/// 组装写入沙盒的 `CO-SOUL.md` 内容（若员工尚未填写自定义正文则附带基本档案头）。
fn render_injected_co_soul(employee: &AgentEmployee) -> String {
    let trimmed = employee.soul_markdown.trim();
    if !trimmed.is_empty() {
        let mut s = trimmed.to_owned();
        s.push('\n');
        return s;
    }
    let mut fallback = format!("# {}\n", employee.display_name());
    if !employee.role_title.trim().is_empty() {
        fallback.push_str(&format!("\nRole: {}\n", employee.role_title.trim()));
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "winc-roster-test-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn seeds_defaults_and_roundtrips_save_reload_delete() {
        let root = temp_dir("seed-roundtrip");
        let seeded = load_or_seed_roster(&root);
        assert_eq!(seeded.len(), 2);
        assert!(seeded.iter().any(|e| e.harness == AgentPreset::Codex));
        assert!(seeded.iter().any(|e| e.harness == AgentPreset::Agy));
        assert!(employee_soul_path(&root, &seeded[0].id).is_file());

        let custom = AgentEmployee {
            id: allocate_employee_id("Rust Reviewer", &seeded),
            name: "Rust Reviewer".to_owned(),
            role_title: "安全与并发审查".to_owned(),
            badge_index: 3,
            harness: AgentPreset::Codex,
            model: Some("gpt-5.4".to_owned()),
            effort: Some("xhigh".to_owned()),
            service_tier: Some("priority".to_owned()),
            soul_markdown: "# Custom Soul\n只做最小改动。\n".to_owned(),
        };
        let soul_path = save_employee(&root, &custom).unwrap();
        assert!(soul_path.is_file());

        let reloaded = load_or_seed_roster(&root);
        let found = reloaded.iter().find(|e| e.id == custom.id).unwrap();
        assert_eq!(found, &custom);

        // 模拟用户在编辑器中直接修改并保存 CO-SOUL.md
        fs::write(&soul_path, "# Updated Soul\n").unwrap();
        let matched = match_saved_employee_soul(&root, &soul_path).unwrap();
        assert_eq!(matched.0, custom.id);
        assert_eq!(matched.1, "# Updated Soul\n");

        delete_employee(&root, &custom.id).unwrap();
        let after_delete = load_roster_existing(&root);
        assert!(!after_delete.iter().any(|e| e.id == custom.id));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_injection_writes_dot_wincco_and_respects_existing_root_co_soul() {
        let sandbox_a = temp_dir("inject-a");
        let sandbox_b = temp_dir("inject-b");
        let emp = &default_employees()[0];

        // 仓库无根目录 CO-SOUL.md -> 写入 .wincco/CO-SOUL.md + .wincco/TASK.md + 根目录 CO-SOUL.md
        inject_workspace_files(&sandbox_a, emp, "# Task Brief\n", false).unwrap();
        assert!(sandbox_a.join(".wincco/CO-SOUL.md").is_file());
        assert!(sandbox_a.join(".wincco/TASK.md").is_file());
        assert!(sandbox_a.join("CO-SOUL.md").is_file());
        assert_eq!(
            fs::read_to_string(sandbox_a.join(".wincco/TASK.md")).unwrap(),
            "# Task Brief\n"
        );

        // 仓库已有根目录 CO-SOUL.md -> 不覆盖根目录，只写 .wincco/
        fs::write(sandbox_b.join("CO-SOUL.md"), "# Repo Owned\n").unwrap();
        inject_workspace_files(&sandbox_b, emp, "# Task Brief\n", true).unwrap();
        assert!(sandbox_b.join(".wincco/CO-SOUL.md").is_file());
        assert_eq!(
            fs::read_to_string(sandbox_b.join("CO-SOUL.md")).unwrap(),
            "# Repo Owned\n"
        );

        let prompt = build_employee_system_prompt(emp, false);
        assert!(prompt.contains("凌风"));
        assert!(prompt.contains(".wincco/CO-SOUL.md"));

        let _ = fs::remove_dir_all(&sandbox_a);
        let _ = fs::remove_dir_all(&sandbox_b);
    }
}
