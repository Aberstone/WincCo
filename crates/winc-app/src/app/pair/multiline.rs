//! 结对工作台专用多行文本输入封装。
//!
//! 直接复用 Winc 原生 [`TextField::multiline`]，提供：
//! - 真正的 `Enter` / `Shift+Enter` 换行插入；
//! - 原生选区、全选、剪切/复制/粘贴（自动规范化 `\r\n` -> `\n`）、撤销/重做与 IME 组合输入；
//! - 垂直滚轮滚动与基于渲染几何的鼠标点击光标定位。

use crate::field::{TextField, Unit};

/// 面向需求描述与 `CO-SOUL.md` 内联编辑的多行文本域包装。
#[derive(Debug, Clone)]
pub(crate) struct PairMultilineField {
    inner: TextField,
}

impl Default for PairMultilineField {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(
    dead_code,
    reason = "多行文本域完整接口供即将接入的新版 Agent 结对需求工作台与 CO-SOUL.md 编辑器绑定"
)]
impl PairMultilineField {
    /// 创建一个空的多行输入框。
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            inner: TextField::multiline(),
        }
    }

    /// 使用初始多行内容创建输入框并将光标置于末尾。
    #[must_use]
    pub(crate) fn with_text(text: &str) -> Self {
        let mut field = Self::new();
        field.set_text(text);
        field
    }

    /// 返回底层 [`TextField`] 只读引用（供 `view/fields.rs` 折行与绘制）。
    #[must_use]
    pub(crate) fn field(&self) -> &TextField {
        &self.inner
    }

    /// 返回底层 [`TextField`] 可变引用（供输入法、快捷键与点击定位）。
    pub(crate) fn field_mut(&mut self) -> &mut TextField {
        &mut self.inner
    }

    /// 返回当前完整多行文本。
    #[must_use]
    pub(crate) fn text(&self) -> &str {
        self.inner.text()
    }

    /// 判断去空白后是否为空。
    #[must_use]
    pub(crate) fn is_blank(&self) -> bool {
        self.inner.text().trim().is_empty()
    }

    /// 整体替换文本（统一 `\r\n` 为 `\n`），并将光标移至末尾。
    pub(crate) fn set_text(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        self.inner.set_text(&normalized);
    }

    /// 清空全部内容。
    pub(crate) fn clear(&mut self) {
        self.inner.set_text("");
    }

    /// 在当前光标处插入换行符 `\n`（替代当前选区）。
    pub(crate) fn insert_newline(&mut self) -> bool {
        self.inner.insert("\n")
    }

    /// 在当前光标处插入或粘贴一段可能包含多行的文本。
    pub(crate) fn insert_text(&mut self, text: &str) -> bool {
        self.inner.insert(text)
    }

    /// 向后删除一个字素或删除当前选区。
    pub(crate) fn backspace(&mut self) -> bool {
        self.inner.delete(Unit::Char, false)
    }

    /// 向前删除一个字素或删除当前选区。
    pub(crate) fn delete(&mut self) -> bool {
        self.inner.delete(Unit::Char, true)
    }

    /// 全选所有多行内容。
    pub(crate) fn select_all(&mut self) {
        self.inner.select_all();
    }

    /// 返回逻辑行数（空文本按 1 行计）。
    #[must_use]
    pub(crate) fn line_count(&self) -> usize {
        self.inner.text().bytes().filter(|&b| b == b'\n').count() + 1
    }

    /// 垂直滚动内容（正数向下翻看后续行）。
    pub(crate) fn scroll_vertical(&mut self, delta_y: f32) {
        self.inner.wheel_scroll(delta_y);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_enter_newline_multiline_paste_backspace_and_navigation() {
        let mut field = PairMultilineField::new();
        assert!(field.is_blank());
        assert_eq!(field.line_count(), 1);

        assert!(field.insert_text("第一行需求"));
        assert!(field.insert_newline());
        assert!(field.insert_text("第二行细节\r\n第三行验收"));
        assert_eq!(field.text(), "第一行需求\n第二行细节\n第三行验收");
        assert_eq!(field.line_count(), 3);

        // 回删与重插
        assert!(field.backspace());
        assert_eq!(field.text(), "第一行需求\n第二行细节\n第三行验");
        assert!(field.insert_text("收"));

        // 左移、全选与整体替换
        field.field_mut().move_caret(Unit::Char, false, false);
        assert!(field.insert_text("!"));
        assert_eq!(field.text(), "第一行需求\n第二行细节\n第三行验!收");

        field.select_all();
        assert!(field.insert_text("重写需求"));
        assert_eq!(field.text(), "重写需求");
        assert_eq!(field.line_count(), 1);
    }
}
