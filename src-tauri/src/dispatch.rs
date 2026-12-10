//! 跨模块的命令分发。
//!
//! `tauri::generate_handler!` 依赖 `#[tauri::command]` 生成的 `__cmd__*` 宏，
//! 而这些宏只在命令所在模块内可见（不会随命令函数导出），`generate_handler!`
//! 因此只能在命令所在模块内展开。命令被拆分到多个模块后，每个模块在自身内部
//! 把 `generate_handler!` 的结果封装成 `command_routes!` 宏，本模块则按命令名
//! 把请求路由到对应模块。

use std::collections::HashMap;

/// 单个命令模块：模块名（用于诊断）、命令名表、命令处理器。
///
/// 处理器返回 `false` 表示该命令不属于此模块。
pub(crate) type Module = (
    &'static str,
    &'static [&'static str],
    fn(tauri::ipc::Invoke<tauri::Wry>) -> bool,
);

/// 命令名 → 所属模块的处理器。
type Table = HashMap<&'static str, fn(tauri::ipc::Invoke<tauri::Wry>) -> bool>;

/// 合并多个模块的命令处理器。
///
/// 按命令名精确分发，全部未命中时返回 `false`，由 Tauri 报告命令不存在。
pub(crate) fn handler<const N: usize>(
    modules: [Module; N],
) -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool {
    let table = build_table(&modules);

    move |invoke: tauri::ipc::Invoke<tauri::Wry>| match table.get(invoke.message.command()) {
        Some(route) => route(invoke),
        None => false,
    }
}

fn build_table(modules: &[Module]) -> Table {
    let mut table = Table::new();
    for (module, commands, route) in modules {
        for command in *commands {
            if table.insert(command, *route).is_some() {
                panic!("命令 {command} 重复注册（模块 {module}）");
            }
        }
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noop(_: tauri::ipc::Invoke<tauri::Wry>) -> bool {
        true
    }

    #[test]
    fn rejects_duplicate_command_names() {
        let modules: [Module; 2] = [("first", &["a", "b"], noop), ("second", &["b"], noop)];
        let result = std::panic::catch_unwind(|| build_table(&modules));
        assert!(result.is_err(), "重复注册的命令名应 panic");
    }

    #[test]
    fn maps_each_command_to_its_module() {
        let modules: [Module; 2] = [("first", &["a", "b"], noop), ("second", &["c"], noop)];
        let table = build_table(&modules);
        assert_eq!(table.len(), 3);
        assert!(table.contains_key("a"));
        assert!(table.contains_key("c"));
    }
}
