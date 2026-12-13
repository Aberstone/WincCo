//! 系统文件对话框的选择类型。

use super::{DocumentId, PathBuf};

/// 系统文件对话框的用途。
#[derive(Debug, Clone)]
pub enum Pick {
    /// 可选择文件和目录（`⌘O`）。
    Open,
    /// 只能选择目录。
    OpenFolder,
    /// 只能选择目录，从参数指定的目录开始。
    FolderOf(PathBuf),
    /// 选择目录，初始位置是参数指定的 WSL 发行版的根目录。
    WslFolder(#[cfg_attr(not(windows), allow(dead_code))] String),
    /// 把文档另存为，参数为要保存的文档。
    SaveAs(DocumentId),
    /// 新建工作树对话框「位置」右端的目录按钮：选工作树放在哪个目录下面。
    WorktreeFolder,
    /// 选择要加为附加目录的目录。
    AddFolder,
    /// 设置中选择窗口的背景图片。
    BackgroundImage,
    /// 连接远端主机对话框中密钥文件右端的按钮：选密钥文件，从 `~/.ssh` 开始。
    KeyFile,
    /// 远端文件树的「下载…」：选本机的目录，把参数中的各项下载到那里。
    Download(Vec<PathBuf>),
    /// 「将项目另存为…」：选项目文件的保存位置。
    SaveProject,
    /// 「打开项目…」：只能选项目文件（见 [`winc_config::PROJECT_EXTENSIONS`]）。
    OpenProject,
    /// 「导出设置…」：选导出文件的保存位置。
    ExportSettings,
    /// 「导入设置…」：只能选 JSON 文件。
    ImportSettings,
    /// 导入 VS Code 的 JSON 或 JSONC 主题文件。
    ImportTheme,
    /// Agent 结对任务工作台：浏览并关联本地参考文档或代码文件。
    #[allow(dead_code, reason = "供即将接入的新版 Agent 结对多来源需求工作台调用")]
    PairAttachment,
}

impl Pick {
    /// 是否选目录；其余的选文件或保存的位置。
    #[cfg(all(unix, not(target_os = "macos")))]
    pub(in crate::app) fn chooses_folder(&self) -> bool {
        matches!(
            self,
            Pick::OpenFolder
                | Pick::FolderOf(_)
                | Pick::WslFolder(_)
                | Pick::WorktreeFolder
                | Pick::AddFolder
                | Pick::Download(_)
        )
    }
}
